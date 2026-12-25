mod context;
pub(crate) mod file;
mod permissions;
mod process;
pub(crate) mod read_policy;
mod search;
mod web;

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use cap_std::fs::Dir;
use serde_json::Value;

use crate::ToolDefinition;
use crate::approval::{
    ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome, prompt_request,
};
use crate::plugins::NativePlugin;
use crate::syntax::SyntaxValidator;

use crate::tools::delegate::DelegateTool;

pub use background::{BackgroundStatusTool, BackgroundTaskTable};
pub use codemode::{CodeModeLimits, CodeModeTool};
pub use context::{
    ContextCompressTool, ContextControl, ContextDecompressTool, ContextSearchTool,
    ContextStatusTool, OverlayUpdate,
};
pub use file::{
    DeleteFileTool, EditFileTool, FileTouch, ReadFileTool, RestoreFileTool, WriteFileTool,
};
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
    /// 删文件进回收站（recycle-bin-delete）：workspace 相对路径，删除 = 移动。
    DeleteFile {
        path: PathBuf,
    },
    /// 从回收站恢复条目到原路径（recycle-bin-delete）；拒绝覆盖已存在文件。
    RestoreFile {
        entry: String,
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
    /// profile：可选内置角色 id（built-in-subagent-roles）；审计透传角色标识。
    Delegate {
        prompt: String,
        tier: Option<PermissionTier>,
        background: bool,
        profile: Option<&'static str>,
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

/// 沙箱启动缝（ADR-0005 / os-sandbox）：把平台沙箱启动器接进 bash 执行路径。
/// 返回 Ok(()) 表示子进程已经按沙箱策略启动；Err 文案必须含原因（fail closed）。
pub trait SandboxSpawn: Send + Sync {
    /// 以给定 argv/cwd/环境启动沙箱子进程，返回已 spawn 的子进程。
    fn spawn_sandboxed(
        &self,
        program: &std::path::Path,
        args: &[String],
        cwd: &std::path::Path,
        environment: &[(String, String)],
    ) -> Result<std::process::Child, String>;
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

/// 审批缝（built-in-subagent-roles 1.5）：拦截器 + 网关的成对快照，
/// delegate 组装子代理时整体继承；后台线程 clone Arc 跨线程重建（P0-1）。
pub struct ApprovalSeam {
    pub interceptor: Option<Arc<dyn ApprovalInterceptor>>,
    pub gateway: Option<Arc<dyn ApprovalGateway>>,
}

pub struct ToolContext {
    workspace: Dir,
    workspace_path: PathBuf,
    /// Arc 而非借用：工具上下文要跨线程重建（后台委托），且测试不再需要
    /// Box::leak 撑生命周期（评审 P1：进程生命周期内逐次泄漏）。
    authorizer: Arc<dyn ToolAuthorizer>,
    background_tasks: Option<BackgroundTaskTable>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<SyntaxValidator>>,
    /// LSP 前置缝（ADR-0014）：None = 未启用，纯 AST；Some = 先问语义层。
    symbol_enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    /// 沙箱启动缝（ADR-0005）：None = 未启用（应用层权限兑底，现状行为）；
    /// Some = bash 子进程必须经沙箱启动。dilu-core 不依赖平台 crate，
    /// 由上层把 dilu-sandbox::SandboxLauncher 适配到本 trait。
    pub sandbox: Option<Arc<dyn SandboxSpawn>>,
    /// 委托深度：父会话 0，子代理上下文 1；达 MAX_DELEGATION_DEPTH 即拒再委托。
    delegation_depth: usize,
    /// 委托档位降档注记（宽档请求被压回继承档时填充，随 tool 结果回传）。
    /// Mutex 而非 RefCell：子代理线程要持有整个 ToolContext（Send+Sync 需要）。
    delegation_notes: std::sync::Mutex<Vec<String>>,
    /// 审计决策事件发射源（None = 静默，测试构造不受影响）。
    event_bus: Option<Arc<crate::events::EventBus>>,
    /// 审批拦截器缝（approval-engine）：None = 缝关闭，档位放行即执行。
    /// 拦截器只能收紧：被档位拒绝的动作不会到达这里。
    /// Arc 而非 &dyn：后台委托线程要 clone 缝跨线程重建 context（built-in-subagent-roles P0-1）。
    approval: Option<Arc<dyn ApprovalInterceptor>>,
    /// Ask 升级的用户询问网关；None 时 Ask 直接拒绝（fail closed，headless 语义）。
    approval_gateway: Option<Arc<dyn ApprovalGateway>>,
    /// 读禁区策略（read-zones）：构造期无条件装载（缺省 = 凭据 ∪ .dilu/**）。
    /// 非 Option：安全默认不依赖接线，任何构造路径行为一致（fail closed）。
    read_policy: crate::tools::read_policy::ReadPolicy,
    /// 父任务预算（built-in-subagent-roles 1.4）：子代理从这 fork 子预算。
    /// Option：缝关闭 = 子代理自建受限预算（行为可预期，不依赖接线）。
    task_budget: Option<Arc<crate::agent::TaskBudget>>,
    /// 父项目指令（P2-3）：None = 父未装，子代理不注入。
    project_instructions: Option<String>,
    /// 继承的上下文压缩阈值（1.6）：Some 时子代理同口径压缩自己的模型视图。
    context_token_limit: Option<u32>,
    file_touch_capture: bool,
    file_touch_prior: std::sync::Mutex<Option<crate::tools::file::FileTouchPrior>>,
}

impl ToolContext {
    /// 分步构造入口：先 build，再按需 with_*，最后 finish 落地工作区。
    /// 统一三种接入（后台表 / 上下文控制）的构造路径，避免 2^N 个组合构造函数。
    pub fn build(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
    ) -> ToolContextBuilder {
        ToolContextBuilder {
            workspace_path: workspace_path.as_ref().to_path_buf(),
            authorizer,
            background_tasks: None,
            context_control: None,
            syntax_validator: None,
            symbol_enhancer: None,
            sandbox: None,
            delegation_depth: 0,
            event_bus: None,
            approval: None,
            approval_gateway: None,
            task_budget: None,
            project_instructions: None,
            context_token_limit: None,
            file_touch_capture: false,
        }
    }

    pub fn new(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            read_policy: crate::tools::read_policy::ReadPolicy::load(&workspace),
            workspace,
            workspace_path,
            authorizer,
            background_tasks: None,
            context_control: None,
            syntax_validator: None,
            symbol_enhancer: None,
            sandbox: None,
            approval: None,
            approval_gateway: None,
            delegation_depth: 0,
            event_bus: None,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
            task_budget: None,
            project_instructions: None,
            context_token_limit: None,
            file_touch_capture: false,
            file_touch_prior: std::sync::Mutex::new(None),
        })
    }

    /// 接入后台任务表；未接入时 bash 超时返回类型化错误而非转后台。
    pub fn with_background_tasks(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
        background_tasks: BackgroundTaskTable,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            read_policy: crate::tools::read_policy::ReadPolicy::load(&workspace),
            workspace,
            workspace_path,
            authorizer,
            background_tasks: Some(background_tasks),
            context_control: None,
            syntax_validator: None,
            symbol_enhancer: None,
            sandbox: None,
            approval: None,
            approval_gateway: None,
            delegation_depth: 0,
            event_bus: None,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
            task_budget: None,
            project_instructions: None,
            context_token_limit: None,
            file_touch_capture: false,
            file_touch_prior: std::sync::Mutex::new(None),
        })
    }

    /// 接入上下文控制句柄；未接入时四个 context_* 工具返回类型化错误。
    pub fn with_context_control(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
        context_control: Arc<ContextControl>,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            read_policy: crate::tools::read_policy::ReadPolicy::load(&workspace),
            workspace,
            workspace_path,
            authorizer,
            background_tasks: None,
            context_control: Some(context_control),
            syntax_validator: None,
            symbol_enhancer: None,
            sandbox: None,
            approval: None,
            approval_gateway: None,
            delegation_depth: 0,
            event_bus: None,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
            task_budget: None,
            project_instructions: None,
            context_token_limit: None,
            file_touch_capture: false,
            file_touch_prior: std::sync::Mutex::new(None),
        })
    }

    /// 接入语法校验器；未接入时写路径工具跳过校验（旧行为）。
    pub fn with_syntax_validator(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
        syntax_validator: Arc<SyntaxValidator>,
    ) -> Result<Self, ToolError> {
        let workspace_path =
            std::fs::canonicalize(workspace_path).map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(Self {
            read_policy: crate::tools::read_policy::ReadPolicy::load(&workspace),
            workspace,
            workspace_path,
            authorizer,
            background_tasks: None,
            context_control: None,
            syntax_validator: Some(syntax_validator),
            symbol_enhancer: None,
            sandbox: None,
            approval: None,
            approval_gateway: None,
            delegation_depth: 0,
            event_bus: None,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
            task_budget: None,
            project_instructions: None,
            context_token_limit: None,
            file_touch_capture: false,
            file_touch_prior: std::sync::Mutex::new(None),
        })
    }

    pub fn background_tasks(&self) -> Option<&BackgroundTaskTable> {
        self.background_tasks.as_ref()
    }

    /// 审批缝读取（built-in-subagent-roles 1.5）：delegate 组装子代理时
    /// 继承父代理的拦截器与网关，审批策略不因委托丢失。
    /// Arc 返回：后台委托线程 clone 后跨线程重建子 context（P0-1）。
    pub fn approval(&self) -> ApprovalSeam {
        ApprovalSeam {
            interceptor: self.approval.clone(),
            gateway: self.approval_gateway.clone(),
        }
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

    /// 审计事件总线（audit-event-stream）：委托链继承用，子代理判定同一账本。
    pub fn event_bus(&self) -> Option<Arc<crate::events::EventBus>> {
        self.event_bus.clone()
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
pub struct ToolContextBuilder {
    workspace_path: PathBuf,
    authorizer: Arc<dyn ToolAuthorizer>,
    background_tasks: Option<BackgroundTaskTable>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<SyntaxValidator>>,
    symbol_enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    sandbox: Option<Arc<dyn SandboxSpawn>>,
    delegation_depth: usize,
    /// 事件总线引用（audit-event-stream）：None = 不发射决策事件（测试构造）。
    event_bus: Option<Arc<crate::events::EventBus>>,
    /// 审批缝（approval-engine）：None = 关闭。Arc：后台委托跨线程共享（P0-1）。
    approval: Option<Arc<dyn ApprovalInterceptor>>,
    approval_gateway: Option<Arc<dyn ApprovalGateway>>,
    task_budget: Option<Arc<crate::agent::TaskBudget>>,
    /// 继承的上下文压缩阈值（1.6）。
    context_token_limit: Option<u32>,
    file_touch_capture: bool,
    /// 父项目指令（P2-3）：delegate 组装子代理时同面注入。
    project_instructions: Option<String>,
}

impl ToolContextBuilder {
    pub fn finish(self) -> Result<ToolContext, ToolError> {
        let workspace_path = self.workspace_path;
        let workspace_path = std::fs::canonicalize(&workspace_path)
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let workspace = Dir::open_ambient_dir(&workspace_path, cap_std::ambient_authority())
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        Ok(ToolContext {
            read_policy: crate::tools::read_policy::ReadPolicy::load(&workspace),
            workspace,
            workspace_path,
            authorizer: self.authorizer,
            background_tasks: self.background_tasks,
            context_control: self.context_control,
            syntax_validator: self.syntax_validator,
            symbol_enhancer: self.symbol_enhancer,
            sandbox: self.sandbox,
            delegation_depth: self.delegation_depth,
            event_bus: self.event_bus,
            approval: self.approval,
            approval_gateway: self.approval_gateway,
            task_budget: self.task_budget,
            context_token_limit: self.context_token_limit,
            project_instructions: self.project_instructions,
            delegation_notes: std::sync::Mutex::new(Vec::new()),
            file_touch_capture: self.file_touch_capture,
            file_touch_prior: std::sync::Mutex::new(None),
        })
    }
}

impl ToolContext {
    /// 父任务预算读取（built-in-subagent-roles 1.4）：子代理 fork 用。
    pub fn task_budget(&self) -> Option<Arc<crate::agent::TaskBudget>> {
        self.task_budget.clone()
    }

    /// 父项目指令读取（P2-3，design D9）：delegate 组装子代理时同面注入。
    pub fn project_instructions(&self) -> Option<String> {
        self.project_instructions.clone()
    }

    /// 继承的上下文压缩阈值（1.6）：delegate 组装子代理时同口径注入。
    pub fn context_token_limit(&self) -> Option<u32> {
        self.context_token_limit
    }

    /// 审计事件总线注入（测试直构造路径）：不调 = 不发射。
    pub fn with_event_bus_opt(mut self, bus: Option<Arc<crate::events::EventBus>>) -> Self {
        self.event_bus = bus;
        self
    }
}

impl ToolContext {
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
        self.emit_decision(action);
        authorize(self.authorizer.as_ref(), action)?;
        self.enforce_approval(action)?;
        with_authorization(self.authorizer.as_ref(), action, || {
            self.capture_file_touch_prior(action);
            operation()
        })
    }

    fn capture_file_touch_prior(&self, action: &ToolAction) {
        if !self.file_touch_capture {
            return;
        }
        let path = match action {
            ToolAction::WriteFile { path } | ToolAction::EditFile { path } => path,
            _ => return,
        };

        let (resolved, existed) = match self.workspace.canonicalize(path) {
            Ok(resolved) => (resolved, true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let Some(file_name) = path.file_name() else {
                    return;
                };
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty());
                let parent = parent.unwrap_or_else(|| Path::new("."));
                match self.workspace.canonicalize(parent) {
                    Ok(parent) => (parent.join(file_name), false),
                    Err(_) => (path.to_path_buf(), true),
                }
            }
            Err(_) => (path.to_path_buf(), true),
        };

        let mut touch = crate::tools::file::FileTouchPrior {
            path: resolved.clone(),
            existed,
            prior: None,
            oversize: false,
        };
        if existed
            && self.read_policy.is_denied(&resolved)
                == crate::tools::read_policy::DenyDecision::Allowed
        {
            match self.workspace.metadata(&resolved) {
                Ok(metadata) if metadata.is_file() => {
                    if metadata.len() > crate::tools::file::FILE_TOUCH_SNAPSHOT_LIMIT {
                        touch.oversize = true;
                    } else if let Ok(file) = self.workspace.open(&resolved) {
                        let mut bytes = Vec::new();
                        use std::io::Read as _;
                        match file
                            .take(crate::tools::file::FILE_TOUCH_SNAPSHOT_LIMIT + 1)
                            .read_to_end(&mut bytes)
                        {
                            Ok(_)
                                if bytes.len() as u64
                                    <= crate::tools::file::FILE_TOUCH_SNAPSHOT_LIMIT =>
                            {
                                touch.prior = Some(bytes);
                            }
                            Ok(_) => touch.oversize = true,
                            Err(_) => {}
                        }
                    }
                }
                _ => {}
            }
        }
        let mut pending = self
            .file_touch_prior
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *pending = Some(touch);
    }

    pub(crate) fn take_file_touch_prior(&self) -> Option<crate::tools::file::FileTouchPrior> {
        // 锁中毒透传而非静默丢：静默 None 会让回滚把中间态当新建误删进回收站。
        self.file_touch_prior
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// 只读授权：状态查询类动作走这里。
    pub fn read_authorized(&self, action: &ToolAction) -> Result<(), ToolError> {
        self.emit_decision(action);
        authorize(self.authorizer.as_ref(), action)?;
        self.enforce_approval(action)
    }

    /// 接入审批拦截器（approval-engine，只收紧）：不调 = 缝关闭。
    /// Arc 入参：缝要被后台委托线程跨线程共享（built-in-subagent-roles P0-1）。
    pub fn with_approval(mut self, interceptor: Arc<dyn ApprovalInterceptor>) -> Self {
        self.approval = Some(interceptor);
        self
    }

    /// 接入 Ask 升级的用户询问网关；不调时 Ask 直接拒绝（fail closed）。
    pub fn with_gateway(mut self, gateway: Arc<dyn ApprovalGateway>) -> Self {
        self.approval_gateway = Some(gateway);
        self
    }

    /// 审批拦截点（approval-engine design D2）：档位判定之后、工具执行之前。
    /// Deny 带理由进错误 detail；Ask 无网关 / 拒绝 / 超时一律拒绝（fail closed）。
    fn enforce_approval(&self, action: &ToolAction) -> Result<(), ToolError> {
        let Some(interceptor) = self.approval.as_deref() else {
            return Ok(());
        };
        match interceptor.decide(action, self.authorizer.tier()) {
            ApprovalDecision::Allow => Ok(()),
            ApprovalDecision::Deny(reason) => {
                // 审批面补记（宪法 Article 8）：档位事件已记 allowed，此处以
                // source=approval_interceptor 补一条 denied，账面与结果一致。
                self.emit_approval_denial(action, "approval_interceptor");
                Err(ToolError::new(ToolErrorKind::AuthorizationDenied).with_message(reason))
            }
            ApprovalDecision::Ask(rationale) => match self.approval_gateway.as_deref() {
                Some(gateway) => {
                    let mut request = prompt_request(action);
                    request.rationale = rationale;
                    let outcome = gateway.prompt(request);
                    let decision = matches!(outcome, PromptOutcome::Approved);
                    self.emit_prompt_decision(action, decision);
                    match outcome {
                        PromptOutcome::Approved => {
                            if let Some(interceptor) = self.approval.as_deref() {
                                interceptor.note_approval(action, self.authorizer.tier());
                            }
                            Ok(())
                        }
                        PromptOutcome::Declined | PromptOutcome::TimedOut => {
                            Err(ToolError::new(ToolErrorKind::AuthorizationDenied)
                                .with_message("approval prompt declined or timed out".to_owned()))
                        }
                    }
                }
                None => {
                    // Ask 无网关（headless）：fail closed 拒绝并补记 denied。
                    self.emit_approval_denial(action, "approval_interceptor");
                    Err(
                        ToolError::new(ToolErrorKind::AuthorizationDenied).with_message(
                            "approval required but no prompt gateway available".to_owned(),
                        ),
                    )
                }
            },
        }
    }

    /// 审批面拒绝的审计补记：档位层已记 allowed，拦截器 deny / 无网关时
    /// 以 source=approval_interceptor 补一条 denied（tasks 4.1 三来源之一
    /// 由 user_prompt/ai_review 文案承担；这里保证「拦截」有账可查）。
    fn emit_approval_denial(&self, action: &ToolAction, source: &'static str) {
        let Some(bus) = self.event_bus.as_ref() else {
            return;
        };
        let (action_name, target_digest) = audit_action_fields(action);
        bus.emit(&crate::events::LifecycleEvent::authorization_decision(
            action_name,
            target_digest,
            "denied",
            source,
        ));
    }

    /// 询问结局的审计补记（audit-event-stream）：source=user_prompt，
    /// 与档位判定（application_tier）区分来源；无总线静默。
    fn emit_prompt_decision(&self, action: &ToolAction, allowed: bool) {
        let Some(bus) = self.event_bus.as_ref() else {
            return;
        };
        let (action_name, target_digest) = audit_action_fields(action);
        bus.emit(&crate::events::LifecycleEvent::authorization_decision(
            action_name,
            target_digest,
            if allowed { "allowed" } else { "denied" },
            "user_prompt",
        ));
    }

    /// 审计决策事件（audit-event-stream）：记决策而非调用——只落动作类型 +
    /// 目标摘要 + 决策 + 来源，不含命令原文与凭据。
    fn emit_decision(&self, action: &ToolAction) {
        let Some(bus) = self.event_bus.as_ref() else {
            return;
        };
        let decision = match self.authorizer.authorize(action) {
            AuthorizationDecision::Allowed => "allowed",
            AuthorizationDecision::Denied => "denied",
            AuthorizationDecision::Indeterminate => "indeterminate",
        };
        let (action_name, target_digest) = audit_action_fields(action);
        bus.emit(&crate::events::LifecycleEvent::authorization_decision(
            action_name,
            target_digest,
            decision,
            "application_tier",
        ));
    }

    /// 凭据拒读的审计补记（secret-path-hygiene）：拦截发生在授权之后的
    /// operation 内，授权层已记 allowed，此处以 source=credential_policy
    /// 补一条 denied，审计叙事才与实际结果一致（宪法 Article 8）。
    pub fn emit_credential_denial(&self, action: &ToolAction) {
        self.emit_denied_decision(action, "credential_policy");
    }

    /// 读禁区拒读的审计补记（read-zones）：同 credential 口径，
    /// source=read_policy（design D5）。
    pub fn emit_read_policy_denial(&self, action: &ToolAction) {
        self.emit_denied_decision(action, "read_policy");
    }

    /// denied 决策补记的公共尾部（credential/read_policy 同型）。
    fn emit_denied_decision(&self, action: &ToolAction, source: &'static str) {
        let Some(bus) = self.event_bus.as_ref() else {
            return;
        };
        let (action_name, target_digest) = audit_action_fields(action);
        bus.emit(&crate::events::LifecycleEvent::authorization_decision(
            action_name,
            target_digest,
            "denied",
            source,
        ));
    }

    /// 读禁区策略（read-zones）：工具执行点据此拒读/跳过。
    pub(crate) fn read_policy(&self) -> &crate::tools::read_policy::ReadPolicy {
        &self.read_policy
    }
}

pub trait Tool: NativePlugin + Send + Sync {
    fn name(&self) -> &'static str;
    fn definition(&self) -> ToolDefinition;

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError>;

    /// 授权动作推导（单一事实源）：工具自己声明本次输入对应的 ToolAction，
    /// code mode 门面等外部预授权方从这里取，不再维护第二份名字→动作映射。
    /// None = 无法从输入构造动作，调用方必须 fail closed 拒绝。
    /// execute 内部仍走 run_authorized（同一引擎），本方法只消除映射漂移。
    fn action(&self, input: &Value, context: &ToolContext) -> Option<ToolAction> {
        let _ = (input, context);
        None
    }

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

/// 审计决策事件的动作类型与目标摘要（audit-event-stream D3）：所有目标
/// 一律只落摘要（spec 措辞以摘要为准）；决策字段记录判定结果，不含原文。
pub(crate) fn audit_action_fields(action: &ToolAction) -> (&'static str, Option<String>) {
    match action {
        ToolAction::ReadFile { path }
        | ToolAction::WriteFile { path }
        | ToolAction::EditFile { path } => {
            let name = match action {
                ToolAction::ReadFile { .. } => "read_file",
                ToolAction::WriteFile { .. } => "write_file",
                _ => "edit_file",
            };
            (
                name,
                Some(crate::events::digest_prefix(&path.to_string_lossy())),
            )
        }
        ToolAction::RunCommand { command, .. } => {
            ("run_command", Some(crate::events::digest_prefix(command)))
        }
        ToolAction::SearchFiles { query } => {
            ("search_files", Some(crate::events::digest_prefix(query)))
        }
        ToolAction::WebSearch { query } => {
            ("web_search", Some(crate::events::digest_prefix(query)))
        }
        ToolAction::ReadBackgroundTasks => ("read_background_tasks", None),
        ToolAction::Delegate { prompt, .. } => {
            ("delegate", Some(crate::events::digest_prefix(prompt)))
        }
        ToolAction::ReadContextControl => ("read_context_control", None),
        ToolAction::ManagePlugins => ("plugin_manager", None),
        ToolAction::McpCall { server, tool } => (
            "mcp_call",
            Some(crate::events::digest_prefix(&format!("{server}.{tool}"))),
        ),
        ToolAction::DeleteFile { .. } | ToolAction::RestoreFile { .. } => {
            // 审计目标：删除落原相对路径摘要；恢复以条目 id 摘要落账（id 无敏感原文）。
            let target = match action {
                ToolAction::DeleteFile { path } => path.to_string_lossy().into_owned(),
                ToolAction::RestoreFile { entry } => entry.clone(),
                _ => String::new(),
            };
            (
                "file_recycle_bin",
                Some(crate::events::digest_prefix(&target)),
            )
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

impl ToolContextBuilder {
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

    /// 沙箱启动器注入（opt-in）：不调 = 无沙箱（现状行为，spec os-sandbox）。
    pub fn with_sandbox_opt(mut self, sandbox: Option<Arc<dyn SandboxSpawn>>) -> Self {
        self.sandbox = sandbox;
        self
    }

    /// 子代理上下文构造：委托深度比父上下文深一层。
    pub fn with_delegation_depth(mut self, depth: usize) -> Self {
        self.delegation_depth = depth;
        self
    }

    /// 审计决策事件总线注入（audit-event-stream）：不调 = 不发射（测试构造零行为）。
    pub fn with_event_bus_opt(mut self, bus: Option<Arc<crate::events::EventBus>>) -> Self {
        self.event_bus = bus;
        self
    }

    /// 审批拦截器注入（approval-engine）：不调 = 缝关闭。Arc 直接入缝。
    pub fn with_approval_opt(mut self, interceptor: Option<Arc<dyn ApprovalInterceptor>>) -> Self {
        self.approval = interceptor;
        self
    }

    /// Ask 升级网关注入（approval-engine）：不调 = Ask 直接拒绝。Arc 直接入缝。
    pub fn with_approval_gateway_opt(mut self, gateway: Option<Arc<dyn ApprovalGateway>>) -> Self {
        self.approval_gateway = gateway;
        self
    }

    /// 父任务预算注入（built-in-subagent-roles 1.4）：不调 = 缝关闭。
    pub fn with_task_budget_opt(mut self, budget: Option<Arc<crate::agent::TaskBudget>>) -> Self {
        self.task_budget = budget;
        self
    }

    /// 父项目指令注入（P2-3，design D9）：不调 = 子代理不注入项目指令。
    pub fn with_project_instructions_opt(mut self, instructions: Option<String>) -> Self {
        self.project_instructions = instructions;
        self
    }

    /// 上下文压缩阈值注入（1.6）：宿主把继承值传给 delegate，子代理同口径。
    pub fn with_context_token_limit(mut self, limit: Option<u32>) -> Self {
        self.context_token_limit = limit;
        self
    }

    /// Agent 回滚缝：在最终授权检查之后读取 prior；普通调用不启用。
    pub(crate) fn with_file_touch_capture(mut self, enabled: bool) -> Self {
        self.file_touch_capture = enabled;
        self
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;

    use super::{
        AuthorizationDecision, ToolAction, ToolAuthorizer, ToolContext, ToolError, ToolErrorKind,
        with_authorization,
    };
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    #[derive(Clone)]
    struct FixedAuthorizer(AuthorizationDecision);

    impl ToolAuthorizer for FixedAuthorizer {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            self.0
        }
    }

    /// 审计决策事件（audit-event-stream）：run_authorized 经总线发射
    /// authorization_decision；无总线时零行为不 panic。
    #[test]
    fn run_authorized_emits_audit_decision_events() {
        use crate::events::{EventBus, EventSubscriber, LifecycleEvent};
        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

        struct SharedCapturing(std::sync::Arc<Mutex<Vec<String>>>);
        impl EventSubscriber for SharedCapturing {
            fn on_event(&self, event: &LifecycleEvent) {
                self.0
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(event.kind.as_str().to_owned());
            }
        }

        static NEXT_WS: AtomicU64 = AtomicU64::new(0);
        let ws = std::env::temp_dir().join(format!(
            "dilu-audit-test-{}-{}",
            std::process::id(),
            NEXT_WS.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&ws).unwrap();

        let mut bus = EventBus::new();
        let events = std::sync::Arc::new(Mutex::new(Vec::new()));
        bus.subscribe(Box::new(SharedCapturing(events.clone())));

        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Allowed));
        let context = ToolContext::build(ws.clone(), authorizer.clone())
            .with_event_bus_opt(Some(std::sync::Arc::new(bus)))
            .finish()
            .unwrap();
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };
        let _ = context.run_authorized(&action, || Ok::<(), ToolError>(()));

        let kinds = events.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(kinds, vec!["authorization_decision"]);
        std::fs::remove_dir_all(&ws).ok();
    }

    #[test]
    fn denied_write_does_not_capture_prior_bytes() {
        static NEXT_WS: AtomicU64 = AtomicU64::new(0);
        let workspace = std::env::temp_dir().join(format!(
            "dilu-denied-touch-{}-{}",
            std::process::id(),
            NEXT_WS.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("secret.txt"), "secret").unwrap();
        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Denied));
        let context = ToolContext::build(&workspace, authorizer.clone())
            .with_file_touch_capture(true)
            .finish()
            .unwrap();
        let action = ToolAction::WriteFile {
            path: PathBuf::from("secret.txt"),
        };

        assert!(
            context
                .run_authorized(&action, || Ok::<(), ToolError>(()))
                .is_err()
        );
        assert!(context.take_file_touch_prior().is_none());
        std::fs::remove_dir_all(workspace).ok();
    }

    #[test]
    fn write_capture_respects_read_policy() {
        static NEXT_WS: AtomicU64 = AtomicU64::new(0);
        let workspace = std::env::temp_dir().join(format!(
            "dilu-policy-touch-{}-{}",
            std::process::id(),
            NEXT_WS.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(workspace.join(".dilu")).unwrap();
        std::fs::write(workspace.join(".dilu/trust.json"), "secret").unwrap();
        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Allowed));
        let context = ToolContext::build(&workspace, authorizer.clone())
            .with_file_touch_capture(true)
            .finish()
            .unwrap();
        let action = ToolAction::WriteFile {
            path: PathBuf::from(".dilu/trust.json"),
        };

        context
            .run_authorized(&action, || Ok::<(), ToolError>(()))
            .unwrap();
        let prior = context.take_file_touch_prior().unwrap();
        assert!(prior.existed);
        assert!(prior.prior.is_none());
        std::fs::remove_dir_all(workspace).ok();
    }

    /// denied 判定同样落行且带 decision=denied（spec Req2：放行/拒绝/存疑都留痕）。
    #[test]
    fn run_authorized_denied_emits_denied_decision() {
        use crate::events::{EventBus, EventSubscriber, LifecycleEvent};
        use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

        struct DecisionCapture(std::sync::Arc<Mutex<Vec<(String, String, String)>>>);
        impl EventSubscriber for DecisionCapture {
            fn on_event(&self, event: &LifecycleEvent) {
                self.0.lock().unwrap_or_else(|p| p.into_inner()).push((
                    event.kind.as_str().to_owned(),
                    event.decision.unwrap_or("").to_owned(),
                    event.decision_source.unwrap_or("").to_owned(),
                ));
            }
        }

        static NEXT_WS3: AtomicU64 = AtomicU64::new(0);
        let ws3 = std::env::temp_dir().join(format!(
            "dilu-audit-test3-{}-{}",
            std::process::id(),
            NEXT_WS3.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&ws3).unwrap();

        let mut bus = EventBus::new();
        let decisions = std::sync::Arc::new(Mutex::new(Vec::new()));
        bus.subscribe(Box::new(DecisionCapture(decisions.clone())));

        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Denied));
        let context = ToolContext::build(ws3.clone(), authorizer.clone())
            .with_event_bus_opt(Some(std::sync::Arc::new(bus)))
            .finish()
            .unwrap();
        let action = ToolAction::RunCommand {
            command: "secret-cmd".to_owned(),
            workspace: ws3.clone(),
        };
        let _ = context.run_authorized(&action, || Ok::<(), ToolError>(()));

        let rows = decisions.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(
            rows,
            vec![(
                "authorization_decision".to_owned(),
                "denied".to_owned(),
                "application_tier".to_owned()
            )]
        );
        std::fs::remove_dir_all(&ws3).ok();
    }

    /// 凭据拒读补记 denied（secret-path-hygiene）：授权层记 allowed 后，
    /// 凭据拦截以 source=credential_policy 补一条 denied，审计叙事与
    /// 实际结果一致（proposal 验收口径：审计流可见 denied 决策）。
    #[test]
    fn credential_denial_emits_denied_decision_with_policy_source() {
        use crate::events::{EventBus, EventSubscriber, LifecycleEvent};

        struct DecisionCapture(std::sync::Arc<Mutex<Vec<(String, String, String)>>>);
        impl EventSubscriber for DecisionCapture {
            fn on_event(&self, event: &LifecycleEvent) {
                self.0.lock().unwrap_or_else(|p| p.into_inner()).push((
                    event.kind.as_str().to_owned(),
                    event.decision.unwrap_or("").to_owned(),
                    event.decision_source.unwrap_or("").to_owned(),
                ));
            }
        }

        static NEXT_WS4: AtomicU64 = AtomicU64::new(0);
        let ws = std::env::temp_dir().join(format!(
            "dilu-cred-audit-test-{}-{}",
            std::process::id(),
            NEXT_WS4.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&ws).unwrap();

        let mut bus = EventBus::new();
        let decisions = std::sync::Arc::new(Mutex::new(Vec::new()));
        bus.subscribe(Box::new(DecisionCapture(decisions.clone())));

        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Allowed));
        let context = ToolContext::build(ws.clone(), authorizer.clone())
            .with_event_bus_opt(Some(std::sync::Arc::new(bus)))
            .finish()
            .unwrap();

        let action = ToolAction::ReadFile {
            path: ".env".into(),
        };
        context.emit_credential_denial(&action);

        let rows = decisions.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(
            rows,
            vec![(
                "authorization_decision".to_owned(),
                "denied".to_owned(),
                "credential_policy".to_owned()
            )]
        );
        std::fs::remove_dir_all(&ws).ok();
    }

    /// 无总线（默认构造）时发射点零行为：授权照常工作、无 panic。
    #[test]
    fn run_authorized_without_bus_stays_silent() {
        static NEXT_WS2: AtomicU64 = AtomicU64::new(0);
        let ws2 = std::env::temp_dir().join(format!(
            "dilu-audit-test2-{}-{}",
            std::process::id(),
            NEXT_WS2.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&ws2).unwrap();
        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Denied));
        let context = ToolContext::build(ws2.clone(), authorizer.clone())
            .finish()
            .unwrap();
        let action = ToolAction::RunCommand {
            command: "ls".to_owned(),
            workspace: ws2.clone(),
        };
        let result = context.run_authorized(&action, || Ok::<(), ToolError>(()));
        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationDenied,
                ..
            })
        ));
    }

    #[test]
    fn denied_authorization_does_not_run_the_action() {
        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Denied));
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };
        let executed = Cell::new(false);

        let result = with_authorization(authorizer.as_ref(), &action, || {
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
        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Indeterminate));
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };
        let executed = Cell::new(false);

        let result = with_authorization(authorizer.as_ref(), &action, || {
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
        let authorizer = Arc::new(FixedAuthorizer(AuthorizationDecision::Allowed));
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };

        let result = with_authorization(authorizer.as_ref(), &action, || Ok(7));

        assert_eq!(result, Ok(7));
    }
}
