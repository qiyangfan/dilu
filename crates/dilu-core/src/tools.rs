mod context;
pub(crate) mod file;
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

use crate::tools::delegate::DelegateTool;
pub use background::{BackgroundStatusTool, BackgroundTaskTable};
pub use codemode::{CodeModeLimits, CodeModeTool};
pub use context::{
    ContextCompressTool, ContextControl, ContextDecompressTool, ContextSearchTool,
    ContextStatusTool, OverlayUpdate,
};
pub use file::{EditFileTool, ReadFileTool, WriteFileTool};
pub mod background;
pub mod codemode;
pub mod delegate;
pub use permissions::{ApplicationAuthorizer, PermissionTier};
pub use process::{BashTool, is_sensitive_environment_name};
pub use search::SearchFilesTool;
pub use web::{WebSearchError, WebSearchProvider, WebSearchResult, WebSearchTool};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolAction {
    ReadFile {
        path: PathBuf,
    },
    WriteFile {
        path: PathBuf,
    },
    EditFile {
        path: PathBuf,
    },
    RunCommand {
        command: String,
        workspace: PathBuf,
    },
    SearchFiles {
        query: String,
    },
    WebSearch {
        query: String,
    },
    ReadBackgroundTasks,
    /// 委托子代理：prompt + 请求档位（只能比父会话严）+ 是否后台。
    Delegate {
        prompt: String,
        tier: Option<PermissionTier>,
        background: bool,
    },
    ReadContextControl,
    /// 插件热启停（plugin_manager，ADR-0016 决策 3/7）：改模型可见工具面，
    /// 按执行类审批——只读/写档不得变更能力面（权限只减不增）。
    ManagePlugins,
    /// MCP 服务器工具调用（mcp.<server>.<tool>）；按执行类审批（mcp-client D0）。
    McpCall {
        server: String,
        tool: String,
    },
}

/// 委托深度封顶：父会话(0) → 子代理(1) → 孙代理(2) 后不得再委托。
pub const MAX_DELEGATION_DEPTH: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthorizationDecision {
    Allowed,
    Denied,
    Indeterminate,
}

pub trait ToolAuthorizer: Send + Sync {
    fn authorize(&self, action: &ToolAction) -> AuthorizationDecision;

    /// 本授权器绑定的档位（委托档位继承的基准；只读默认）。
    fn tier(&self) -> PermissionTier {
        PermissionTier::ReadOnly
    }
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
    /// MCP 服务器不可用（连接断开 / 握手失败 / 服务器报错）。
    McpUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolError {
    pub kind: ToolErrorKind,
    /// 可选的补充说明；有值时优先于 kind 默认文本（如委托注记需随错误回传）。
    pub detail: Option<String>,
}

impl ToolError {
    pub const fn new(kind: ToolErrorKind) -> Self {
        Self { kind, detail: None }
    }

    pub fn with_message(mut self, detail: String) -> Self {
        self.detail = Some(detail);
        self
    }
}

impl fmt::Display for ToolError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(detail) = &self.detail {
            return formatter.write_str(detail);
        }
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
            ToolErrorKind::McpUnavailable => "MCP server is unavailable",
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
    /// LSP 前置缝（ADR-0014）：None = 未启用，纯 AST；Some = 先问语义层。
    symbol_enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    /// 委托深度：父会话 0，子代理上下文 1；达 MAX_DELEGATION_DEPTH 即拒再委托。
    delegation_depth: usize,
    /// 委托档位降档注记（宽档请求被压回继承档时填充，随 tool 结果回传）。
    /// Mutex 而非 RefCell：子代理线程要持有整个 ToolContext（Send+Sync 需要）。
    delegation_notes: std::sync::Mutex<Vec<String>>,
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
            symbol_enhancer: None,
            delegation_depth: 0,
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
            symbol_enhancer: None,
            delegation_depth: 0,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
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
            symbol_enhancer: None,
            delegation_depth: 0,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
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
            symbol_enhancer: None,
            delegation_depth: 0,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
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
            symbol_enhancer: None,
            delegation_depth: 0,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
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

    /// LSP 前置缝（只读访问）：工具缝据此先问语义层再降级 AST。
    pub fn symbol_enhancer(&self) -> Option<&Arc<dyn crate::symbol::SymbolNavigationEnhancer>> {
        self.symbol_enhancer.as_ref()
    }

    /// 当前授权档位（委托档位继承的基准）。
    pub fn tier(&self) -> PermissionTier {
        self.authorizer.tier()
    }

    /// 当前委托深度（父会话 0）。
    pub fn delegation_depth(&self) -> usize {
        self.delegation_depth
    }

    /// 委托深度封顶：达上限即拒再委托（宪法 Article 6，design D1）。
    pub fn delegation_depth_exhausted(&self) -> bool {
        self.delegation_depth >= MAX_DELEGATION_DEPTH
    }

    /// 记录委托侧注记（宽档压回继承档等），随 tool 结果回传父会话。
    pub fn push_delegation_note(&self, note: String) {
        if let Ok(mut notes) = self.delegation_notes.lock() {
            notes.push(note);
        }
    }

    /// 取走全部委托注记（取后清空）。
    pub fn take_delegation_notes(&self) -> Vec<String> {
        let mut notes = self
            .delegation_notes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *notes)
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
    symbol_enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    delegation_depth: usize,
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

    /// 下转型钩子：宿主组装期需要取回工具内部句柄（如 delegate runner attach）。
    /// 默认 None；需要下转型的工具自行返回 `Some(self)`。
    fn as_delegate_tool(&self) -> Option<&DelegateTool> {
        None
    }

    /// 下转型钩子：code mode 需组装期 attach 注册表（工具执行期查真名工具）。
    fn as_code_mode_tool(&self) -> Option<&crate::tools::codemode::CodeModeTool> {
        None
    }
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

    /// LSP 前置缝注入（opt-in）：不调即纯 AST（spec lsp-bridge 默认关）。
    pub fn with_symbol_enhancer(
        mut self,
        enhancer: Arc<dyn crate::symbol::SymbolNavigationEnhancer>,
    ) -> Self {
        self.symbol_enhancer = Some(enhancer);
        self
    }

    /// Option 版本：None = 保持关（调用方按配置决定）。
    pub fn with_symbol_enhancer_opt(
        mut self,
        enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    ) -> Self {
        self.symbol_enhancer = enhancer;
        self
    }

    /// 子代理上下文构造：委托深度比父上下文深一层。
    pub fn with_delegation_depth(mut self, depth: usize) -> Self {
        self.delegation_depth = depth;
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
            symbol_enhancer: self.symbol_enhancer,
            delegation_depth: self.delegation_depth,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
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
                kind: ToolErrorKind::AuthorizationDenied,
                detail: None,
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
                kind: ToolErrorKind::AuthorizationIndeterminate,
                detail: None,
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
