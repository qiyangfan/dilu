//! 长期记忆：扁平文件布局（MEMORY.md 索引 + topics/ 主题文件，ADR-0008）。
//!
//! 项目级 `<workspace>/.dilu/memory/`；用户级 `~/.dilu/memory/` 本模块只留
//! 路径常量与文档（永不全量注入，跨项目流动属后续 change）。模型经三个
//! 记忆工具自编辑（memory tool 执行器模式）：读走既有读类授权动作，
//! 写走写类授权动作；索引是唯一能写 MEMORY.md 的入口并受行数守护。

use std::path::{Path, PathBuf};

use cap_std::fs::Dir;
use serde_json::{Value, json};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::file::atomic_write;
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

/// 项目级记忆目录：`<workspace>/.dilu/memory`（ADR-0008 决策 6）。
pub fn memory_root(workspace: &Path) -> PathBuf {
    workspace.join(".dilu").join("memory")
}

/// 用户级记忆目录（显式 opt-in 才启用；本 change 不接线注入，ADR-0008 决策 6）。
pub const USER_MEMORY_ROOT: &str = ".dilu/memory";

/// MEMORY.md 索引行数上限（防记忆膨胀，ADR-0008 决策 1）。
pub const MEMORY_INDEX_LINE_LIMIT: usize = 200;

/// 会话启动读取索引文本；目录缺失或内容空白返回 None（不自动建目录）。
pub fn load_index(workspace: &Path) -> std::io::Result<Option<String>> {
    let path = memory_root(workspace).join("MEMORY.md");
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(text))
}

/// 会话注入段：与技能索引同构的标题 + 索引正文；空白索引返回 None。
pub fn index_section(workspace: &Path) -> std::io::Result<Option<String>> {
    match load_index(workspace)? {
        Some(text) => Ok(Some(format!(
            "## 长期记忆索引（.dilu/memory）\n\n正文不在此处；用 memory_read 按路径读取主题文件。\n\n{text}"
        ))),
        None => Ok(None),
    }
}

/// 记忆相对路径白名单：仅 `MEMORY.md` 与 `topics/<单层文件名>.md`，
/// 拒绝 `..`、绝对路径、嵌套与扩展名不符（capability-shaped，cap-std 语义）。
fn validate_memory_rel_path(raw: &str, allow_index: bool) -> Result<(String, String), ToolError> {
    let invalid = || ToolError::new(ToolErrorKind::InvalidInput);
    let path = Path::new(raw);
    if path.is_absolute() || raw.starts_with('/') {
        return Err(invalid());
    }
    let mut components = path.components();
    // 首段必须是字面 topics/ 或 MEMORY.md；CurDir(".") 容忍。
    let first = components.next().ok_or_else(invalid)?;
    let first = match first {
        std::path::Component::Normal(name) => name.to_string_lossy().into_owned(),
        std::path::Component::CurDir => {
            return validate_memory_rel_path(raw.strip_prefix("./").unwrap_or(raw), allow_index);
        }
        _ => return Err(invalid()),
    };
    if first == "MEMORY.md" {
        if !allow_index || components.next().is_some() {
            return Err(invalid());
        }
        return Ok((first.to_owned(), "MEMORY.md".to_owned()));
    }
    if first != "topics" {
        return Err(invalid());
    }
    let name = components.next().ok_or_else(invalid)?;
    let name = match name {
        std::path::Component::Normal(name) => name.to_string_lossy().into_owned(),
        _ => return Err(invalid()),
    };
    if components.next().is_some()
        || !name.ends_with(".md")
        || name == ".md"
        || name.ends_with("/.md")
    {
        return Err(invalid());
    }
    Ok(("topics".to_owned(), name))
}

/// 在记忆目录里打开（必要时创建）`topics/` 子目录；目录句柄即能力。
fn open_topics_dir(memory: &Dir) -> Result<Dir, ToolError> {
    // 只读路径：不建目录（同 open_memory_dir 理由，评审 P3）。
    memory
        .open_dir("topics")
        .map_err(|_| ToolError::new(ToolErrorKind::Io))
}

fn open_or_create_topics_dir(memory: &Dir) -> Result<Dir, ToolError> {
    memory
        .create_dir_all("topics")
        .and_then(|()| memory.open_dir("topics"))
        .map_err(|_| ToolError::new(ToolErrorKind::Io))
}

fn open_memory_dir(context: &ToolContext) -> Result<Dir, ToolError> {
    // 只打开不建目录：目录创建只发生在写路径（spec：首次写记忆时创建），
    // 读路径对不存在目录返回 Io，只读档会话不产生建目录副作用（评审 P3）。
    context
        .workspace()
        .open_dir(Path::new(".dilu").join("memory"))
        .map_err(|_| ToolError::new(ToolErrorKind::Io))
}

fn open_or_create_memory_dir(context: &ToolContext) -> Result<Dir, ToolError> {
    let memory_rel = Path::new(".dilu").join("memory");
    context
        .workspace()
        .create_dir_all(&memory_rel)
        .and_then(|()| context.workspace().open_dir(&memory_rel))
        .map_err(|_| ToolError::new(ToolErrorKind::Io))
}

/// 覆盖写前留一层 `.bak` 副本；副本失败即取消覆盖（宪法 Article 4 记忆纪律）。
fn backup_before_overwrite(dir: &Dir, name: &str) -> Result<(), ToolError> {
    // .bak 名先拒再动盘：白名单已挡 .md 之外的名字，这里防未来误用。
    if name.ends_with(".bak") {
        return Err(ToolError::new(ToolErrorKind::InvalidInput));
    }
    match dir.symlink_metadata(name) {
        Ok(metadata) if !metadata.is_file() => Err(ToolError::new(ToolErrorKind::Io)),
        Ok(_) => {
            let mut source = dir
                .open(name)
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            let mut content = Vec::new();
            source
                .read_to_end(&mut content)
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            let backup_name = format!("{name}.bak");
            crate::tools::file::atomic_write(dir, Path::new(&backup_name), &content)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ToolError::new(ToolErrorKind::Io)),
    }
}

/// 行数统计：`\n` 计数 + 末行有无换行的判定；与「行」的通常口径一致。
fn count_lines(content: &str) -> usize {
    let newlines = content.matches('\n').count();
    if content.is_empty() {
        0
    } else if content.ends_with('\n') {
        newlines
    } else {
        newlines + 1
    }
}

fn parse_memory_read(input: &Value) -> Result<(String, String, ToolAction), ToolError> {
    let raw = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    let (first, name) = validate_memory_rel_path(raw, true)?;
    let action = ToolAction::ReadFile {
        path: Path::new(".dilu").join("memory").join(&first).join(&name),
    };
    Ok((first, name, action))
}

fn memory_read_action(input: &Value) -> Option<ToolAction> {
    parse_memory_read(input).ok().map(|(_, _, action)| action)
}

fn memory_read(input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
    let (first, name, action) = parse_memory_read(input)?;
    context.run_authorized(&action, || {
        let memory = open_memory_dir(context)?;
        if first == "MEMORY.md" {
            let text = read_to_string(&memory, "MEMORY.md")?;
            return Ok(json!({"content": text}));
        }
        let topics = open_topics_dir(&memory)?;
        let text = read_to_string(&topics, &name)?;
        Ok(json!({"content": text}))
    })
}

fn read_to_string(dir: &Dir, name: &str) -> Result<String, ToolError> {
    let mut file = dir
        .open(name)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    Ok(text)
}

use std::io::Read as _;

fn parse_memory_write(input: &Value) -> Result<(String, String, &str, ToolAction), ToolError> {
    let raw = input
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    let content = input
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    let (first, name) = validate_memory_rel_path(raw, false)?;
    let action = ToolAction::WriteFile {
        path: Path::new(".dilu").join("memory").join(&first).join(&name),
    };
    Ok((first, name, content, action))
}

fn memory_write_action(input: &Value) -> Option<ToolAction> {
    parse_memory_write(input)
        .ok()
        .map(|(_, _, _, action)| action)
}

fn memory_write(input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
    // 索引不可经 memory_write 写：唯一入口是 memory_index（行数守护在此）。
    let (_first, name, content, action) = parse_memory_write(input)?;
    context.run_authorized(&action, || {
        let memory = open_or_create_memory_dir(context)?;
        let topics = open_or_create_topics_dir(&memory)?;
        backup_before_overwrite(&topics, &name)?;
        write_direct(&topics, &name, content.as_bytes())?;
        Ok(json!({"bytes_written": content.len()}))
    })
}

fn memory_index_target() -> ToolAction {
    ToolAction::WriteFile {
        path: Path::new(".dilu").join("memory").join("MEMORY.md"),
    }
}

fn memory_index_action(_: &Value) -> Option<ToolAction> {
    Some(memory_index_target())
}

fn memory_index(input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
    let content = input
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    let action = memory_index_target();
    // 行数守护放在授权之后：只读档先收 AuthorizationDenied，而非 InvalidInput（评审 P3）。
    context.run_authorized(&action, || {
        let lines = count_lines(content);
        if lines > MEMORY_INDEX_LINE_LIMIT {
            return Err(
                ToolError::new(ToolErrorKind::InvalidInput).with_message(format!(
                    "memory index has {lines} lines, over the limit of {MEMORY_INDEX_LINE_LIMIT}"
                )),
            );
        }
        let memory = open_or_create_memory_dir(context)?;
        backup_before_overwrite(&memory, "MEMORY.md")?;
        write_direct(&memory, "MEMORY.md", content.as_bytes())?;
        Ok(json!({"bytes_written": content.len(), "lines": lines}))
    })
}

/// 覆盖写复用既有 atomic_write（temp+rename+fsync + symlink 拒绝）；
/// 非原子截断窗口会损坏记忆文件，.bak 只能兜旧版（评审 P2）。
fn write_direct(dir: &Dir, name: &str, content: &[u8]) -> Result<(), ToolError> {
    atomic_write(dir, Path::new(name), content)
}

macro_rules! memory_tool_common {
    ($tool:ident, $id:literal, $permission:ident, $description:expr, $schema:expr, $run:ident, $action_fn:ident) => {
        pub struct $tool;

        impl NativePlugin for $tool {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: $id,
                    permissions: &[PluginPermission::$permission],
                }
            }

            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Tool(self)
            }
        }

        impl Tool for $tool {
            fn name(&self) -> &'static str {
                $id
            }

            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: self.name().to_owned(),
                    description: $description.to_owned(),
                    input_schema: $schema,
                }
            }

            // 动作单源（收敛B）：动作推导独立成函数，codemode 门面可预授权，
            // execute 内不再留第二份构建。
            fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
                $action_fn(input)
            }

            fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                $run(input, context)
            }
        }
    };
}

memory_tool_common!(
    MemoryReadTool,
    "memory_read",
    ReadWorkspace,
    "Read the memory index or a memory topic file (paths: MEMORY.md or topics/<name>.md).",
    json!({
        "type": "object",
        "properties": {"path": {"type": "string", "description": "MEMORY.md or topics/<name>.md"}},
        "required": ["path"],
        "additionalProperties": false
    }),
    memory_read,
    memory_read_action
);

memory_tool_common!(
    MemoryWriteTool,
    "memory_write",
    WriteWorkspace,
    "Write a memory topic file topics/<name>.md (existing file backed up as <name>.md.bak).",
    json!({
        "type": "object",
        "properties": {
            "path": {"type": "string", "description": "topics/<name>.md"},
            "content": {"type": "string", "description": "Complete file content"}
        },
        "required": ["path", "content"],
        "additionalProperties": false
    }),
    memory_write,
    memory_write_action
);

memory_tool_common!(
    MemoryIndexTool,
    "memory_index",
    WriteWorkspace,
    "Rewrite the memory index MEMORY.md (line limit enforced here only).",
    json!({
        "type": "object",
        "properties": {"content": {"type": "string", "description": "Complete index content"}},
        "required": ["content"],
        "additionalProperties": false
    }),
    memory_index,
    memory_index_action
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ApplicationAuthorizer, PermissionTier};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempWorkspace(PathBuf);

    impl TempWorkspace {
        fn new() -> std::io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-memory-{}-{}",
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

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn context(
        root: &TempWorkspace,
        authorizer: ApplicationAuthorizer,
    ) -> Result<ToolContext, crate::tools::ToolError> {
        ToolContext::new(root.path(), Arc::new(authorizer))
    }

    /// 行数守护：写超上限的索引被拒绝，错误文本含当前行数与上限（spec 场景 2）。
    #[test]
    fn index_write_over_line_limit_is_rejected_with_counts()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let context = context(&root, authorizer)?;

        let content = (0..MEMORY_INDEX_LINE_LIMIT + 1)
            .map(|index| format!("- line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let result = MemoryIndexTool.execute(&json!({"content": content}), &context);

        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("over-limit index write must be rejected"),
        };
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        let text = error.to_string();
        assert!(
            text.contains(&MEMORY_INDEX_LINE_LIMIT.to_string()),
            "error must carry the limit: {text}"
        );
        assert!(!root.path().join(".dilu/memory/MEMORY.md").exists());
        Ok(())
    }

    /// 上限内的索引写入成功落盘。
    #[test]
    fn index_write_within_limit_succeeds() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let context = context(&root, authorizer)?;

        let content = "- project-layout: 架构笔记\n- api-keys: 密钥轮换记录\n";
        let result = MemoryIndexTool.execute(&json!({"content": content}), &context);
        assert!(result.is_ok(), "index write within limit: {result:?}");

        let stored = std::fs::read_to_string(root.path().join(".dilu/memory/MEMORY.md"))?;
        assert_eq!(stored, content);
        Ok(())
    }

    /// 覆盖写主题文件前留 `.bak` 副本，新内容生效（spec 场景 3）。
    #[test]
    fn topic_overwrite_leaves_backup_copy() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        std::fs::create_dir_all(root.path().join(".dilu/memory/topics"))?;
        std::fs::write(
            root.path().join(".dilu/memory/topics/api-keys.md"),
            "old key notes",
        )?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let context = context(&root, authorizer)?;

        let result = MemoryWriteTool.execute(
            &json!({"path": "topics/api-keys.md", "content": "new key notes"}),
            &context,
        );
        assert!(result.is_ok(), "topic overwrite: {result:?}");

        let updated = std::fs::read_to_string(root.path().join(".dilu/memory/topics/api-keys.md"))?;
        assert_eq!(updated, "new key notes");
        let backup =
            std::fs::read_to_string(root.path().join(".dilu/memory/topics/api-keys.md.bak"))?;
        assert_eq!(backup, "old key notes");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn topic_overwrite_rejects_symlinked_backup() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        let topics = root.path().join(".dilu/memory/topics");
        std::fs::create_dir_all(&topics)?;
        std::fs::write(topics.join("source.md"), "old source")?;
        std::fs::write(topics.join("victim.md"), "protected topic")?;
        std::os::unix::fs::symlink("victim.md", topics.join("source.md.bak"))?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let context = context(&root, authorizer)?;

        let result = MemoryWriteTool.execute(
            &json!({"path": "topics/source.md", "content": "new source"}),
            &context,
        );
        assert!(result.is_err(), "symlinked backup must block overwrite");
        assert_eq!(
            std::fs::read_to_string(topics.join("source.md"))?,
            "old source"
        );
        assert_eq!(
            std::fs::read_to_string(topics.join("victim.md"))?,
            "protected topic"
        );
        Ok(())
    }

    /// 路径白名单：`..`、绝对路径、topics/ 之外的嵌套与索引直写一律拒绝。
    #[test]
    fn path_whitelist_rejects_escape_and_non_topic_paths() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = TempWorkspace::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let context = context(&root, authorizer)?;

        for bad in [
            "../escape.md",
            "/etc/passwd",
            "topics/sub/deep.md",
            "MEMORY.md",
        ] {
            let result = MemoryWriteTool.execute(&json!({"path": bad, "content": "x"}), &context);
            assert!(
                matches!(
                    &result,
                    Err(error) if error.kind == ToolErrorKind::InvalidInput
                ),
                "path {bad} rejected as InvalidInput: {result:?}"
            );
        }
        Ok(())
    }

    /// 读工具：索引与主题文件都可读；缺失文件类型化 Io（读类授权，只读档可用）。
    #[test]
    fn read_tool_reads_index_and_topics() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        std::fs::create_dir_all(root.path().join(".dilu/memory/topics"))?;
        std::fs::write(root.path().join(".dilu/memory/MEMORY.md"), "index here")?;
        std::fs::write(
            root.path().join(".dilu/memory/topics/notes.md"),
            "topic body",
        )?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::ReadOnly);
        let context = context(&root, authorizer)?;

        let index = MemoryReadTool.execute(&json!({"path": "MEMORY.md"}), &context)?;
        assert_eq!(index["content"], "index here");
        let topic = MemoryReadTool.execute(&json!({"path": "topics/notes.md"}), &context)?;
        assert_eq!(topic["content"], "topic body");

        let missing = MemoryReadTool.execute(&json!({"path": "topics/none.md"}), &context);
        assert!(
            matches!(&missing, Err(error) if error.kind == ToolErrorKind::Io),
            "missing file maps to Io: {missing:?}"
        );
        Ok(())
    }

    /// 权限映射：只读档拒绝两个写工具，放行读工具（spec 场景 4）。
    #[test]
    fn read_only_tier_rejects_memory_writes() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::ReadOnly);
        let context = context(&root, authorizer)?;

        let write =
            MemoryWriteTool.execute(&json!({"path": "topics/a.md", "content": "x"}), &context);
        assert!(matches!(write, Err(error) if error.kind == ToolErrorKind::AuthorizationDenied));
        let index = MemoryIndexTool.execute(&json!({"content": "x"}), &context);
        assert!(matches!(index, Err(error) if error.kind == ToolErrorKind::AuthorizationDenied));
        Ok(())
    }

    /// memory_root 返回项目级记忆目录；首次使用目录不存在时不自动创建。
    #[test]
    fn memory_root_is_project_level_and_not_auto_created() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = TempWorkspace::new()?;
        let memory = memory_root(root.path());
        assert_eq!(memory, root.path().join(".dilu/memory"));
        assert!(!memory.exists(), "memory root must not be auto-created");
        Ok(())
    }

    /// load_index：目录缺失/索引空白返回 None；有内容返回文本（spec 场景 5）。
    #[test]
    fn load_index_skips_missing_or_empty_memory() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        assert!(load_index(root.path())?.is_none());

        std::fs::create_dir_all(root.path().join(".dilu/memory"))?;
        std::fs::write(root.path().join(".dilu/memory/MEMORY.md"), "   \n")?;
        assert!(load_index(root.path())?.is_none());

        std::fs::write(root.path().join(".dilu/memory/MEMORY.md"), "real index")?;
        assert_eq!(load_index(root.path())?.as_deref(), Some("real index"));
        Ok(())
    }

    /// 读路径无副作用：目录不存在时返回 Io 且不建目录（评审 P3 修复的回归）。
    #[test]
    fn read_on_missing_memory_dir_returns_io_without_creating()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::ReadOnly);
        let context = context(&root, authorizer)?;

        let missing = MemoryReadTool.execute(&json!({"path": "MEMORY.md"}), &context);
        assert!(
            matches!(&missing, Err(error) if error.kind == ToolErrorKind::Io),
            "missing dir maps to Io: {missing:?}"
        );
        assert!(
            !root.path().join(".dilu/memory").exists(),
            "read path must not create the memory directory"
        );
        Ok(())
    }

    /// 行数统计口径：末行有换行不加一，无换行加一，空串为零。
    #[test]
    fn line_counting_matches_common_expectation() {
        assert_eq!(count_lines(""), 0);
        assert_eq!(count_lines("a\n"), 1);
        assert_eq!(count_lines("a\nb"), 2);
        assert_eq!(count_lines("a\nb\n"), 2);
        assert_eq!(count_lines("a\nb\nc\n"), 3);
    }

    /// 索引覆盖也留 .bak（MEMORY.md 二次写入场景）。
    #[test]
    fn index_overwrite_leaves_backup_copy() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempWorkspace::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);
        let context = context(&root, authorizer)?;

        let first = MemoryIndexTool.execute(&json!({"content": "v1\n"}), &context);
        assert!(first.is_ok(), "first index write: {first:?}");
        let second = MemoryIndexTool.execute(&json!({"content": "v2\n"}), &context);
        assert!(second.is_ok(), "second index write: {second:?}");

        let backup = std::fs::read_to_string(root.path().join(".dilu/memory/MEMORY.md.bak"))?;
        assert_eq!(backup, "v1\n");
        let current = std::fs::read_to_string(root.path().join(".dilu/memory/MEMORY.md"))?;
        assert_eq!(current, "v2\n");
        Ok(())
    }
}
