use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

/// 前台超时缺省（秒）：schema 文案与本值单源（P3 文案漂移消除）。
const DEFAULT_FOREGROUND_TIMEOUT_SECONDS: u64 = 60;

/// schema description 由本值插值生成，改值不再双写。
fn foreground_timeout_description() -> String {
    format!(
        "Foreground timeout; an exceeded command moves to the background task table (default {DEFAULT_FOREGROUND_TIMEOUT_SECONDS})"
    )
}

pub struct BashTool {
    executable: PathBuf,
    environment: Vec<(OsString, OsString)>,
}

impl BashTool {
    pub fn new(executable: impl Into<PathBuf>, environment: Vec<(OsString, OsString)>) -> Self {
        Self {
            executable: executable.into(),
            environment,
        }
    }
}

impl NativePlugin for BashTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "bash",
            permissions: &[PluginPermission::CommandExecution],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for BashTool {
    fn execute_for_code_mode(
        &self,
        input: &serde_json::Value,
        context: &ToolContext,
        deadline: Instant,
    ) -> Result<serde_json::Value, ToolError> {
        let remaining_seconds = deadline
            .saturating_duration_since(Instant::now())
            .as_secs()
            .min(600);
        if remaining_seconds == 0 {
            return Err(ToolError::new(ToolErrorKind::CommandTimeout));
        }
        let requested_seconds = match input.get("timeout_seconds") {
            None => DEFAULT_FOREGROUND_TIMEOUT_SECONDS,
            Some(value) => value
                .as_u64()
                .filter(|seconds| (1..=600).contains(seconds))
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?,
        };
        let mut bounded_input = input.clone();
        bounded_input["timeout_seconds"] = json!(requested_seconds.min(remaining_seconds).max(1));
        self.execute(&bounded_input, context)
    }

    fn name(&self) -> &'static str {
        "bash"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Run an explicitly authorized Bash command in the selected workspace."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "Bash command text"},
                    "timeout_seconds": {"type": "integer", "minimum": 1, "maximum": 600, "description": foreground_timeout_description()}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        }
    }

    fn action(&self, input: &Value, context: &ToolContext) -> Option<ToolAction> {
        let command = input.get("command").and_then(Value::as_str)?;
        if command.is_empty() {
            return None;
        }
        Some(ToolAction::RunCommand {
            command: command.to_owned(),
            // 与 execute 同源：工作区取 context，不信输入里的 workspace 字段。
            workspace: context.workspace_path().to_path_buf(),
        })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        const DEFAULT_TIMEOUT_SECONDS: u64 = DEFAULT_FOREGROUND_TIMEOUT_SECONDS;
        const POLL_INTERVAL: Duration = Duration::from_millis(100);
        let command_text = input
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let timeout_seconds = match input.get("timeout_seconds") {
            None => DEFAULT_TIMEOUT_SECONDS,
            Some(value) => value
                .as_u64()
                .filter(|seconds| (1..=600).contains(seconds))
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?,
        };
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            let mut command = Command::new(&self.executable);
            command
                .args(["--noprofile", "--norc", "-c", command_text])
                .current_dir(context.workspace_path())
                .env_clear();
            for (name, value) in sanitized_environment(&self.environment) {
                command.env(name, value);
            }
            // 沙箱缝：注入了启动器时命令必须经沙箱执行（ADR-0005）；
            // 沙箱失败 fail closed 报错，不落回直连执行。
            // OsString 保真（收敛K）：非 UTF-8 参数/env 原样进沙箱缝。
            let sandbox_args: Vec<std::ffi::OsString> = ["--noprofile", "--norc", "-c"]
                .iter()
                .map(|item| std::ffi::OsString::from(*item))
                .chain(std::iter::once(std::ffi::OsString::from(command_text)))
                .collect();
            let sandbox_environment: Vec<(std::ffi::OsString, std::ffi::OsString)> =
                sanitized_environment(&self.environment)
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
            let mut child = match context.sandbox.as_ref() {
                Some(sandbox) => sandbox
                    .spawn_sandboxed(
                        &self.executable,
                        &sandbox_args,
                        context.workspace_path(),
                        &sandbox_environment,
                    )
                    .map_err(|error| {
                        ToolError::new(ToolErrorKind::CommandUnavailable)
                            .with_message(error.to_string())
                    })?,
                None => command
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|_| ToolError::new(ToolErrorKind::CommandUnavailable))?,
            };
            let (stdout, stderr) =
                super::background::start_output_readers(&mut child)?;
            let started = Instant::now();
            loop {
                if let Some(status) = child
                    .try_wait()
                    .map_err(|_| ToolError::new(ToolErrorKind::Io))?
                {
                    stdout.wait_finished(Duration::from_millis(100));
                    stderr.wait_finished(Duration::from_millis(100));
                    return Ok(json!({
                        "exit_code": status.code(),
                        "stdout": String::from_utf8_lossy(&super::background::BackgroundTaskTable::output_snapshot(&stdout)),
                        "stderr": String::from_utf8_lossy(&super::background::BackgroundTaskTable::output_snapshot(&stderr))
                    }));
                }
                if started.elapsed() >= Duration::from_secs(timeout_seconds) {
                    return match context.background_tasks() {
                        Some(table) => {
                            let task_id = table.insert_with_output(
                                command_text.to_owned(),
                                child,
                                stdout,
                                stderr,
                            )?;
                            Ok(json!({
                                "backgrounded": true,
                                "task_id": task_id,
                                "timeout_seconds": timeout_seconds
                            }))
                        }
                        None => {
                            let _ = child.kill();
                            let _ = child.wait();
                            Err(ToolError::new(ToolErrorKind::CommandTimeout))
                        }
                    };
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        })
    }
}

pub fn is_sensitive_environment_name(name: &OsStr) -> bool {
    name.to_string_lossy()
        .to_ascii_uppercase()
        .split('_')
        .any(|part| matches!(part, "KEY" | "SECRET" | "TOKEN"))
}

/// 密钥过滤只做一次（宪法 Article 3 相邻面）：直连 Command 与沙箱
/// 两条执行路径共用同一谓词链，新增过滤规则不会漏掉其中一路。
fn sanitized_environment(
    environment: &[(OsString, OsString)],
) -> impl Iterator<Item = (&OsString, &OsString)> {
    environment
        .iter()
        .filter(|(name, _)| !is_sensitive_environment_name(name))
        .map(|(name, value)| (name, value))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::ffi::OsString;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    use serde_json::json;

    use crate::tools::{
        AuthorizationDecision, BashTool, Tool, ToolAction, ToolAuthorizer, ToolContext,
        ToolErrorKind,
    };

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-bash-tools-{}-{}",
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
    struct WorkspaceAuthorizer(PathBuf);

    impl ToolAuthorizer for WorkspaceAuthorizer {
        fn authorize(&self, action: &ToolAction) -> AuthorizationDecision {
            match action {
                ToolAction::RunCommand { workspace, .. } if workspace == &self.0 => {
                    AuthorizationDecision::Allowed
                }
                _ => AuthorizationDecision::Denied,
            }
        }
    }

    #[derive(Clone)]
    struct DenyAll;

    impl ToolAuthorizer for DenyAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Denied
        }
    }

    fn bash_tool() -> BashTool {
        BashTool::new(
            PathBuf::from("/bin/bash"),
            vec![
                (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
                (
                    OsString::from("OPENAI_API_KEY"),
                    OsString::from("should-not-reach-shell"),
                ),
                (OsString::from("service_secret"), OsString::from("hidden")),
                (OsString::from("MCP_ACCESS_TOKEN"), OsString::from("hidden")),
            ],
        )
    }

    /// 沙箱缝（ADR-0005/os-sandbox）：注入启动器后 bash 必须经沙箱 spawn，
    /// 启动失败 fail closed 报 CommandUnavailable（不落回直连）。
    struct RecordingSandbox {
        seen_cwd: std::sync::Mutex<Option<std::path::PathBuf>>,
        seen_program: std::sync::Mutex<Option<std::path::PathBuf>>,
        fail: bool,
    }

    impl super::super::SandboxSpawn for RecordingSandbox {
        fn spawn_sandboxed(
            &self,
            program: &Path,
            _args: &[std::ffi::OsString],
            cwd: &Path,
            _environment: &[(std::ffi::OsString, std::ffi::OsString)],
        ) -> Result<std::process::Child, crate::tools::SandboxSpawnError> {
            *self.seen_program.lock().unwrap() = Some(program.to_path_buf());
            *self.seen_cwd.lock().unwrap() = Some(cwd.to_path_buf());
            if self.fail {
                return Err(crate::tools::SandboxSpawnError::Setup(String::from(
                    "seatbelt compile refused",
                )));
            }
            std::process::Command::new(program)
                .args(["-c", "exit 0"])
                .current_dir(cwd)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .map_err(|error| crate::tools::SandboxSpawnError::Exec(error.to_string()))
        }
    }

    #[cfg(unix)]
    #[test]
    fn sandboxed_bash_routes_through_sandbox_and_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(WorkspaceAuthorizer(std::fs::canonicalize(&workspace_path)?));
        let sandbox = std::sync::Arc::new(RecordingSandbox {
            seen_cwd: std::sync::Mutex::new(None),
            seen_program: std::sync::Mutex::new(None),
            fail: false,
        });
        let context = ToolContext::build(&workspace_path, authorizer.clone())
            .with_sandbox_opt(Some(
                sandbox.clone() as std::sync::Arc<dyn super::super::SandboxSpawn>
            ))
            .finish()?;
        let tool = bash_tool();
        let result = tool.execute(&json!({ "command": "true" }), &context)?;
        assert_eq!(result["exit_code"], json!(0));
        assert_eq!(
            sandbox.seen_program.lock().unwrap().as_ref(),
            Some(&PathBuf::from("/bin/bash"))
        );
        let canonical_workspace = std::fs::canonicalize(&workspace_path)?;
        assert_eq!(
            sandbox.seen_cwd.lock().unwrap().as_ref(),
            Some(&canonical_workspace)
        );

        // fail closed：沙箱拒绝时不得落回直连执行
        let deny = std::sync::Arc::new(RecordingSandbox {
            seen_cwd: std::sync::Mutex::new(None),
            seen_program: std::sync::Mutex::new(None),
            fail: true,
        });
        let context = ToolContext::build(&workspace_path, authorizer.clone())
            .with_sandbox_opt(Some(deny as std::sync::Arc<dyn super::super::SandboxSpawn>))
            .finish()?;
        let error = tool
            .execute(&json!({ "command": "true" }), &context)
            .expect_err("sandbox failure must fail closed");
        assert_eq!(error.kind, ToolErrorKind::CommandUnavailable);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn runs_authorized_command_in_workspace_with_clean_environment()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(WorkspaceAuthorizer(std::fs::canonicalize(&workspace_path)?));
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let tool = bash_tool();

        let result = tool.execute(
            &json!({
                "command": "printf '%s|%s|%s|%s' \"$PWD\" \"${OPENAI_API_KEY-unset}\" \"${service_secret-unset}\" \"${MCP_ACCESS_TOKEN-unset}\"; printf 'failure' >&2; exit 7"
            }),
            &context,
        )?;

        assert_eq!(result["exit_code"], json!(7));
        let canonical_workspace = std::fs::canonicalize(&workspace_path)?;
        assert_eq!(
            result["stdout"],
            json!(format!(
                "{}|unset|unset|unset",
                canonical_workspace.display()
            ))
        );
        assert_eq!(result["stderr"], json!("failure"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn denied_command_does_not_start_a_process() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(DenyAll);
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let tool = bash_tool();

        let result = tool.execute(&json!({"command": "printf started > marker"}), &context);

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));
        assert!(!workspace_path.join("marker").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn timeout_moves_command_to_background_without_killing_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(WorkspaceAuthorizer(std::fs::canonicalize(&workspace_path)?));
        let table = crate::tools::background::BackgroundTaskTable::new();
        let context =
            ToolContext::with_background_tasks(&workspace_path, authorizer.clone(), table.clone())?;
        let tool = bash_tool();

        let result = tool.execute(
            &json!({"command": "sleep 2; printf done > marker", "timeout_seconds": 1}),
            &context,
        )?;

        assert_eq!(result["backgrounded"], json!(true));
        let task_id = result["task_id"].as_u64().ok_or("missing task id")?;
        let status = table.status(task_id).ok_or("task not recorded")?;
        assert!(status["running"].as_bool().ok_or("missing running flag")?);
        // 后台任务不被杀：等它自然退出并写出标记文件
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let status = table.status(task_id).ok_or("task disappeared")?;
        assert_eq!(status["exit_code"], json!(0));
        assert!(workspace_path.join("marker").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn background_status_lists_and_reports_by_id() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(WorkspaceAuthorizer(std::fs::canonicalize(&workspace_path)?));
        let table = crate::tools::background::BackgroundTaskTable::new();
        let context =
            ToolContext::with_background_tasks(&workspace_path, authorizer.clone(), table.clone())?;
        let tool = bash_tool();

        let first = tool.execute(
            &json!({"command": "sleep 2; echo one", "timeout_seconds": 1}),
            &context,
        )?;
        let first_id = first["task_id"].as_u64().ok_or("missing id")?;
        let second = tool.execute(
            &json!({"command": "sleep 2; echo two", "timeout_seconds": 1}),
            &context,
        )?;
        let second_id = second["task_id"].as_u64().ok_or("missing id")?;

        let listing = table.list();
        assert_eq!(listing.as_array().map(Vec::len), Some(2));

        // 等后台任务自然退出后查单个任务，验证输出被收进状态里
        std::thread::sleep(std::time::Duration::from_millis(2500));
        let single = table.status(first_id).ok_or("first missing")?;
        assert!(single["stdout"].as_str().is_some_and(|s| s.contains("one")));
        assert!(table.status(second_id).is_some());
        assert!(table.status(9999).is_none());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn timeout_without_table_returns_typed_error() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(WorkspaceAuthorizer(std::fs::canonicalize(&workspace_path)?));
        let context = ToolContext::new(&workspace_path, authorizer.clone())?;
        let tool = bash_tool();

        let result = tool.execute(
            &json!({"command": "sleep 2", "timeout_seconds": 1}),
            &context,
        );

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::CommandTimeout
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn status_tool_is_read_only_and_denies_bash() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDirectory::new()?;
        let workspace_path = temp.path().join("workspace");
        std::fs::create_dir(&workspace_path)?;
        let authorizer = Arc::new(crate::tools::ApplicationAuthorizer::new(
            crate::tools::PermissionTier::ReadOnly,
        ));
        let table = crate::tools::background::BackgroundTaskTable::new();
        let context =
            ToolContext::with_background_tasks(&workspace_path, authorizer.clone(), table.clone())?;

        let bash_result = bash_tool().execute(&json!({"command": "echo no"}), &context);
        assert!(matches!(
            bash_result,
            Err(error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));

        let status_tool = crate::tools::background::BackgroundStatusTool::new();
        let listing = status_tool.execute(&json!({}), &context)?;
        assert_eq!(listing.as_array().map(Vec::len), Some(0));
        Ok(())
    }
}
