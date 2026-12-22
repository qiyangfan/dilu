mod context;
mod file;
mod permissions;
mod process;
mod search;
mod web;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_std::fs::Dir;
use serde_json::Value;

use crate::ToolDefinition;
use crate::plugins::NativePlugin;
use crate::syntax::SyntaxValidator;
pub use background::{BackgroundStatusTool, BackgroundTaskTable};
pub use context::{
    ContextCompressTool, ContextControl, ContextDecompressTool, ContextSearchTool,
    ContextStatusTool, OverlayUpdate,
};
pub use file::{EditFileTool, ReadFileTool, WriteFileTool};
pub mod background;
pub use permissions::{ApplicationAuthorizer, PermissionTier};
pub use process::BashTool;
pub use search::SearchFilesTool;
pub use web::{WebSearchError, WebSearchProvider, WebSearchResult, WebSearchTool};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolAction {
    ReadFile { path: PathBuf },
    WriteFile { path: PathBuf },
    EditFile { path: PathBuf },
    RunCommand { command: String, workspace: PathBuf },
    SearchFiles { query: String },
    WebSearch { query: String },
    ReadBackgroundTasks,
    ReadContextControl,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorizationDecision {
    Allowed,
    Denied,
    Indeterminate,
}

pub trait ToolAuthorizer: Send + Sync {
    fn authorize(&self, action: &ToolAction) -> AuthorizationDecision;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolErrorKind {
    AuthorizationDenied,
    AuthorizationIndeterminate,
    InvalidInput,
    Io,
    StaleAnchor,
    SyntaxInvalid,
    CommandUnavailable,
    CommandTimeout,
    SearchUnavailable,
    SearchFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ToolError {
    pub kind: ToolErrorKind,
}

impl ToolError {
    pub const fn new(kind: ToolErrorKind) -> Self {
        Self { kind }
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self.kind {
            ToolErrorKind::AuthorizationDenied => "tool action was denied",
            ToolErrorKind::AuthorizationIndeterminate => "tool action could not be authorized",
            ToolErrorKind::InvalidInput => "tool input is invalid",
            ToolErrorKind::Io => "tool file operation failed",
            ToolErrorKind::StaleAnchor => "edit anchor is stale",
            ToolErrorKind::SyntaxInvalid => "edit produced invalid syntax",
            ToolErrorKind::CommandUnavailable => "configured shell is unavailable",
            ToolErrorKind::CommandTimeout => "command exceeded its timeout",
            ToolErrorKind::SearchUnavailable => "web search service is unavailable",
            ToolErrorKind::SearchFailed => "search request failed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ToolError {}

pub struct ToolContext<'a> {
    workspace: Dir,
    workspace_path: PathBuf,
    authorizer: &'a dyn ToolAuthorizer,
    background_tasks: Option<BackgroundTaskTable>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<SyntaxValidator>>,
}

impl<'a> ToolContext<'a> {
    /// 分步构造入口：先 build，再按需 with_*，最后 finish 落地工作区。
    /// 统一三种接入（后台表 / 上下文控制）的构造路径，避免 2^N 个组合构造函数。
    pub fn build(
        workspace_path: impl AsRef<Path> + 'a,
        authorizer: &'a dyn ToolAuthorizer,
    ) -> ToolContextBuilder<'a> {
        let workspace_path = workspace_path.as_ref().to_path_buf();
        ToolContextBuilder {
            workspace_path: Box::new(move || workspace_path),
            authorizer,
            background_tasks: None,
            context_control: None,
            syntax_validator: None,
        }
    }

    pub fn new(
        workspace_path: impl AsRef<Path>,
        authorizer: &'a dyn ToolAuthorizer,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            workspace,
            workspace_path,
            authorizer,
            background_tasks: None,
            context_control: None,
            syntax_validator: None,
        })
    }

    /// 接入后台任务表；未接入时 bash 超时返回类型化错误而非转后台。
    pub fn with_background_tasks(
        workspace_path: impl AsRef<Path>,
        authorizer: &'a dyn ToolAuthorizer,
        background_tasks: BackgroundTaskTable,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            workspace,
            workspace_path,
            authorizer,
            background_tasks: Some(background_tasks),
            context_control: None,
            syntax_validator: None,
        })
    }

    /// 接入上下文控制句柄；未接入时四个 context_* 工具返回类型化错误。
    pub fn with_context_control(
        workspace_path: impl AsRef<Path>,
        authorizer: &'a dyn ToolAuthorizer,
        context_control: Arc<ContextControl>,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            workspace,
            workspace_path,
            authorizer,
            background_tasks: None,
            context_control: Some(context_control),
            syntax_validator: None,
        })
    }

    /// 接入语法校验器；未接入时写路径工具跳过校验（旧行为）。
    pub fn with_syntax_validator(
        workspace_path: impl AsRef<Path>,
        authorizer: &'a dyn ToolAuthorizer,
        syntax_validator: Arc<SyntaxValidator>,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            workspace,
            workspace_path,
            authorizer,
            background_tasks: None,
            context_control: None,
            syntax_validator: Some(syntax_validator),
        })
    }

    pub fn background_tasks(&self) -> Option<&BackgroundTaskTable> {
        self.background_tasks.as_ref()
    }

    pub fn context_control(&self) -> Option<&ContextControl> {
        self.context_control.as_deref()
    }

    pub fn syntax_validator(&self) -> Option<&SyntaxValidator> {
        self.syntax_validator.as_deref()
    }

    /// 写盘前语法校验：未接入校验器或语言无注册 grammar 时放行（ADR-0014 降级纪律）。
    pub fn validate_syntax(&self, path: &Path, content: &str) -> Result<(), ToolError> {
        match self.syntax_validator.as_deref() {
            Some(validator) => validator
                .validate(path, content)
                .map_err(|_| ToolError::new(ToolErrorKind::SyntaxInvalid)),
            None => Ok(()),
        }
    }
}

/// ToolContext 分步构造器：字段收集完成后由 finish 统一打开工作区。
pub struct ToolContextBuilder<'a> {
    workspace_path: Box<dyn std::ops::FnOnce() -> PathBuf + 'a>,
    authorizer: &'a dyn ToolAuthorizer,
    background_tasks: Option<BackgroundTaskTable>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<SyntaxValidator>>,
}

impl<'a> ToolContext<'a> {
    pub fn workspace(&self) -> &Dir {
        &self.workspace
    }

    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    pub fn run_authorized<T>(
        &self,
        action: &ToolAction,
        operation: impl FnOnce() -> Result<T, ToolError>,
    ) -> Result<T, ToolError> {
        with_authorization(self.authorizer, action, operation)
    }

    /// 只读授权：状态查询类动作走这里。
    pub fn read_authorized(&self, action: &ToolAction) -> Result<(), ToolError> {
        authorize(self.authorizer, action)
    }
}

pub trait Tool: NativePlugin + Send + Sync {
    fn name(&self) -> &'static str;
    fn definition(&self) -> ToolDefinition;

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError>;
}

fn authorize(authorizer: &dyn ToolAuthorizer, action: &ToolAction) -> Result<(), ToolError> {
    match authorizer.authorize(action) {
        AuthorizationDecision::Allowed => Ok(()),
        AuthorizationDecision::Denied => Err(ToolError::new(ToolErrorKind::AuthorizationDenied)),
        AuthorizationDecision::Indeterminate => {
            Err(ToolError::new(ToolErrorKind::AuthorizationIndeterminate))
        }
    }
}

fn with_authorization<T>(
    authorizer: &dyn ToolAuthorizer,
    action: &ToolAction,
    operation: impl FnOnce() -> Result<T, ToolError>,
) -> Result<T, ToolError> {
    authorize(authorizer, action)?;
    operation()
}

impl<'a> ToolContextBuilder<'a> {
    pub fn with_background_tasks(mut self, tasks: BackgroundTaskTable) -> Self {
        self.background_tasks = Some(tasks);
        self
    }

    pub fn with_context_control(mut self, control: Arc<ContextControl>) -> Self {
        self.context_control = Some(control);
        self
    }

    pub fn with_syntax_validator(mut self, validator: Arc<SyntaxValidator>) -> Self {
        self.syntax_validator = Some(validator);
        self
    }

    pub fn finish(self) -> Result<ToolContext<'a>, ToolError> {
        let workspace_path = (self.workspace_path)();
        let workspace_path = std::fs::canonicalize(&workspace_path)
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(ToolContext {
            workspace,
            workspace_path,
            authorizer: self.authorizer,
            background_tasks: self.background_tasks,
            context_control: self.context_control,
            syntax_validator: self.syntax_validator,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{
        AuthorizationDecision, ToolAction, ToolAuthorizer, ToolError, ToolErrorKind,
        with_authorization,
    };

    struct FixedAuthorizer(AuthorizationDecision);

    impl ToolAuthorizer for FixedAuthorizer {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            self.0
        }
    }

    #[test]
    fn denied_authorization_does_not_run_the_action() {
        let authorizer = FixedAuthorizer(AuthorizationDecision::Denied);
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };
        let executed = Cell::new(false);

        let result = with_authorization(&authorizer, &action, || {
            executed.set(true);
            Ok(())
        });

        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationDenied
            })
        ));
        assert!(!executed.get());
    }

    #[test]
    fn indeterminate_authorization_does_not_run_the_action() {
        let authorizer = FixedAuthorizer(AuthorizationDecision::Indeterminate);
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };
        let executed = Cell::new(false);

        let result = with_authorization(&authorizer, &action, || {
            executed.set(true);
            Ok(())
        });

        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationIndeterminate
            })
        ));
        assert!(!executed.get());
    }

    #[test]
    fn authorized_action_runs_and_returns_its_result() {
        let authorizer = FixedAuthorizer(AuthorizationDecision::Allowed);
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };

        let result = with_authorization(&authorizer, &action, || Ok(7));

        assert_eq!(result, Ok(7));
    }
}
