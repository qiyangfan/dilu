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
    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.is_empty())
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let action = ToolAction::SearchFiles {
            query: query.to_owned(),
        };

        context.run_authorized(&action, || {
            let mut matches = Vec::new();
            search_directory(context.workspace(), Path::new(""), query, &mut matches)?;
            Ok(json!({"matches": matches}))
        })
    }
}

fn search_directory(
    directory: &Dir,
    prefix: &Path,
    query: &str,
    matches: &mut Vec<Value>,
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
            search_directory(&child, &relative_path, query, matches)?;
        } else if file_type.is_file() {
            search_file(directory, name, &relative_path, query, matches)?;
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
mod tests {
    use super::utf8_entry_name;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        assert_eq!(
            result,
            json!({"matches": [
                {"path": "src/main.rs", "line": 2, "excerpt": "    let needle = 1;"},
                {"path": "src/main.rs", "line": 3, "excerpt": "    let other = needle + 1;"}
            ]})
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        assert_eq!(result, json!({"matches": []}));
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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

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
        let authorizer = AllowAll;
        let context = ToolContext::new(&workspace_path, &authorizer)?;

        let result = SearchFilesTool.execute(&json!({"query": "needle"}), &context)?;

        let text = result.to_string();
        assert!(text.contains("notes.md"), "ordinary match missing: {text}");
        assert!(
            !text.contains(".env") && !text.contains("server.pem") && !text.contains("id_rsa"),
            "credential files must not appear: {text}"
        );
        Ok(())
    }
}
