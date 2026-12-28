use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;

use cap_std::fs::Dir;
use serde_json::{Value, json};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::file::is_credential_like_path;
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

pub struct SearchFilesTool;

impl NativePlugin for SearchFilesTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "search_files",
            permissions: &[PluginPermission::ReadWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for SearchFilesTool {
    fn name(&self) -> &'static str {
        "search_files"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Find exact-case text in UTF-8 files inside the selected workspace."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "minLength": 1, "description": "Literal text to find"}},
                "required": ["query"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        input
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.is_empty())
            .map(|query| ToolAction::SearchFiles {
                query: query.to_owned(),
            })
    }
    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.is_empty())
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            // 读禁区策略（read-zones）：策略损坏时搜索整体拒绝；命中禁区
            // 目录的文件跳过不报，只回 skipped 计数（不回显禁区内的路径名）。
            if context.read_policy().is_poisoned() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message(crate::tools::read_policy::POISONED_POLICY_MESSAGE.to_owned()));
            }
            let mut matches = Vec::new();
            let mut skipped = 0usize;
            let policy = context.read_policy();
            search_directory(
                policy,
                context.workspace(),
                Path::new(""),
                query,
                &mut matches,
                &mut skipped,
            )?;
            Ok(json!({"matches": matches, "skipped": skipped}))
        })
    }
}

fn search_directory(
    policy: &crate::tools::read_policy::ReadPolicy,
    directory: &Dir,
    prefix: &Path,
    query: &str,
    matches: &mut Vec<Value>,
    skipped: &mut usize,
) -> Result<(), ToolError> {
    let mut entries = directory
        .read_dir(".")
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let name = entry.file_name();
        let Some(name) = utf8_entry_name(&name) else {
            continue;
        };
        let relative_path = prefix.join(name);
        let file_type = entry
            .file_type()
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        if file_type.is_dir() {
            let child = directory
                .open_dir(name)
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            // 读禁区（read-zones）：整目录命中即整目录跳过，不再下钻，
            // 不回显禁区内的路径名；poison 已在 execute 前置拒绝。
            if matches!(
                policy.is_denied(&relative_path),
                crate::tools::read_policy::DenyDecision::Denied
            ) {
                *skipped += 1;
                continue;
            }
            search_directory(policy, &child, &relative_path, query, matches, skipped)?;
        } else if file_type.is_file() {
            if matches!(
                policy.is_denied(&relative_path),
                crate::tools::read_policy::DenyDecision::Denied
            ) {
                *skipped += 1;
            } else {
                search_file(directory, name, &relative_path, query, matches)?;
            }
        }
    }

    Ok(())
}

fn utf8_entry_name(name: &OsStr) -> Option<&str> {
    name.to_str()
}

fn search_file(
    directory: &Dir,
    name: &str,
    relative_path: &Path,
    query: &str,
    matches: &mut Vec<Value>,
) -> Result<(), ToolError> {
    // 密钥路径默认减法：凭据形态文件既不读也不报（宪法 Article 3）。
    if is_credential_like_path(relative_path) {
        return Ok(());
    }
    let mut file = directory
        .open(name)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    let Ok(content) = String::from_utf8(bytes) else {
        return Ok(());
    };

    let path = relative_path.to_string_lossy();
    for (index, line) in content.split('\n').enumerate() {
        let excerpt = line.strip_suffix('\r').unwrap_or(line);
        if excerpt.contains(query) {
            matches.push(json!({
                "path": path.as_ref(),
                "line": index + 1,
                "excerpt": excerpt
            }));
        }
    }
    Ok(())
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use super::utf8_entry_name;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use serde_json::json;

    use crate::tools::{
        AuthorizationDecision, SearchFilesTool, Tool, ToolAction, ToolAuthorizer, ToolContext,
        ToolErrorKind,
    };

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-search-tools-{}-{}",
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

    fn setup() -> io::Result<(TempDirectory, PathBuf, PathBuf)> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        let outside_path = temp.path().join("outside");
        std::fs::create_dir(&workspace_path)?;
        std::fs::create_dir(&outside_path)?;
        Ok((temp, workspace_path, outside_path))
    }

    #[test]
    fn searches_workspace_files_and_returns_matching_lines()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, outside_path) = setup()?;
        std::fs::create_dir(workspace_path.join("src"))?;
        std::fs::write(
            workspace_path.join("src/main.rs"),
            "fn main() {\n    let needle = 1;\n    let other = needle + 1;\n    let upper = NEEDLE;\n}\n",
        )?;
        std::fs::write(
            workspace_path.join("binary.dat"),
            [0xff, b'n', b'e', b'e', b'd', b'l', b'e'],
        )?;
        std::fs::write(outside_path.join("hidden.txt"), "needle")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        assert_eq!(
            result,
            json!({"matches": [
                {"path": "src/main.rs", "line": 2, "excerpt": "    let needle = 1;"},
                {"path": "src/main.rs", "line": 3, "excerpt": "    let other = needle + 1;"}
            ], "skipped": 0})
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn search_does_not_follow_symlinks_outside_workspace() -> Result<(), Box<dyn std::error::Error>>
    {
        let (_temp, workspace_path, outside_path) = setup()?;
        std::fs::write(outside_path.join("hidden.txt"), "needle")?;
        std::os::unix::fs::symlink(&outside_path, workspace_path.join("outside-link"))?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        assert_eq!(result, json!({"matches": [], "skipped": 0}));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn detects_non_utf8_file_names_for_skipping() {
        use std::os::unix::ffi::OsStringExt;

        let name = std::ffi::OsString::from_vec(vec![0xff]);

        assert_eq!(utf8_entry_name(&name), None);
    }

    #[test]
    fn rejects_empty_search_query() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = SearchFilesTool.execute(&json!({"query": ""}), &context);

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::InvalidInput
        ));
        Ok(())
    }

    /// 密钥路径默认减法：搜索遍历跳过凭据形态文件——既不读也不出现在结果，
    /// 普通文件照常命中（secret-path-hygiene，宪法 Article 3）。
    #[test]
    fn search_skips_credential_files() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::write(workspace_path.join(".env"), "API_KEY = needle-secret")?;
        std::fs::write(workspace_path.join("server.pem"), "needle-in-pem")?;
        std::fs::write(workspace_path.join("id_rsa"), "needle-in-key")?;
        std::fs::write(workspace_path.join("notes.md"), "needle here")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        let text = result.to_string();
        assert!(text.contains("notes.md"), "ordinary match missing: {text}");
        assert!(
            !text.contains(".env") && !text.contains("server.pem") && !text.contains("id_rsa"),
            "credential files must not appear: {text}"
        );
        Ok(())
    }

    /// 读禁区（read-zones）：保留区与追加清单命中即跳过，只报 skipped
    /// 计数，不回显禁区内的路径名（review P1-2 补规格场景测试）。
    #[test]
    fn search_skips_read_policy_zones_with_count() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu").join("trash"))?;
        std::fs::write(
            workspace_path.join(".dilu").join("trust.json"),
            "needle-in-reserved",
        )?;
        std::fs::write(
            workspace_path.join(".dilu").join("trash").join("entry.bin"),
            "needle-in-trash",
        )?;
        std::fs::create_dir_all(workspace_path.join("vendor-secret"))?;
        std::fs::write(
            workspace_path.join("vendor-secret").join("key.txt"),
            "needle-in-vendor",
        )?;
        std::fs::write(
            workspace_path.join(".dilu").join("read-policy.json"),
            r#"{"additional_denied": ["vendor-secret/**"]}"#,
        )?;
        std::fs::write(workspace_path.join("notes.md"), "needle here")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        assert_eq!(result["skipped"], json!(2));
        let text = result.to_string();
        assert!(text.contains("notes.md"), "ordinary match missing: {text}");
        assert!(
            !text.contains("trust.json")
                && !text.contains("entry.bin")
                && !text.contains("vendor-secret"),
            "denied-zone paths must not appear: {text}"
        );
        Ok(())
    }

    /// 读禁区（read-zones）：策略损坏时搜索整体拒绝（fail closed）。
    #[test]
    fn search_rejects_entirely_when_policy_poisoned() -> Result<(), Box<dyn std::error::Error>> {
        let (_temp, workspace_path, _) = setup()?;
        std::fs::create_dir_all(workspace_path.join(".dilu"))?;
        std::fs::write(
            workspace_path.join(".dilu").join("read-policy.json"),
            "{oops",
        )?;
        std::fs::write(workspace_path.join("notes.md"), "needle here")?;
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context);
        let err = result.expect_err("poisoned policy must reject the whole search");
        assert!(err.to_string().contains("read-policy.json"), "{err}");
        Ok(())
    }
}
