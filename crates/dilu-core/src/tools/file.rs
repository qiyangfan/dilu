use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use cap_std::fs::{Dir, File, OpenOptions};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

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
                "Read a UTF-8 file in the selected workspace and return line hashes for safe edits."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"path": {"type": "string", "description": "Workspace-relative file path"}},
                "required": ["path"],
                "additionalProperties": false
            }),
        }
    }
    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        let action = ToolAction::ReadFile { path: path.clone() };

        context.run_authorized(&action, || {
            if is_credential_like_path(&path) {
                context.emit_credential_denial(&action);
            }
            let content = read_file(context.workspace(), &path)?;
            Ok(json!({
                "content": content,
                "line_anchors": line_anchors(&content)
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
    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        reject_reserved_memory_path(&path)?;
        let content = input
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let action = ToolAction::WriteFile { path: path.clone() };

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
    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let path = input_path(input)?;
        reject_reserved_memory_path(&path)?;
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
        let action = ToolAction::EditFile { path: path.clone() };

        context.run_authorized(&action, || {
            if is_credential_like_path(&path) {
                context.emit_credential_denial(&action);
            }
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
fn reject_reserved_memory_path(path: &Path) -> Result<(), ToolError> {
    let mut components = path.components();
    let is_reserved = match (components.next(), components.next()) {
        (Some(first), Some(second)) => {
            first.as_os_str() == ".dilu" && second.as_os_str() == "memory"
        }
        _ => false,
    };
    if is_reserved {
        return Err(
            ToolError::new(ToolErrorKind::InvalidInput).with_message(String::from(
                "paths under .dilu/memory are reserved for memory tools (memory_read/memory_write/memory_index)",
            )),
        );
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

fn line_anchors(content: &str) -> Value {
    json!(
        content
            .split('\n')
            .enumerate()
            .map(|(index, line)| {
                json!({
                    "line": index + 1,
                    "sha256": hash_line(line)
                })
            })
            .collect::<Vec<_>>()
    )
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

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use crate::syntax::SyntaxValidator;
    use crate::tools::{
        AuthorizationDecision, EditFileTool, ReadFileTool, Tool, ToolAction, ToolAuthorizer,
        ToolContext, ToolError, ToolErrorKind, WriteFileTool,
    };
    use std::sync::Arc;

    struct TempDirectory(PathBuf);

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

    struct AllowAll;

    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    fn setup() -> io::Result<(TempDirectory, PathBuf, PathBuf)> {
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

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

    #[test]
    fn reads_file_inside_workspace() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join("note.txt"), "hello")?;
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

        let result = ReadFileTool.execute(&json!({"path": "note.txt"}), &context)?;

        assert_eq!(
            result,
            json!({
                "content": "hello",
                "line_anchors": [{
                    "line": 1,
                    "sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
                }]
            })
        );
        Ok(())
    }

    #[test]
    fn edit_replaces_line_with_matching_anchor_and_preserves_newlines()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let file_path = workspace_path.join("note.txt");
        std::fs::write(&file_path, "alpha\r\nbeta\n")?;
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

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

    fn validated_context<'a>(workspace_path: &'a Path) -> Result<ToolContext<'a>, ToolError> {
        static ALLOW: AllowAll = AllowAll;
        let validator = Arc::new(SyntaxValidator::new());
        ToolContext::with_syntax_validator(workspace_path, &ALLOW, validator)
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

        let result = WriteFileTool.execute(
            &json!({"path": "lib.rs", "content": "fn broken() { let x = ; }\n"}),
            &context,
        )?;

        assert_eq!(result, json!({"bytes_written": 26}));
        Ok(())
    }

    /// 密钥路径默认拒读：.env 读请求类型化拒绝，文件字节不进对话
    /// （secret-path-hygiene，宪法 Article 3）。
    #[test]
    fn read_file_rejects_env_file() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join(".env"), "API_KEY=super-secret")?;
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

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
