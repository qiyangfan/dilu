use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cap_std::fs::{Dir, File, OpenOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::path::{normalize_relative_path, resolve_workspace_path};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

/// 单次文件触达（file-pair-rollback D1）：只在工具成功改变工作区后记录，
/// 失败/被拒不产生条目。prior 是变更前的完整字节；超过快照上限只置 oversize。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileTouch {
    /// "write" / "edit" / "delete" / "restore"（与工具名一一对应，小写）。
    pub action: String,
    /// workspace 相对路径（正斜杠语义交给上层，这里保留原始 PathBuf）。
    pub path: PathBuf,
    /// 变更前字节快照；新建文件为 None；超过上限不快照、置 oversize。
    pub prior: Option<Vec<u8>>,
    /// 工具执行前文件是否存在；读取失败时仍为 true，防止回滚误删。
    pub existed: bool,
    /// 原文件超过快照上限（快照缺位的原因标记）。
    pub oversize: bool,
    /// delete 产生的回收站条目 id（回滚链用）；其余动作 None。
    pub recycle_entry: Option<String>,
}

/// 授权后的 prior 读取结果，由 AgentLoop 在成功触达后落入回滚记录。
pub(crate) struct FileTouchPrior {
    pub path: PathBuf,
    pub existed: bool,
    pub prior: Option<Vec<u8>>,
    pub oversize: bool,
}

/// 快照字节上限：超过则只记 oversize，不截断不落大缓冲。
pub(crate) const FILE_TOUCH_SNAPSHOT_LIMIT: u64 = 1024 * 1024;

/// read_file 单次返回的默认窗口行数（paginated-read-file）。
pub const READ_WINDOW_LINES: u64 = 2_000;

/// read_file 单行字符预算：超长行截断并给 null 锚点，保证调用永不失败。
pub const READ_LINE_CHAR_BUDGET: usize = 100_000;

pub struct ReadFileTool;

impl NativePlugin for ReadFileTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "read_file",
            permissions: &[PluginPermission::ReadWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for ReadFileTool {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Read a UTF-8 file in the selected workspace and return line hashes for safe edits. Large files are returned as a window of lines; follow next_offset to page through the rest."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "offset": {"type": "integer", "minimum": 1, "description": "1-based start line (default 1)"},
                    "limit": {"type": "integer", "minimum": 1, "description": "Max lines to return (default 2000)"}
                },
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        input_path(input)
            .ok()
            .map(|path| ToolAction::ReadFile { path })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            // 读禁区策略（read-zones）：凭据形态 ∪ .dilu/** ∪ 项目追加项；
            // 损坏全拒（fail closed）。凭据命中由 enforce 内按 credential
            // 口径落账，调用方不再重复补记（P2 死分支清理）。
            crate::tools::read_policy::enforce_read_policy(context, &action, &path)?;
            let window = pagination_window(input)?;
            let read = read_file_window(context.workspace(), &path, window)?;
            Ok(json!({
                "content": read.content,
                "line_anchors": read.anchors,
                "total_lines": read.total_lines,
                "next_offset": read.next_offset,
            }))
        })
    }
}

pub struct WriteFileTool;

impl NativePlugin for WriteFileTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "write_file",
            permissions: &[PluginPermission::WriteWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for WriteFileTool {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Write UTF-8 content to a workspace-relative file.".to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "content": {"type": "string", "description": "Complete file content"}
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        input_path(input)
            .ok()
            .map(|path| ToolAction::WriteFile { path })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        reject_reserved_memory_path(context.workspace(), &path)?;
        let content = input
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            context.validate_syntax(&path, content)?;
            atomic_write(context.workspace(), &path, content.as_bytes())?;
            Ok(json!({"bytes_written": content.len()}))
        })
    }
}

pub struct EditFileTool;

impl NativePlugin for EditFileTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "edit_file",
            permissions: &[PluginPermission::WriteWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for EditFileTool {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Replace one line only when its current SHA-256 anchor matches."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Workspace-relative file path"},
                    "line": {"type": "integer", "minimum": 1, "description": "One-based line number"},
                    "sha256": {"type": "string", "description": "Current line hash from read_file"},
                    "replacement": {"type": "string", "description": "Replacement text for that line"}
                },
                "required": ["path", "line", "sha256", "replacement"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        input_path(input)
            .ok()
            .map(|path| ToolAction::EditFile { path })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        reject_reserved_memory_path(context.workspace(), &path)?;
        let line = input
            .get("line")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .filter(|line| *line > 0)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let expected_hash = input
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let replacement = input
            .get("replacement")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        if replacement.contains('\n') || replacement.contains('\r') {
            return Err(ToolError::new(ToolErrorKind::InvalidInput));
        }
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            // 读禁区策略（read-zones）：edit 的读半段同样不得进禁区（禁区
            // 对通用读路径一致生效，写半段另有 reserved-memory 守护）。
            // 凭据命中由 enforce 内按 credential 口径落账（P2 死分支清理）。
            crate::tools::read_policy::enforce_read_policy(context, &action, &path)?;
            let content = read_file(context.workspace(), &path)?;
            let updated = replace_line(&content, line, expected_hash, replacement)?;
            context.validate_syntax(&path, &updated)?;
            atomic_write(context.workspace(), &path, updated.as_bytes())?;
            Ok(json!({"line": line}))
        })
    }
}

fn input_path(input: &Value) -> Result<PathBuf, ToolError> {
    input
        .get("path")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))
}

/// 凭据形态文件名单（secret-path-hygiene，宪法 Article 3：默认减法只增不减）。
/// 纯路径形态判定，不触文件系统、不做内容嗅探——读了就已泄露，宁可错拦。
/// 大小写不敏感（macOS/Windows 文件系统不区分大小写）。
pub(crate) fn is_credential_like_path(path: &Path) -> bool {
    let components: Vec<&std::ffi::OsStr> = path
        .components()
        .filter(|c| !matches!(c, std::path::Component::CurDir))
        .map(|c| c.as_os_str())
        .collect();
    let Some(name) = components.last() else {
        return false;
    };
    let Some(name) = name.to_str() else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let is_credential_name = lower == ".env"
        || lower == ".netrc"
        || lower == "id_rsa"
        || lower == "id_ed25519"
        || lower.starts_with(".env.")
        || lower.starts_with("id_rsa.")
        || lower.starts_with("id_ed25519.")
        || lower.ends_with(".pem")
        || lower.ends_with(".key")
        || (lower == "credentials"
            && components.len() >= 2
            && components[components.len() - 2]
                .to_str()
                .is_some_and(|parent| parent.eq_ignore_ascii_case(".aws")));
    if is_credential_name {
        return true;
    }
    // 逐段扫描：凭据形态文件藏在子目录里（如 config/.env）同样拦。
    components
        .iter()
        .filter_map(|component| component.to_str())
        .any(|component| {
            let component = component.to_ascii_lowercase();
            component == ".env"
                || component == ".netrc"
                || component == "id_rsa"
                || component == "id_ed25519"
                || component.starts_with(".env.")
                || component.starts_with("id_rsa.")
                || component.starts_with("id_ed25519.")
                || component.ends_with(".pem")
                || component.ends_with(".key")
        })
}

/// 保留目录：`.dilu/memory` 只能经记忆三工具读写（行数守护 / .bak / 白名单），
/// 通用写与编辑在此拦截，否则守护可被 `write_file` 直写绕过（memory-files P1）。
/// 判定走归一化后的段序列（P0-1 单源 normalized_path_segments）：裸首段比对
/// 会被 `./`、`a/../` 伪装前缀骗过（cap-std 打开时落点照常在保留区）。
fn reject_reserved_memory_path(workspace: &Dir, path: &Path) -> Result<(), ToolError> {
    let segments = crate::tools::read_policy::normalized_path_segments(path);
    // 大小写不敏感：macOS/Windows 文件系统不区分大小写，
    // 字节精确比较会被 `.DILU/memory` 绕过（review recycle-bin-delete P1）。
    let is_reserved = segments.len() >= 2
        && segments[0].is_some_and(|first| first.eq_ignore_ascii_case(".dilu"))
        && segments[1].is_some_and(|second| second.eq_ignore_ascii_case("memory"));
    let resolves_into_memory = workspace
        .canonicalize(Path::new(".dilu/memory"))
        .ok()
        .and_then(|memory_root| {
            let parent_path = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            workspace
                .canonicalize(parent_path)
                .ok()
                .map(|resolved_parent| resolved_parent.starts_with(memory_root))
        })
        .unwrap_or(false);
    if is_reserved || resolves_into_memory {
        return Err(
            ToolError::new(ToolErrorKind::InvalidInput).with_message(String::from(
                "paths under .dilu/memory are reserved for memory tools (memory_read/memory_write/memory_index)",
            )),
        );
    }
    Ok(())
}

/// 删除/恢复共用的三重守卫：凭据形态文件不可入回收站；`.dilu/memory`
/// 只归记忆工具；`.dilu/` 其余路径是安全锚点与回收站本体，一律拒绝。
/// `detailed` 控制错误是否带用户可见文案：delete 拒绝时给出原因，
/// restore 的 `original_path` 来自回收站 manifest（此前 delete 时已校验过），
/// 保持裸类型化错误不泄露路径细节。
fn assert_recyclable(
    context: &ToolContext,
    action: &ToolAction,
    path: &Path,
    detailed: bool,
) -> Result<(), ToolError> {
    if is_credential_like_path(path) {
        context.emit_credential_denial(action);
        return Err(if detailed {
            ToolError::new(ToolErrorKind::InvalidInput).with_message(format!(
                "credential-like file cannot be deleted or trashed: {}",
                path.display()
            ))
        } else {
            ToolError::new(ToolErrorKind::InvalidInput)
        });
    }
    reject_reserved_memory_path(context.workspace(), path)?;
    if path_starts_with_dilu(path) {
        return Err(if detailed {
            ToolError::new(ToolErrorKind::InvalidInput).with_message(String::from(
                "paths under .dilu/ (safety anchors, recycle bin itself) cannot be deleted",
            ))
        } else {
            ToolError::new(ToolErrorKind::InvalidInput)
        });
    }
    Ok(())
}

fn read_file(workspace: &Dir, path: &Path) -> Result<String, ToolError> {
    if is_credential_like_path(path) {
        return Err(
            ToolError::new(ToolErrorKind::InvalidInput).with_message(format!(
                "credential-like file is not readable: {}",
                path.display()
            )),
        );
    }
    let mut file = workspace
        .open(path)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let mut content = String::new();
    file.read_to_string(&mut content)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    Ok(content)
}

/// read_file 分页窗口参数（paginated-read-file D4）：fail closed，非法即拒。
fn pagination_window(input: &Value) -> Result<(u64, u64), ToolError> {
    let invalid = |detail: String| {
        ToolError::new(ToolErrorKind::InvalidInput)
            .with_message(format!("invalid pagination: {detail}"))
    };
    let parse = |field: &str| -> Result<u64, ToolError> {
        match input.get(field) {
            None | Some(Value::Null) => Ok(if field == "offset" {
                1
            } else {
                READ_WINDOW_LINES
            }),
            Some(value) => value
                .as_u64()
                .filter(|number| *number >= 1)
                .ok_or_else(|| invalid(format!("{field} must be an integer >= 1, got {value}"))),
        }
    };
    let offset = parse("offset")?;
    let limit = parse("limit")?;
    Ok((offset, limit))
}

/// 单行读取的字节上限：UTF-8 每字符至多 4 字节，达到该字节数的行字符数必然
/// 超出 READ_LINE_CHAR_BUDGET；行内容最多保留这么多字节，剩余直接丢弃到换行，
/// 单行超长不再放大内存（spec：内存以窗口为界，而非文件大小）。
const READ_LINE_BYTE_CAP: usize = READ_LINE_CHAR_BUDGET * 4 + 1;

/// 有界读一行（不含换行符）：缓冲至多 READ_LINE_BYTE_CAP 字节，超出即截读并
/// 丢弃该行剩余字节直到换行/EOF。返回 None 表示 EOF；Some(true) 表示行被截读
/// （字节超限，字符数必然超 READ_LINE_CHAR_BUDGET）。截断处回退到 UTF-8 字符
/// 边界，保证 `str::from_utf8` 不因切割劈开多字节字符而误报。
fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
) -> std::io::Result<Option<bool>> {
    buf.clear();
    loop {
        let (newline_at, keep, consumed) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                // EOF：缓冲为空 = 输入耗尽；非空 = 最后一行（无换行收尾）。
                return Ok(if buf.is_empty() { None } else { Some(false) });
            }
            let newline_at = available.iter().position(|&byte| byte == b'\n');
            let room = READ_LINE_BYTE_CAP.saturating_sub(buf.len());
            let keep = newline_at.unwrap_or(available.len()).min(room);
            let consumed = newline_at.map_or(available.len(), |position| position + 1);
            buf.extend_from_slice(&available[..keep]);
            (newline_at, keep, consumed)
        };
        reader.consume(consumed);
        if let Some(position) = newline_at {
            return Ok(Some(keep < position));
        }
        if buf.len() >= READ_LINE_BYTE_CAP {
            skip_to_line_end(reader)?;
            return Ok(Some(true));
        }
    }
}

/// 丢弃当前行剩余字节直到换行或 EOF（超长行截读的收尾）。
fn skip_to_line_end(reader: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let (consumed, line_ended) = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                return Ok(());
            }
            match available.iter().position(|&byte| byte == b'\n') {
                Some(position) => (position + 1, true),
                None => (available.len(), false),
            }
        };
        reader.consume(consumed);
        if line_ended {
            return Ok(());
        }
    }
}

/// 把截读缓冲收尾到最后一个完整 UTF-8 字符边界：字节上限切割可能把尾部多字节
/// 字符劈成续字节残段，不回退会让本应截断成功的行在 `str::from_utf8` 误报。
/// 前提是缓冲为合法 UTF-8 序列的前缀；前缀本身非法时保持原样交由验转报错。
fn truncate_to_char_boundary(buf: &[u8]) -> usize {
    let mut start = buf.len();
    while start > 0 && buf[start - 1] & 0xC0 == 0x80 {
        start -= 1;
    }
    if start == 0 {
        return 0;
    }
    let needed = match buf[start - 1] {
        0x00..=0x7F => 1,
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        // 非法首字节：合法前缀不会出现，原样交由验转报错。
        _ => return buf.len(),
    };
    if buf.len() - (start - 1) < needed {
        start - 1
    } else {
        buf.len()
    }
}

/// 一次分页读取的结果：窗口文本 + 全文件行号锚点 + 游标。
struct WindowedRead {
    content: String,
    anchors: Value,
    total_lines: u64,
    /// 已到文件尾时为 None。
    next_offset: Option<u64>,
}

/// 逐行流式扫窗口（paginated-read-file D2）：内存 O(窗口 + 单行字节上限)，
/// 任意大文件不整体失败。超长行截断并给 null 锚点（D3/D4：读取永不失败
/// 优先于内容完整）。
fn read_file_window(
    workspace: &Dir,
    path: &Path,
    (offset, limit): (u64, u64),
) -> Result<WindowedRead, ToolError> {
    if is_credential_like_path(path) {
        return Err(
            ToolError::new(ToolErrorKind::InvalidInput).with_message(format!(
                "credential-like file is not readable: {}",
                path.display()
            )),
        );
    }
    let file = workspace
        .open(path)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let mut reader = std::io::BufReader::new(file);

    let mut content = String::new();
    let mut anchors = Vec::new();
    let mut total_lines: u64 = 0;
    let mut emitted: u64 = 0;
    let mut line_bytes: Vec<u8> = Vec::new();
    while let Some(line_capped) = read_bounded_line(&mut reader, &mut line_bytes)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?
    {
        let boundary = if line_capped {
            truncate_to_char_boundary(&line_bytes)
        } else {
            line_bytes.len()
        };
        let line = std::str::from_utf8(&line_bytes[..boundary])
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let line = line.strip_suffix('\r').unwrap_or(line);
        total_lines += 1;
        let number = total_lines;
        if number < offset || emitted >= limit {
            continue;
        }
        emitted += 1;
        if line_capped || line.chars().count() > READ_LINE_CHAR_BUDGET {
            let truncated: String = line.chars().take(READ_LINE_CHAR_BUDGET).collect();
            content.push_str(&truncated);
            content.push_str("… [line truncated]\n");
            anchors.push(Value::Null);
        } else {
            content.push_str(line);
            content.push('\n');
            anchors.push(json!({"line": number, "sha256": hash_line(line)}));
        }
    }
    // 去掉末尾多余的换行：窗口为空时 content 保持空串。
    if content.ends_with('\n') {
        content.pop();
    }
    let next_offset = if offset + emitted <= total_lines && emitted > 0 {
        Some(offset + emitted)
    } else {
        None
    };
    Ok(WindowedRead {
        content,
        anchors: Value::Array(anchors),
        total_lines,
        next_offset,
    })
}

fn hash_line(line: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut output = String::with_capacity(64);
    for byte in Sha256::digest(line.as_bytes()) {
        output.push(char::from(HEX[usize::from(byte >> 4)]));
        output.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    output
}

fn replace_line(
    content: &str,
    line_number: usize,
    expected_hash: &str,
    replacement: &str,
) -> Result<String, ToolError> {
    let mut lines = content.split('\n').map(str::to_owned).collect::<Vec<_>>();
    let Some(current) = lines.get_mut(line_number - 1) else {
        return Err(ToolError::new(ToolErrorKind::StaleAnchor));
    };
    if hash_line(current) != expected_hash {
        return Err(ToolError::new(ToolErrorKind::StaleAnchor));
    }
    let line_ending = if current.ends_with('\r') { "\r" } else { "" };
    *current = format!("{replacement}{line_ending}");
    Ok(lines.join("\n"))
}

pub(crate) fn atomic_write(workspace: &Dir, path: &Path, content: &[u8]) -> Result<(), ToolError> {
    let file_name = path
        .file_name()
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    let parent_path = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = workspace
        .open_dir(parent_path)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let existing = match parent.symlink_metadata(file_name) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(ToolError::new(ToolErrorKind::Io));
        }
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
    };

    let (temporary_name, mut temporary_file) = create_temp_file(&parent)?;
    let result = (|| {
        temporary_file
            .write_all(content)
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        if let Some(metadata) = existing {
            parent
                .set_permissions(&temporary_name, metadata.permissions())
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        }
        temporary_file
            .sync_all()
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        drop(temporary_file);
        parent
            .rename(&temporary_name, &parent, file_name)
            .map_err(|_| ToolError::new(ToolErrorKind::Io))
    })();
    if result.is_err() {
        let _ = parent.remove_file(&temporary_name);
    }
    result
}

fn create_temp_file(parent: &Dir) -> Result<(String, File), ToolError> {
    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    for _ in 0..16 {
        let name = format!(
            ".dilu-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed)
        );
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        match parent.open_with(&name, &options) {
            Ok(file) => return Ok((name, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
        }
    }

    Err(ToolError::new(ToolErrorKind::Io))
}

/// 回收站固定位置与条目 id 生成（recycle-bin-delete D2）。
const TRASH_MANIFEST_VERSION: u64 = 1;
const MAX_TRASH_MANIFEST_BYTES: u64 = 16 * 1024;

fn open_child_dir(parent: &Dir, name: &std::ffi::OsStr, create: bool) -> Result<Dir, ToolError> {
    let path = Path::new(name);
    let metadata = match parent.symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if create && error.kind() == std::io::ErrorKind::NotFound => {
            match parent.create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
            }
            parent
                .symlink_metadata(path)
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?
        }
        Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(ToolError::new(ToolErrorKind::InvalidInput));
    }
    parent
        .open_dir(path)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))
}

fn trash_dir(workspace: &Dir) -> Result<Dir, ToolError> {
    let dilu = open_child_dir(workspace, std::ffi::OsStr::new(".dilu"), false)?;
    open_child_dir(&dilu, std::ffi::OsStr::new("trash"), false)
}

fn ensure_trash_dir(workspace: &Dir) -> Result<Dir, ToolError> {
    let dilu = open_child_dir(workspace, std::ffi::OsStr::new(".dilu"), true)?;
    open_child_dir(&dilu, std::ffi::OsStr::new("trash"), true)
}

fn next_entry_id() -> String {
    static NEXT_SEQ: AtomicU64 = AtomicU64::new(0);
    format!(
        "trash-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0),
        NEXT_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn reserve_entry_dir(trash: &Dir, id: &str) -> Result<bool, ToolError> {
    match trash.create_dir(id) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                trash
                    .set_permissions(
                        id,
                        cap_std::fs::Permissions::from_std(std::fs::Permissions::from_mode(0o700)),
                    )
                    .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            }
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(ToolError::new(ToolErrorKind::Io)),
    }
}

fn create_entry_dir(trash: &Dir) -> Result<String, ToolError> {
    for _ in 0..16 {
        let id = next_entry_id();
        if reserve_entry_dir(trash, &id)? {
            return Ok(id);
        }
    }
    Err(ToolError::new(ToolErrorKind::Io))
}

fn open_workspace_parent(
    workspace: &Dir,
    path: &Path,
    create: bool,
) -> Result<(Dir, std::ffi::OsString), ToolError> {
    let mut parent = workspace
        .try_clone()
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?
        .to_owned();
    if let Some(relative_parent) = path.parent() {
        for component in relative_parent.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            };
            parent = open_child_dir(&parent, name, create)?;
        }
    }
    Ok((parent, file_name))
}

fn read_to_string_cap(dir: &Dir, path: &Path) -> Result<String, ToolError> {
    let file = dir
        .open(path)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let mut bytes = Vec::new();
    file.take(MAX_TRASH_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    if bytes.len() as u64 > MAX_TRASH_MANIFEST_BYTES {
        return Err(ToolError::new(ToolErrorKind::InvalidInput));
    }
    String::from_utf8(bytes).map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))
}

fn write_trash_manifest(trash: &Dir, entry_id: &str, bytes: &[u8]) -> Result<(), ToolError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = trash
        .open_with(Path::new(entry_id).join("manifest.json"), &options)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(cap_std::fs::Permissions::from_std(
            std::fs::Permissions::from_mode(0o600),
        ))
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    }
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| ToolError::new(ToolErrorKind::Io))
}

fn path_starts_with_dilu(path: &Path) -> bool {
    crate::tools::read_policy::first_segment_is_dilu(
        &crate::tools::read_policy::normalized_path_segments(path),
    )
}

pub struct DeleteFileTool;

impl NativePlugin for DeleteFileTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "delete_file",
            permissions: &[PluginPermission::CommandExecution],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for DeleteFileTool {
    fn name(&self) -> &'static str {
        "delete_file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Move a workspace file into the workspace recycle bin (.dilu/trash) so it can be restored; nothing is destroyed."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"path": {"type": "string", "description": "Workspace-relative file path"}},
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }

    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        input_path(input)
            .ok()
            .map(|path| ToolAction::DeleteFile { path })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            let workspace = context.workspace();
            let normalized = normalize_relative_path(&path)?;
            assert_recyclable(context, &action, &normalized, true)?;
            let requested_metadata = workspace
                .symlink_metadata(&path)
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            if requested_metadata.file_type().is_symlink() || !requested_metadata.is_file() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message(String::from("only regular files can be recycled")));
            }
            let path = resolve_workspace_path(workspace, &path, false)?;
            assert_recyclable(context, &action, &path, true)?;
            let (source_parent, file_name) = open_workspace_parent(workspace, &path, false)?;
            let metadata = source_parent
                .symlink_metadata(&file_name)
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message(String::from("only regular files can be recycled")));
            }

            let trash = ensure_trash_dir(workspace)?;
            let entry_id = create_entry_dir(&trash)?;
            let payload_parent = match path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                Some(parent) => Path::new(&entry_id).join("payload").join(parent),
                None => Path::new(&entry_id).join("payload"),
            };
            let payload_target = payload_parent.join(&file_name);
            if trash.create_dir_all(&payload_parent).is_err() {
                let _ = trash.remove_dir_all(&entry_id);
                return Err(ToolError::new(ToolErrorKind::Io));
            }

            let manifest = json!({
                "version": TRASH_MANIFEST_VERSION,
                "original_path": path.to_string_lossy(),
                "deleted_at": std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_secs())
                    .unwrap_or(0),
                "size": metadata.len()
            });
            if write_trash_manifest(&trash, &entry_id, manifest.to_string().as_bytes()).is_err() {
                let _ = trash.remove_dir_all(&entry_id);
                return Err(ToolError::new(ToolErrorKind::Io));
            }
            if source_parent
                .rename(&file_name, &trash, &payload_target)
                .is_err()
            {
                let _ = trash.remove_dir_all(&entry_id);
                return Err(ToolError::new(ToolErrorKind::Io));
            }

            Ok(json!({
                "entry_id": entry_id,
                "original_path": path.to_string_lossy(),
                "restorable": true
            }))
        })
    }
}

pub struct RestoreFileTool;

impl NativePlugin for RestoreFileTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "restore_file",
            permissions: &[PluginPermission::CommandExecution],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for RestoreFileTool {
    fn name(&self) -> &'static str {
        "restore_file"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Restore a recycle-bin entry back to its original path; refuses to overwrite an existing file."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"entry": {"type": "string", "description": "Recycle-bin entry id from delete_file"}},
                "required": ["entry"],
                "additionalProperties": false
            }),
        }
    }

    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        let entry = input.get("entry").and_then(Value::as_str)?;
        if entry.is_empty() {
            return None;
        }
        Some(ToolAction::RestoreFile {
            entry: entry.to_owned(),
        })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let entry = input
            .get("entry")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?
            .to_owned();
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            // 条目 id 只允许安全字符：防路径穿越（id 拼 .dilu/trash/<id>）。
            let id_safe = !entry.is_empty()
                && entry.chars().all(|character| {
                    character.is_ascii_alphanumeric() || character == '-' || character == '_'
                });
            if !id_safe {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            let workspace = context.workspace();
            let trash = trash_dir(workspace)?;
            let manifest_path = Path::new(&entry).join("manifest.json");
            let raw = read_to_string_cap(&trash, &manifest_path)?;
            let manifest: Value = serde_json::from_str(&raw)
                .map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
            if manifest.get("version").and_then(Value::as_u64) != Some(TRASH_MANIFEST_VERSION) {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            let original = manifest
                .get("original_path")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let original = resolve_workspace_path(workspace, &original, true)?;
            assert_recyclable(context, &action, &original, false)?;
            let (target_parent, file_name) = open_workspace_parent(workspace, &original, true)?;
            match target_parent.symlink_metadata(&file_name) {
                Ok(_) => {
                    return Err(ToolError::new(ToolErrorKind::InvalidInput).with_message(
                        String::from(
                            "original path already holds a file; restore refused to overwrite",
                        ),
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
            }
            let payload_parent = match original
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                Some(parent) => Path::new(&entry).join("payload").join(parent),
                None => Path::new(&entry).join("payload"),
            };
            let payload_file = payload_parent.join(&file_name);
            // hard_link 创建目标名时不覆盖并发出现的新文件，避免检查后 rename 覆盖。
            match trash.hard_link(&payload_file, &target_parent, &file_name) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(ToolError::new(ToolErrorKind::InvalidInput).with_message(
                        String::from(
                            "original path already holds a file; restore refused to overwrite",
                        ),
                    ));
                }
                Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
            }
            let _ = trash.remove_file(&payload_file);
            // 文件已回原位；清理失败只留一份回收站副本，不丢用户数据。
            let _ = trash.remove_dir_all(&entry);

            Ok(json!({
                "path": original.to_string_lossy(),
                "restored": true
            }))
        })
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use serde_json::json;

    use crate::syntax::SyntaxValidator;
    use crate::tools::{
        AuthorizationDecision, EditFileTool, ReadFileTool, Tool, ToolAction, ToolAuthorizer,
        ToolContext, ToolError, ToolErrorKind, WriteFileTool,
    };

    pub(super) struct TempDirectory(pub(super) PathBuf);

    impl TempDirectory {
        fn new() -> io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-file-tools-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct AllowAll;

    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    pub(super) fn setup() -> io::Result<(TempDirectory, PathBuf, PathBuf)> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        let outside_path = temp.path().join("outside");
        std::fs::create_dir(&workspace_path)?;
        std::fs::create_dir(&outside_path)?;
        Ok((temp, workspace_path, outside_path))
    }

    /// 保留目录拦截：通用写/编辑拒 `.dilu/memory/**`（memory-files P1 修复），
    /// 记忆文件只能经 memory_read/memory_write/memory_index 读写。
    #[test]
    fn generic_write_and_edit_reject_reserved_memory_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        for path in [
            ".dilu/memory/MEMORY.md",
            ".dilu/memory/topics/a.md",
            ".dilu/memory",
        ] {
            let write = WriteFileTool.execute(&json!({"path": path, "content": "x"}), &context);
            let Err(error) = write else {
                panic!("reserved path {path} must be rejected");
            };
            assert_eq!(error.kind, ToolErrorKind::InvalidInput, "path {path}");
            assert!(
                error.to_string().contains("reserved"),
                "rejection message should name the reservation: {error}"
            );
            let edit = EditFileTool.execute(
                &json!({"path": path, "line": 1, "sha256": "x", "replacement": "y"}),
                &context,
            );
            assert!(
                matches!(&edit, Err(error) if error.kind == ToolErrorKind::InvalidInput),
                "edit on {path} must be rejected: {edit:?}"
            );
        }

        // 非保留路径不受影响：.dilu 下非 memory 目录与形似路径都可写。
        for path in [".dilu/notes.md", ".memory/a.md", "dilu-memory/a.md"] {
            std::fs::create_dir_all(
                workspace_path
                    .join(path)
                    .parent()
                    .ok_or_else(|| io::Error::other("parent"))?,
            )?;
            WriteFileTool
                .execute(&json!({"path": path, "content": "ok"}), &context)
                .unwrap_or_else(|error| panic!("path {path} should be writable: {error}"));
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn generic_write_rejects_symlink_into_reserved_memory() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu/memory"))?;
        std::os::unix::fs::symlink(".dilu/memory", workspace_path.join("memory-alias"))?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = WriteFileTool.execute(
            &json!({"path": "memory-alias/topic.md", "content": "blocked"}),
            &context,
        );
        assert!(
            matches!(&result, Err(error) if error.kind == ToolErrorKind::InvalidInput),
            "write through a reserved-directory alias must be rejected: {result:?}"
        );
        assert!(!workspace_path.join(".dilu/memory/topic.md").exists());
        Ok(())
    }

    /// 伪装前缀形态（P0-1）：`./`、`a/../` 等归一化后落在保留区的写路径
    /// 同样拦截；既有记忆文件不得被伪装写覆写。守护判定必须与 cap-std 的
    /// 实际落点同口径（CurDir 在 cap-std 合法，裸首段判定会被骗过）。
    #[test]
    fn disguised_prefixes_cannot_reach_reserved_memory_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        std::fs::create_dir_all(workspace_path.join(".dilu").join("memory"))?;
        std::fs::write(workspace_path.join(".dilu/memory/MEMORY.md"), "real memory")?;

        for path in [
            "./.dilu/memory/MEMORY.md",
            "././.dilu/memory/MEMORY.md",
            ".dilu/./memory/MEMORY.md",
            "a/../.dilu/memory/MEMORY.md",
            "src/../../.dilu/memory/MEMORY.md",
            ".DILU/MEMORY/MEMORY.md",
        ] {
            let write =
                WriteFileTool.execute(&json!({"path": path, "content": "poison"}), &context);
            let Err(error) = write else {
                panic!("disguised reserved path {path} must be rejected");
            };
            assert_eq!(error.kind, ToolErrorKind::InvalidInput, "path {path}");
            assert!(
                error.to_string().contains("reserved"),
                "rejection should name the reservation: {error}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(workspace_path.join(".dilu/memory/MEMORY.md"))?,
            "real memory",
            "existing memory file must stay untouched"
        );
        Ok(())
    }

    #[test]
    fn reads_file_inside_workspace() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join("note.txt"), "hello")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = ReadFileTool.execute(&json!({"path": "note.txt"}), &context)?;

        assert_eq!(result["content"], json!("hello"));
        assert_eq!(
            result["line_anchors"],
            json!([{
                "line": 1,
                "sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
            }])
        );
        Ok(())
    }

    #[test]
    fn edit_replaces_line_with_matching_anchor_and_preserves_newlines()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let file_path = workspace_path.join("note.txt");
        std::fs::write(&file_path, "alpha\r\nbeta\n")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let read = ReadFileTool.execute(&json!({"path": "note.txt"}), &context)?;
        let hash = read["line_anchors"][1]["sha256"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing line hash"))?;

        let result = EditFileTool.execute(
            &json!({
                "path": "note.txt",
                "line": 2,
                "sha256": hash,
                "replacement": "BETA"
            }),
            &context,
        )?;

        assert_eq!(result, json!({"line": 2}));
        assert_eq!(std::fs::read_to_string(file_path)?, "alpha\r\nBETA\n");
        Ok(())
    }

    #[test]
    fn stale_edit_anchor_leaves_file_unchanged() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let file_path = workspace_path.join("note.txt");
        std::fs::write(&file_path, "alpha\nbeta\n")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let read = ReadFileTool.execute(&json!({"path": "note.txt"}), &context)?;
        let hash = read["line_anchors"][1]["sha256"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing line hash"))?;
        std::fs::write(&file_path, "alpha\nchanged\n")?;

        let result = EditFileTool.execute(
            &json!({
                "path": "note.txt",
                "line": 2,
                "sha256": hash,
                "replacement": "BETA"
            }),
            &context,
        );

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::StaleAnchor
        ));
        assert_eq!(std::fs::read_to_string(file_path)?, "alpha\nchanged\n");
        Ok(())
    }

    #[test]
    fn writes_file_inside_workspace() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result =
            WriteFileTool.execute(&json!({"path": "note.txt", "content": "updated"}), &context)?;

        assert_eq!(result, json!({"bytes_written": 7}));
        assert_eq!(
            std::fs::read_to_string(workspace_path.join("note.txt"))?,
            "updated"
        );
        Ok(())
    }

    #[test]
    fn read_rejects_parent_and_absolute_paths() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, outside_path) = setup()?;
        let outside_file = outside_path.join("secret.txt");
        std::fs::write(&outside_file, "secret")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let absolute_path = outside_file.to_string_lossy().into_owned();

        for path in ["../outside/secret.txt", absolute_path.as_str()] {
            let result = ReadFileTool.execute(&json!({"path": path}), &context);
            assert!(matches!(
                result,
                Err(error) if error.kind == ToolErrorKind::Io
            ));
        }

        assert_eq!(std::fs::read_to_string(outside_file)?, "secret");
        Ok(())
    }

    #[test]
    fn write_rejects_parent_and_absolute_paths() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, outside_path) = setup()?;
        let outside_file = outside_path.join("secret.txt");
        std::fs::write(&outside_file, "secret")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let absolute_path = outside_file.to_string_lossy().into_owned();

        for path in ["../outside/secret.txt", absolute_path.as_str()] {
            let result =
                WriteFileTool.execute(&json!({"path": path, "content": "changed"}), &context);
            assert!(matches!(
                result,
                Err(error) if error.kind == ToolErrorKind::Io
            ));
        }

        assert_eq!(std::fs::read_to_string(outside_file)?, "secret");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn read_and_write_reject_symlink_that_escapes_workspace()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, outside_path) = setup()?;
        let outside_file = outside_path.join("secret.txt");
        std::fs::write(&outside_file, "secret")?;
        std::os::unix::fs::symlink(&outside_path, workspace_path.join("outside-link"))?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = ReadFileTool.execute(&json!({"path": "outside-link/secret.txt"}), &context);
        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::Io
        ));

        let write_result = WriteFileTool.execute(
            &json!({"path": "outside-link/secret.txt", "content": "changed"}),
            &context,
        );
        assert!(matches!(
            write_result,
            Err(error) if error.kind == ToolErrorKind::Io
        ));
        assert_eq!(std::fs::read_to_string(outside_file)?, "secret");
        Ok(())
    }

    fn validated_context(workspace_path: &Path) -> Result<ToolContext, ToolError> {
        static ALLOW: AllowAll = AllowAll;
        let validator = Arc::new(SyntaxValidator::new());
        ToolContext::with_syntax_validator(workspace_path, Arc::new(ALLOW.clone()), validator)
    }

    #[test]
    fn write_rejects_broken_rust_syntax_and_keeps_original()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let file_path = workspace_path.join("lib.rs");
        std::fs::write(&file_path, "fn ok() {}\n")?;
        let context = validated_context(&workspace_path)?;

        let result = WriteFileTool.execute(
            &json!({"path": "lib.rs", "content": "fn broken() { let x = ; }\n"}),
            &context,
        );

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::SyntaxInvalid
        ));
        assert_eq!(std::fs::read_to_string(file_path)?, "fn ok() {}\n");
        Ok(())
    }

    #[test]
    fn edit_rejecting_broken_syntax_keeps_pre_edit_content()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let file_path = workspace_path.join("s.py");
        std::fs::write(&file_path, "def f():\n    return 1\n")?;
        let context = validated_context(&workspace_path)?;
        let read = ReadFileTool.execute(&json!({"path": "s.py"}), &context)?;
        let hash = read["line_anchors"][0]["sha256"]
            .as_str()
            .ok_or_else(|| io::Error::other("missing line hash"))?;

        let result = EditFileTool.execute(
            &json!({
                "path": "s.py",
                "line": 1,
                "sha256": hash,
                "replacement": "def broken(:"
            }),
            &context,
        );

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::SyntaxInvalid
        ));
        assert_eq!(
            std::fs::read_to_string(file_path)?,
            "def f():\n    return 1\n"
        );
        Ok(())
    }

    #[test]
    fn write_with_validator_passes_unregistered_extension() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        let context = validated_context(&workspace_path)?;

        let result = WriteFileTool.execute(
            &json!({"path": "notes.txt", "content": "((( not code ]]"}),
            &context,
        )?;

        assert_eq!(result, json!({"bytes_written": 15}));
        Ok(())
    }

    #[test]
    fn write_without_validator_keeps_old_behavior() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = WriteFileTool.execute(
            &json!({"path": "lib.rs", "content": "fn broken() { let x = ; }\n"}),
            &context,
        )?;

        assert_eq!(result, json!({"bytes_written": 26}));
        Ok(())
    }

    /// 读禁区策略（read-zones 绿）：.dilu 保留区整段默认拒读，记忆照走专用通道。
    #[test]
    fn read_policy_denies_dilu_reserved_zone() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu").join("trash"))?;
        std::fs::write(
            workspace_path.join(".dilu").join("trust.json"),
            "{\"baseline\":{}}",
        )?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let result = ReadFileTool.execute(&json!({"path": ".dilu/trust.json"}), &context);
        let err = result.expect_err("read policy must deny .dilu reserved zone");
        assert!(err.to_string().contains("denied by read policy"), "{err}");
        // 伪装首段的绕过形态同拒（review P0-1）：cap-std 打开时这些
        // 路径在 workspace 内照常落到保留区，判定必须同口径。
        for disguise in [
            "./.dilu/trust.json",
            "a/../.dilu/trust.json",
            "x/../../.dilu/trust.json",
        ] {
            let result = ReadFileTool.execute(&json!({"path": disguise}), &context);
            let err = result.expect_err("disguised .dilu path must be denied");
            assert!(err.to_string().contains("denied by read policy"), "{err}");
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn read_and_edit_policy_follow_workspace_symlink_aliases()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        std::fs::write(
            workspace_path.join(".dilu/read-policy.json"),
            r#"{"additional_denied": ["vendor-secret/**"]}"#,
        )?;
        std::fs::write(workspace_path.join(".dilu/trust.json"), "secret")?;
        std::fs::create_dir_all(workspace_path.join("vendor-secret"))?;
        std::fs::write(workspace_path.join("vendor-secret/key.txt"), "secret")?;
        std::os::unix::fs::symlink(".dilu", workspace_path.join("state-link"))?;
        std::os::unix::fs::symlink("vendor-secret", workspace_path.join("vendor-link"))?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let read = ReadFileTool.execute(&json!({"path": "state-link/trust.json"}), &context);
        assert!(read.is_err(), "symlink alias into .dilu must be denied");
        let edit = EditFileTool.execute(
            &json!({
                "path": "vendor-link/key.txt",
                "line": 1,
                "sha256": "unused",
                "replacement": "changed"
            }),
            &context,
        );
        assert!(
            edit.is_err(),
            "symlink alias into an added zone must be denied"
        );
        Ok(())
    }

    #[test]
    fn read_policy_additional_denied_is_enforced() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        std::fs::write(
            workspace_path.join(".dilu").join("read-policy.json"),
            r#"{"additional_denied": ["vendor-secret/**"]}"#,
        )?;
        std::fs::create_dir_all(workspace_path.join("vendor-secret"))?;
        std::fs::write(workspace_path.join("vendor-secret").join("key.txt"), "x")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let result = ReadFileTool.execute(&json!({"path": "vendor-secret/key.txt"}), &context);
        let err = result.expect_err("additional_denied glob must deny the read");
        assert!(err.to_string().contains("denied by read policy"), "{err}");
        Ok(())
    }

    #[test]
    fn read_policy_corrupted_denies_all_generic_reads() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        std::fs::write(
            workspace_path.join(".dilu").join("read-policy.json"),
            "{oops",
        )?;
        std::fs::write(workspace_path.join("a.txt"), "v")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let result = ReadFileTool.execute(&json!({"path": "a.txt"}), &context);
        let err = result.expect_err("corrupted policy must deny all generic reads");
        assert!(err.to_string().contains("read-policy.json"), "{err}");
        Ok(())
    }

    /// 热生效：修正策略文件后，新构造的上下文（每回合重建）即拿到新清单。
    #[test]
    fn read_policy_fix_on_disk_takes_effect_without_restart()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        let policy_path = workspace_path.join(".dilu").join("read-policy.json");
        std::fs::write(&policy_path, "{oops")?;
        std::fs::write(workspace_path.join("a.txt"), "v")?;
        let authorizer = Arc::new(AllowAll);
        {
            let context = ToolContext::new(&workspace_path, authorizer.clone())?;
            let result = ReadFileTool.execute(&json!({"path": "a.txt"}), &context);
            assert!(result.is_err(), "corrupted policy denies reads");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&policy_path, r#"{"additional_denied": []}"#)?;
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let result = ReadFileTool.execute(&json!({"path": "a.txt"}), &context)?;
        assert_eq!(result["content"], json!("v"));
        Ok(())
    }

    /// 读禁区拒读有账可查：source=read_policy 的 denied 决策事件（design D5）。
    #[test]
    fn read_policy_denial_emits_denied_decision_with_policy_source()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        std::fs::write(workspace_path.join(".dilu").join("trust.json"), "{}")?;
        let (context, rows) =
            crate::tools::file::recycle_bin::bin_context(&workspace_path, Arc::new(AllowAll))?;
        let result = ReadFileTool.execute(&json!({"path": ".dilu/trust.json"}), &context);
        assert!(result.is_err());
        assert!(
            rows.lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&(
                    "authorization_decision".to_owned(),
                    "denied".to_owned(),
                    "read_policy".to_owned()
                ))
        );
        Ok(())
    }

    /// 记忆专用通道不受读禁区影响（spec：memory 通道各自有守护）。
    #[test]
    fn read_policy_leaves_memory_channel_usable() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu").join("memory").join("topics"))?;
        std::fs::write(
            workspace_path
                .join(".dilu")
                .join("memory")
                .join("MEMORY.md"),
            "- [n](topics/n.md)\n",
        )?;
        std::fs::write(
            workspace_path
                .join(".dilu")
                .join("memory")
                .join("topics")
                .join("n.md"),
            "note\n",
        )?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let index =
            crate::memory::MemoryReadTool.execute(&json!({"path": "MEMORY.md"}), &context)?;
        assert_eq!(index["content"], json!("- [n](topics/n.md)\n"));
        let topic =
            crate::memory::MemoryReadTool.execute(&json!({"path": "topics/n.md"}), &context)?;
        assert_eq!(topic["content"], json!("note\n"));
        Ok(())
    }

    /// 密钥路径默认拒读：.env 读请求类型化拒绝，文件字节不进对话
    /// （secret-path-hygiene，宪法 Article 3）。
    #[test]
    fn read_file_rejects_env_file() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join(".env"), "API_KEY=super-secret")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = ReadFileTool.execute(&json!({"path": ".env"}), &context);
        assert!(
            matches!(
                result,
                Err(ref error) if error.kind == ToolErrorKind::InvalidInput
            ),
            "credential file must be rejected: {result:?}"
        );
        // 子目录同名同样拦（config/.env）。
        std::fs::create_dir(workspace_path.join("config"))?;
        std::fs::write(workspace_path.join("config").join(".env"), "API_KEY=x")?;
        let nested = ReadFileTool.execute(&json!({"path": "config/.env"}), &context);
        assert!(matches!(nested, Err(error) if error.kind == ToolErrorKind::InvalidInput));
        // 普通文件不受名单误伤。
        std::fs::write(workspace_path.join("keymap.rs"), "fn main() {}")?;
        let ordinary = ReadFileTool.execute(&json!({"path": "keymap.rs"}), &context);
        assert!(
            ordinary.is_ok(),
            "ordinary file must stay readable: {ordinary:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod recycle_bin {
    use super::tests::setup;
    use super::*;
    use crate::events::{EventBus, EventSubscriber, LifecycleEvent};
    use std::sync::{Arc, Mutex};

    struct DecisionRows(Arc<Mutex<Vec<(String, String, String)>>>);
    impl EventSubscriber for DecisionRows {
        fn on_event(&self, event: &LifecycleEvent) {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).push((
                event.kind.as_str().to_owned(),
                event.decision.unwrap_or("").to_owned(),
                event.decision_source.unwrap_or("").to_owned(),
            ));
        }
    }

    #[derive(Clone)]
    struct AllowAll;

    impl crate::tools::ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> crate::tools::AuthorizationDecision {
            crate::tools::AuthorizationDecision::Allowed
        }
    }

    type DecisionLog = Vec<(String, String, String)>;
    type SharedLog = Arc<Mutex<DecisionLog>>;

    pub(super) fn bin_context(
        workspace_path: &Path,
        authorizer: Arc<dyn crate::tools::ToolAuthorizer>,
    ) -> std::io::Result<(ToolContext, SharedLog)> {
        let mut bus = EventBus::new();
        let rows = Arc::new(Mutex::new(Vec::new()));
        bus.subscribe(Box::new(DecisionRows(rows.clone())));
        let context = ToolContext::build(workspace_path, authorizer)
            .with_event_bus_opt(Some(Arc::new(bus)))
            .finish()
            .map_err(|_| std::io::Error::other("context build failed"))?;
        Ok((context, rows))
    }

    fn trash_root(workspace_path: &Path) -> PathBuf {
        workspace_path.join(".dilu").join("trash")
    }

    fn find_single_entry(workspace_path: &Path) -> std::io::Result<PathBuf> {
        let root = trash_root(workspace_path);
        let mut entries = std::fs::read_dir(&root)?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .collect::<Vec<_>>();
        if entries.len() != 1 {
            panic!("exactly one trash entry expected, got {}", entries.len());
        }
        Ok(entries.pop().unwrap_or_else(|| panic!("entry")).path())
    }

    fn manifest_of(entry: &Path) -> std::io::Result<serde_json::Value> {
        let raw = std::fs::read_to_string(entry.join("manifest.json"))?;
        Ok(serde_json::from_str(&raw)?)
    }

    #[test]
    fn entry_id_collision_preserves_existing_recycle_entry()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu/trash/collision"))?;
        let sentinel = workspace_path.join(".dilu/trash/collision/manifest.json");
        std::fs::write(&sentinel, "original manifest")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let trash = context.workspace().open_dir(".dilu/trash")?;

        assert!(!reserve_entry_dir(&trash, "collision")?);
        assert_eq!(std::fs::read_to_string(sentinel)?, "original manifest");
        Ok(())
    }

    #[test]
    fn delete_moves_file_into_recycle_bin_with_manifest() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join("src"))?;
        std::fs::write(workspace_path.join("src").join("gone.rs"), "fn old() {}\n")?;
        let (context, rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;

        let result = DeleteFileTool.execute(&json!({"path": "src/gone.rs"}), &context)?;
        assert!(
            !result["entry_id"].as_str().unwrap_or("").is_empty(),
            "entry id must be present"
        );
        assert!(!workspace_path.join("src").join("gone.rs").exists());

        let entry = find_single_entry(&workspace_path)?;
        let restored = std::fs::read_to_string(entry.join("payload").join("src").join("gone.rs"))?;
        assert_eq!(restored, "fn old() {}\n");
        let manifest = manifest_of(&entry)?;
        assert_eq!(manifest["version"], 1);
        assert_eq!(manifest["original_path"], "src/gone.rs");
        assert!(manifest["deleted_at"].as_u64().unwrap_or(0) > 0);
        assert_eq!(manifest["size"], 12);

        let rows = rows.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert!(rows.contains(&(
            "authorization_decision".to_owned(),
            "allowed".to_owned(),
            "application_tier".to_owned(),
        )));
        Ok(())
    }

    #[test]
    fn delete_refuses_protected_targets_and_changes_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join(".env"), "API_KEY=x")?;
        std::fs::write(workspace_path.join("MEMORY_MARKER"), "x")?;
        std::fs::create_dir_all(workspace_path.join(".dilu").join("memory"))?;
        std::fs::write(
            workspace_path
                .join(".dilu")
                .join("memory")
                .join("MEMORY.md"),
            "m",
        )?;
        std::fs::write(workspace_path.join(".dilu").join("trust.json"), "{}")?;
        std::fs::create_dir(workspace_path.join("a"))?;
        std::fs::create_dir_all(workspace_path.join("adir"))?;
        std::fs::write(workspace_path.join("adir").join("inner.txt"), "i")?;
        std::fs::write(workspace_path.join("plain.txt"), "p")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("plain.txt", workspace_path.join("a-link"))?;
        let (context, rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;

        let attempts = [
            json!({"path": ".env"}),
            json!({"path": ".dilu/memory/MEMORY.md"}),
            json!({"path": ".dilu/trash"}),
            json!({"path": "a/../.dilu/trust.json"}),
            json!({"path": "adir"}),
            #[cfg(unix)]
            json!({"path": "a-link"}),
            json!({"path": "missing.txt"}),
        ];
        for attempt in &attempts {
            let result = DeleteFileTool.execute(attempt, &context);
            let path = attempt["path"].as_str().unwrap_or("");
            if path == "missing.txt" {
                // 不存在的文件：Io（不存在无东西可删），同样拒绝且不动回收站。
                assert!(
                    matches!(&result, Err(error) if error.kind == ToolErrorKind::Io),
                    "missing file must fail as Io: {result:?}"
                );
            } else {
                assert!(
                    matches!(&result, Err(error) if error.kind == ToolErrorKind::InvalidInput),
                    "deletion of {path} must be refused: {result:?}"
                );
            }
        }

        // 工作区与回收站原样：被拒目标一个都没动。
        assert_eq!(
            std::fs::read_to_string(workspace_path.join(".env"))?,
            "API_KEY=x"
        );
        assert_eq!(
            std::fs::read_to_string(workspace_path.join(".dilu/trust.json"))?,
            "{}"
        );
        assert!(workspace_path.join("adir").join("inner.txt").exists());
        assert!(workspace_path.join("plain.txt").exists());
        #[cfg(unix)]
        assert!(workspace_path.join("a-link").symlink_metadata().is_ok());
        assert!(!trash_root(&workspace_path).exists());

        let rows = rows.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert!(
            rows.contains(&(
                "authorization_decision".to_owned(),
                "denied".to_owned(),
                "credential_policy".to_owned()
            )),
            "credential-like target must emit credential denial audit: {rows:?}"
        );
        Ok(())
    }

    /// 大小写变体必须同样被拦（review recycle-bin-delete P1）：macOS/Windows
    /// 文件系统不区分大小写，`.DILU/memory`、`.DILU/trust.json` 若按字节比较
    /// 会绕过守卫直抵真实 `.dilu` 目录。
    #[test]
    fn guards_reject_case_variant_dilu_paths() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu").join("memory"))?;
        std::fs::write(
            workspace_path
                .join(".dilu")
                .join("memory")
                .join("MEMORY.md"),
            "m",
        )?;
        std::fs::write(workspace_path.join(".dilu").join("trust.json"), "{}")?;
        std::fs::write(workspace_path.join("plain.txt"), "p")?;
        let (context, _rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;

        let attempts = [
            json!({"path": ".DILU/memory/MEMORY.md"}),
            json!({"path": ".Dilu/trust.json"}),
            json!({"path": ".DILU/trash"}),
        ];
        for attempt in &attempts {
            let result = DeleteFileTool.execute(attempt, &context);
            assert!(
                result.is_err(),
                "case-variant .dilu path must be refused: {attempt:?} -> {result:?}"
            );
        }

        // 工作区原样：安全锚一个都没动。
        assert_eq!(
            std::fs::read_to_string(
                workspace_path
                    .join(".dilu")
                    .join("memory")
                    .join("MEMORY.md")
            )?,
            "m"
        );
        assert_eq!(
            std::fs::read_to_string(workspace_path.join(".dilu").join("trust.json"))?,
            "{}"
        );
        assert!(workspace_path.join("plain.txt").exists());
        assert!(!trash_root(&workspace_path).exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn delete_refuses_symlink_parent_into_reserved_zone() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        std::fs::write(workspace_path.join(".dilu/trust.json"), "{}")?;
        std::os::unix::fs::symlink(".dilu", workspace_path.join("state-link"))?;
        let (context, _rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;

        let result = DeleteFileTool.execute(&json!({"path": "state-link/trust.json"}), &context);
        assert!(
            matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput),
            "symlink alias into .dilu must be refused: {result:?}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace_path.join(".dilu/trust.json"))?,
            "{}"
        );
        assert!(!trash_root(&workspace_path).exists());
        Ok(())
    }

    #[test]
    fn restore_returns_entry_to_original_path() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join("note.txt"), "keep me\n")?;
        let (context, rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;
        let deleted = DeleteFileTool.execute(&json!({"path": "note.txt"}), &context)?;
        let entry_id = deleted["entry_id"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("missing entry id"))?
            .to_owned();
        assert!(!workspace_path.join("note.txt").exists());

        let restored = RestoreFileTool.execute(&json!({"entry": entry_id}), &context)?;
        assert_eq!(restored["path"], "note.txt");
        assert_eq!(
            std::fs::read_to_string(workspace_path.join("note.txt"))?,
            "keep me\n"
        );
        assert!(
            !trash_root(&workspace_path).join(&entry_id).exists(),
            "restored entry must be removed from the recycle bin"
        );

        let rows = rows.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let restores = rows
            .iter()
            .filter(|(kind, _, source)| {
                kind == "authorization_decision" && source == "application_tier" && {
                    let _ = kind;
                    true
                }
            })
            .count();
        assert!(restores >= 2, "delete and restore both audited: {rows:?}");
        Ok(())
    }

    #[test]
    fn restore_refuses_tampered_manifest_for_protected_paths()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join("note.txt"), "saved")?;
        let (context, _rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;
        let deleted = DeleteFileTool.execute(&json!({"path": "note.txt"}), &context)?;
        let entry_id = deleted["entry_id"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("missing entry id"))?;
        let entry = trash_root(&workspace_path).join(entry_id);
        let manifest_path = entry.join("manifest.json");
        let payload_path = entry.join("payload/note.txt");
        let credential_payload = entry.join("payload/.env");
        std::fs::rename(&payload_path, &credential_payload)?;
        let mut manifest = manifest_of(&entry)?;
        manifest["original_path"] = json!(".env");
        std::fs::write(&manifest_path, manifest.to_string())?;

        let result = RestoreFileTool.execute(&json!({"entry": entry_id}), &context);
        assert!(
            matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput),
            "tampered credential path must be refused: {result:?}"
        );
        assert!(!workspace_path.join(".env").exists());
        assert!(credential_payload.exists());
        Ok(())
    }

    #[test]
    fn restore_refuses_normalized_reserved_manifest_path() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join("a"))?;
        std::fs::write(workspace_path.join("note.txt"), "saved")?;
        let (context, _rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;
        let deleted = DeleteFileTool.execute(&json!({"path": "note.txt"}), &context)?;
        let entry_id = deleted["entry_id"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("missing entry id"))?;
        let entry = trash_root(&workspace_path).join(entry_id);
        let payload = entry.join("payload/note.txt");
        let payload_parent = entry.join("payload/.dilu");
        std::fs::create_dir_all(entry.join("payload/a"))?;
        std::fs::create_dir_all(&payload_parent)?;
        std::fs::rename(&payload, payload_parent.join("note.txt"))?;
        let manifest_path = entry.join("manifest.json");
        let mut manifest = manifest_of(&entry)?;
        manifest["original_path"] = json!("a/../.dilu/note.txt");
        std::fs::write(manifest_path, manifest.to_string())?;

        let result = RestoreFileTool.execute(&json!({"entry": entry_id}), &context);
        assert!(
            matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput),
            "normalized reserved destination must be refused: {result:?}"
        );
        assert!(!workspace_path.join(".dilu/note.txt").exists());
        assert!(payload_parent.join("note.txt").exists());
        Ok(())
    }

    #[test]
    fn restore_refuses_when_original_path_taken() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join("note.txt"), "v1")?;
        let (context, _rows) = bin_context(&workspace_path, Arc::new(AllowAll))?;
        let deleted = DeleteFileTool.execute(&json!({"path": "note.txt"}), &context)?;
        let entry_id = deleted["entry_id"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("missing entry id"))?
            .to_owned();

        // 用户手改了同名新文件：恢复不得覆盖。
        std::fs::write(workspace_path.join("note.txt"), "user edited v2")?;
        let result = RestoreFileTool.execute(&json!({"entry": entry_id}), &context);
        assert!(
            matches!(&result, Err(error) if error.kind == ToolErrorKind::InvalidInput),
            "restore must refuse to overwrite: {result:?}"
        );
        assert_eq!(
            std::fs::read_to_string(workspace_path.join("note.txt"))?,
            "user edited v2"
        );
        // 回收站条目原样保留。
        let entry = find_single_entry(&workspace_path)?;
        assert!(entry.join("payload").join("note.txt").exists());
        Ok(())
    }

    #[test]
    fn restore_manifest_read_has_a_size_limit() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu/trash/entry"))?;
        std::fs::write(
            workspace_path.join(".dilu/trash/entry/manifest.json"),
            vec![b'x'; 64 * 1024],
        )?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let trash = context.workspace().open_dir(".dilu/trash")?;
        let result = read_to_string_cap(&trash, Path::new("entry/manifest.json"));
        assert!(
            matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput),
            "oversized manifest must fail closed: {result:?}"
        );
        Ok(())
    }

    #[test]
    fn execution_tier_required_for_delete_and_restore() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join("note.txt"), "v1")?;
        use crate::tools::{ApplicationAuthorizer, PermissionTier};
        let read = ApplicationAuthorizer::new(PermissionTier::ReadOnly);
        let write = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let read_context = ToolContext::new(&workspace_path, Arc::new(read))?;
        let write_context = ToolContext::new(&workspace_path, Arc::new(write))?;

        let deleted = DeleteFileTool.execute(&json!({"path": "note.txt"}), &read_context);
        assert!(matches!(
            deleted,
            Err(ref error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));
        let restored = RestoreFileTool.execute(&json!({"entry": "whatever"}), &read_context);
        assert!(matches!(
            restored,
            Err(ref error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));
        let write_delete = DeleteFileTool.execute(&json!({"path": "note.txt"}), &write_context);
        assert!(matches!(
            write_delete,
            Err(ref error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));
        // 写档也不得恢复（review recycle-bin-delete P2：补齐 spec 的另一半）。
        let entry = {
            let full = ApplicationAuthorizer::new(PermissionTier::CommandExecution);
            let full_context = ToolContext::new(&workspace_path, Arc::new(full))?;
            let deleted = DeleteFileTool.execute(&json!({"path": "note.txt"}), &full_context)?;
            deleted["entry_id"]
                .as_str()
                .ok_or_else(|| std::io::Error::other("missing entry_id"))?
                .to_owned()
        };
        let write_restore = RestoreFileTool.execute(&json!({"entry": entry}), &write_context);
        assert!(matches!(
            write_restore,
            Err(ref error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));
        // 拒绝后条目仍在，文件仍未回原位（恢复未发生）。
        assert!(!workspace_path.join("note.txt").exists());
        assert!(trash_root(&workspace_path).join(&entry).exists());
        Ok(())
    }
}

#[cfg(test)]
mod read_pagination {
    #![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）

    //! read_file 分页读取红测试（paginated-read-file）：大文件永不因大小直接失败，
    //! 行窗口 + 游标语义见 change spec。先红（现在无分页实现）后绿。

    use super::tests::{TempDirectory, setup};
    use super::*;
    use crate::tools::{AuthorizationDecision, ToolAuthorizer};
    use std::sync::Arc;

    struct AllowAll;
    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
        fn tier(&self) -> crate::tools::PermissionTier {
            crate::tools::PermissionTier::WorkspaceWrite
        }
    }

    fn write_lines(path: &Path, count: usize) -> std::io::Result<()> {
        use std::fmt::Write as _;
        let mut body = String::new();
        for index in 1..=count {
            let _ = writeln!(body, "line-{index}");
        }
        std::fs::write(path, body)
    }

    /// 1.1 超限文件返回首窗 + 游标而非报错。
    #[test]
    fn oversized_file_returns_window_with_cursor() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        write_lines(
            &workspace_path.join("big.txt"),
            crate::tools::file::READ_WINDOW_LINES as usize + 50,
        )?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(&json!({"path": "big.txt"}), &context)?;
        assert_eq!(
            result["next_offset"].as_u64(),
            Some(crate::tools::file::READ_WINDOW_LINES + 1)
        );
        let total = result["total_lines"].as_u64().expect("total_lines");
        assert_eq!(total, crate::tools::file::READ_WINDOW_LINES + 50);
        let content = result["content"].as_str().expect("content");
        assert_eq!(
            content.lines().count(),
            crate::tools::file::READ_WINDOW_LINES as usize
        );
        assert!(
            content.starts_with("line-1\n"),
            "first window starts at line 1"
        );
        Ok(())
    }

    /// 1.2 顺序翻页覆盖全文件：拼接结果与原文行序一致、无重无漏。
    #[test]
    fn sequential_windows_cover_whole_file() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let total = 37;
        write_lines(&workspace_path.join("mid.txt"), total)?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let mut collected = Vec::new();
        let mut offset = 1_u64;
        loop {
            let result = ReadFileTool.execute(
                &json!({"path": "mid.txt", "offset": offset, "limit": 10}),
                &context,
            )?;
            let content = result["content"].as_str().expect("content").to_owned();
            collected.extend(content.lines().map(str::to_owned));
            match result["next_offset"].as_u64() {
                Some(next) => offset = next,
                None => break,
            }
        }
        let expected: Vec<String> = (1..=total).map(|index| format!("line-{index}")).collect();
        assert_eq!(collected, expected);
        Ok(())
    }

    /// 1.3 尾窗：offset=total-9 恰好最后 10 行。
    #[test]
    fn tail_window_returns_last_lines() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        write_lines(&workspace_path.join("tail.txt"), 1000)?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(
            &json!({"path": "tail.txt", "offset": 991, "limit": 10}),
            &context,
        )?;
        let content = result["content"].as_str().expect("content");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 10);
        assert_eq!(lines.first().copied(), Some("line-991"));
        assert_eq!(lines.last().copied(), Some("line-1000"));
        assert!(result["next_offset"].is_null());
        Ok(())
    }

    /// 1.4 offset 越界自愈：空 content + 真实 total_lines + null 游标。
    #[test]
    fn offset_beyond_end_self_heals() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        write_lines(&workspace_path.join("small.txt"), 5)?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(
            &json!({"path": "small.txt", "offset": 99, "limit": 10}),
            &context,
        )?;
        assert_eq!(result["content"].as_str(), Some(""));
        assert_eq!(result["total_lines"].as_u64(), Some(5));
        assert!(result["next_offset"].is_null());
        Ok(())
    }

    /// 1.5 非法参数拒绝：0、负数、浮点、字符串。
    #[test]
    fn invalid_pagination_input_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        write_lines(&workspace_path.join("x.txt"), 3)?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        for bad in [
            json!({"path": "x.txt", "offset": 0}),
            json!({"path": "x.txt", "offset": -1}),
            json!({"path": "x.txt", "limit": 0}),
            json!({"path": "x.txt", "limit": 1.5}),
            json!({"path": "x.txt", "offset": "1"}),
        ] {
            let result = ReadFileTool.execute(&bad, &context);
            assert!(
                matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput),
                "must reject {bad}"
            );
        }
        Ok(())
    }

    /// 1.6 超长单行截断不失败：标记 + null 锚点。
    #[test]
    fn overlong_line_truncates_without_failing() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let long_line = "x".repeat(crate::tools::file::READ_LINE_CHAR_BUDGET + 100);
        std::fs::write(
            workspace_path.join("longline.txt"),
            format!("first\n{long_line}\nthird\n"),
        )?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(&json!({"path": "longline.txt"}), &context)?;
        let content = result["content"].as_str().expect("content");
        assert!(
            content.contains("[line truncated]"),
            "marker present: {content}"
        );
        let anchors = result["line_anchors"].as_array().expect("anchors");
        assert!(
            anchors[1].is_null(),
            "truncated line anchor must be null: {anchors:?}"
        );
        assert!(!anchors[0].is_null());
        Ok(())
    }

    /// 1.7 分页不绕过守护：凭据路径带窗口参数仍拒。
    #[test]
    fn pagination_does_not_bypass_guards() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join(".env"), "SECRET=1")?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result =
            ReadFileTool.execute(&json!({"path": ".env", "offset": 1, "limit": 1}), &context);
        assert!(matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput));
        Ok(())
    }

    /// 1.8 锚点对齐全文件行号：读窗后编辑窗内行成功、哈希不匹配报 StaleAnchor。
    #[test]
    fn window_anchors_align_with_whole_file_line_numbers() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        write_lines(&workspace_path.join("edit.txt"), 30)?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let read = ReadFileTool.execute(
            &json!({"path": "edit.txt", "offset": 20, "limit": 5}),
            &context,
        )?;
        let anchors = read["line_anchors"].as_array().expect("anchors");
        // 窗口第一行是全文件第 20 行，锚点 line 值必须是 20（而非窗口内相对 1）。
        assert_eq!(anchors[0]["line"].as_u64(), Some(20));
        let hash = anchors[0]["sha256"].as_str().expect("sha").to_owned();

        let edit = EditFileTool.execute(
            &json!({"path": "edit.txt", "line": 20, "sha256": hash, "replacement": "line-20-edited"}),
            &context,
        )?;
        assert!(
            edit.is_object(),
            "edit with window anchor must succeed: {edit}"
        );

        // 篡改哈希仍 StaleAnchor。
        let stale = EditFileTool.execute(
            &json!({"path": "edit.txt", "line": 21, "sha256": "deadbeef", "replacement": "x"}),
            &context,
        );
        assert!(matches!(stale, Err(ref error) if error.kind == ToolErrorKind::StaleAnchor));
        Ok(())
    }

    /// 超长多字节行在字节上限处截读：切割点落在多字节字符中间时必须回退字符边界，
    /// 不允许把「本应截断成功」变成 UTF-8 解码失败；截断行锚点 null、前后行完好。
    #[test]
    fn overlong_multibyte_line_truncates_at_char_boundary() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        // 200_000 个三字节字符 = 600_000 字节，超 READ_LINE_BYTE_CAP 且切割点必劈字符。
        let long_line = "中".repeat(200_000);
        std::fs::write(
            workspace_path.join("cjk.txt"),
            format!("first\n{long_line}\nthird\n"),
        )?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(&json!({"path": "cjk.txt"}), &context)?;
        assert_eq!(result["total_lines"].as_u64(), Some(3));
        let content = result["content"].as_str().expect("content");
        assert!(content.contains("[line truncated]"), "marker present");
        assert!(content.starts_with("first\n"), "preceding line kept");
        assert!(content.ends_with("\nthird"), "trailing line kept");
        let anchors = result["line_anchors"].as_array().expect("anchors");
        assert_eq!(anchors.len(), 3);
        assert!(anchors[1].is_null(), "truncated line anchor must be null");
        assert_eq!(anchors[2]["line"].as_u64(), Some(3));
        Ok(())
    }

    /// 字节上限截读不得吞掉后续行：超长行跳到换行后，尾行照常计数并发锚点。
    #[test]
    fn overlong_line_does_not_swallow_following_lines() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let long_line = "x".repeat(super::READ_LINE_BYTE_CAP * 2);
        std::fs::write(
            workspace_path.join("huge.txt"),
            format!("{long_line}\ntail\n"),
        )?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(&json!({"path": "huge.txt"}), &context)?;
        assert_eq!(result["total_lines"].as_u64(), Some(2));
        assert!(result["next_offset"].is_null());
        let content = result["content"].as_str().expect("content");
        assert!(content.contains("[line truncated]"), "marker present");
        assert!(
            content.ends_with("\ntail"),
            "line after the capped one kept"
        );
        let anchors = result["line_anchors"].as_array().expect("anchors");
        assert_eq!(anchors.len(), 2);
        assert!(anchors[0].is_null());
        assert_eq!(anchors[1]["line"].as_u64(), Some(2));
        Ok(())
    }

    /// 恰好等于字节上限且带换行的行不误判为截读（换行在上限内可见），
    /// 仍由字符预算截断并给 null 锚点；尾行不受影响。
    #[test]
    fn byte_cap_boundary_line_truncates_via_char_budget() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, _) = setup()?;
        let long_line = "a".repeat(super::READ_LINE_BYTE_CAP);
        std::fs::write(
            workspace_path.join("cap.txt"),
            format!("{long_line}\ntail\n"),
        )?;
        let context = ToolContext::new(&workspace_path, Arc::new(AllowAll))?;

        let result = ReadFileTool.execute(&json!({"path": "cap.txt"}), &context)?;
        assert_eq!(result["total_lines"].as_u64(), Some(2));
        let content = result["content"].as_str().expect("content");
        assert!(content.contains("[line truncated]"), "marker present");
        assert!(content.ends_with("\ntail"), "trailing line kept");
        let anchors = result["line_anchors"].as_array().expect("anchors");
        assert_eq!(anchors.len(), 2);
        assert!(anchors[0].is_null());
        assert_eq!(anchors[1]["line"].as_u64(), Some(2));
        Ok(())
    }

    // 让导入的 TempDirectory 不报未使用（setup 已包含它）。
    #[allow(dead_code)]
    fn _keep(temp: &TempDirectory) -> &Path {
        &temp.0
    }
}

#[cfg(test)]
mod read_audit {
    use super::tests::setup;
    use super::*;
    use crate::events::{EventBus, EventSubscriber, LifecycleEvent};
    use std::sync::{Arc, Mutex};

    struct DecisionRows(Arc<Mutex<Vec<(String, String, String)>>>);
    impl EventSubscriber for DecisionRows {
        fn on_event(&self, event: &LifecycleEvent) {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).push((
                event.kind.as_str().to_owned(),
                event.decision.unwrap_or("").to_owned(),
                event.decision_source.unwrap_or("").to_owned(),
            ));
        }
    }

    #[derive(Clone)]
    struct AllowAll;

    impl crate::tools::ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> crate::tools::AuthorizationDecision {
            crate::tools::AuthorizationDecision::Allowed
        }
    }

    /// 凭据拒读审计口径：read_file 全链路对凭据路径的拒绝必须以
    /// source=credential_policy 落账（secret-path-hygiene 口径）。
    /// 旧实现 enforce_read_policy 先拒，其后的 credential 补记分支永不可达，
    /// 审计叙事落成 read_policy（测试直调补记分支所以绿灯，掩盖死分支）。
    #[test]
    fn credential_read_denial_audits_credential_policy_source()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join(".env"), "API_KEY=x")?;

        let mut bus = EventBus::new();
        let rows = Arc::new(Mutex::new(Vec::new()));
        bus.subscribe(Box::new(DecisionRows(rows.clone())));
        let authorizer: Arc<dyn crate::tools::ToolAuthorizer> = Arc::new(AllowAll);
        let context = ToolContext::build(&workspace_path, authorizer)
            .with_event_bus_opt(Some(Arc::new(bus)))
            .finish()
            .map_err(|_| std::io::Error::other("context build failed"))?;

        let result = ReadFileTool.execute(&json!({"path": ".env"}), &context);
        assert!(
            matches!(result, Err(ref error) if error.kind == ToolErrorKind::InvalidInput),
            "credential path must be denied: {result:?}"
        );
        let rows = rows.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert!(
            rows.contains(&(
                "authorization_decision".to_owned(),
                "denied".to_owned(),
                "credential_policy".to_owned()
            )),
            "credential denial must be audited with credential_policy source: {rows:?}"
        );
        Ok(())
    }
}
