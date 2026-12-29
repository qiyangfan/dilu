mod context;
pub(crate) mod file;
pub(crate) mod path;
mod permissions;
mod process;
pub(crate) mod read_policy;
mod search;
pub mod user_question;
mod web;

use std::cell::RefCell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cap_std::fs::Dir;
use serde_json::Value;

use crate::ToolDefinition;
use crate::approval::{ApprovalGateway, ApprovalInterceptor};
use crate::plugins::NativePlugin;
use crate::syntax::SyntaxValidator;
use crate::user_question::UserQuestionGateway;

use crate::tools::delegate::DelegateTool;

thread_local! {
    static PREAUTHORIZED_ACTIONS: RefCell<Vec<(usize, ToolAction)>> = const { RefCell::new(Vec::new()) };
}

struct PreauthorizedActionScope {
    context_id: usize,
    action: ToolAction,
}

impl PreauthorizedActionScope {
    fn new(context: &ToolContext, action: &ToolAction) -> Self {
        let context_id = context as *const ToolContext as usize;
        PREAUTHORIZED_ACTIONS.with(|actions| {
            actions.borrow_mut().push((context_id, action.clone()));
        });
        Self {
            context_id,
            action: action.clone(),
        }
    }
}

impl Drop for PreauthorizedActionScope {
    fn drop(&mut self) {
        PREAUTHORIZED_ACTIONS.with(|actions| {
            let mut actions = actions.borrow_mut();
            if let Some(index) = actions.iter().rposition(|(context_id, action)| {
                *context_id == self.context_id && action == &self.action
            }) {
                actions.remove(index);
            }
        });
    }
}

fn consume_preauthorized_action(context: &ToolContext, action: &ToolAction) -> bool {
    let context_id = context as *const ToolContext as usize;
    PREAUTHORIZED_ACTIONS.with(|actions| {
        let mut actions = actions.borrow_mut();
        let Some(index) = actions
            .iter()
            .rposition(|(authorized_context, authorized_action)| {
                *authorized_context == context_id && authorized_action == action
            })
        else {
            return false;
        };
        actions.remove(index);
        true
    })
}

pub use crate::compression::{InvertedSearchIndex, SearchIndex};
pub use background::{BackgroundStatusTool, BackgroundTaskTable};
pub use codemode::{CodeModeLimits, CodeModeTool};
pub use context::{
    ContextCompressTool, ContextControl, ContextDecompressTool, ContextSearchTool,
    ContextStatusTool, FoldLedgerEvent, OverlayUpdate,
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
pub use user_question::AskUserQuestionTool;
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
    /// 委托子代理：prompt + 生效档位（父档与请求档取严后的收敛结果，审计
    /// 与同步/后台两路执行同口径；请求档偏差由 clamped 注记落账）+ 是否后台。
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
    /// code_mode 沙箱入口（P2-5）：JS 可批量驱动工具面，入口本身按执行类
    /// 审批+审计；内层逐调用授权保留（各工具内部授权仍是唯一效果判定面）。
    RunCodeMode,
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

/// 沙箱启动错误三分类（收敛K）：跨缝保留 fail-closed 判定所需语义，不再
/// 退化为字符串——Unsupported 应触发平台降级警告，与装配/启动失败分流。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SandboxSpawnError {
    /// 平台/工具不支持（如无 sandbox-exec）。
    Unsupported(String),
    /// 装配失败（namespace / Landlock / 策略装配）：目标未执行。
    Setup(String),
    /// 进程启动失败（exec / 权限）：目标未执行。
    Exec(String),
}

impl fmt::Display for SandboxSpawnError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SandboxSpawnError::Unsupported(why) => {
                write!(formatter, "sandbox unsupported on this platform: {why}")
            }
            SandboxSpawnError::Setup(why) => write!(
                formatter,
                "sandbox setup failed (target not executed): {why}"
            ),
            SandboxSpawnError::Exec(why) => {
                write!(formatter, "sandboxed command failed to start: {why}")
            }
        }
    }
}

impl std::error::Error for SandboxSpawnError {}

/// 沙箱启动缝（ADR-0005 / os-sandbox）：把平台沙箱启动器接进 bash 执行路径。
/// 返回 Ok 表示子进程已经按沙箱策略启动；Err 带三分类原因（fail closed）。
/// args/environment 用 OsString 保真（收敛K），非 UTF-8 不再被上游改写。
pub trait SandboxSpawn: Send + Sync {
    /// 以给定 argv/cwd/环境启动沙箱子进程，返回已 spawn 的子进程。
    fn spawn_sandboxed(
        &self,
        program: &std::path::Path,
        args: &[std::ffi::OsString],
        cwd: &std::path::Path,
        environment: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> Result<std::process::Child, SandboxSpawnError>;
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
    /// 另一个交互（审批或问题）正在等待用户输入。
    InteractionBusy,
    /// 当前会话没有交互回答通道（headless / 子代理 / btw / code mode）。
    InteractiveInputUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolError {
    pub kind: ToolErrorKind,
    /// 可选的补充说明；有值时优先于 kind 默认文本（如委托注记需随错误回传）。
    pub detail: Option<String>,
    /// 仅问题工具使用：保留给模型与门面结果的固定错误码。
    pub code: Option<&'static str>,
}

impl ToolError {
    pub const fn new(kind: ToolErrorKind) -> Self {
        Self {
            kind,
            detail: None,
            code: None,
        }
    }

    pub fn with_message(mut self, detail: String) -> Self {
        self.detail = Some(detail);
        self
    }

    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }

    pub fn code(&self) -> Option<&'static str> {
        self.code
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
            ToolErrorKind::InteractionBusy => {
                "another interaction is already waiting for user input"
            }
            ToolErrorKind::InteractiveInputUnavailable => "interactive user input is unavailable",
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
    /// 结构化用户提问网关；仅交互式根会话注入，子代理/headless 不继承。
    question_gateway: Option<Arc<dyn UserQuestionGateway>>,
    /// 当前工具调用 ID（用于把问题请求与工具结果对应起来）。
    call_id: Option<String>,
    /// 读禁区策略（read-zones）：构造期无条件装载（缺省 = 凭据 ∪ .dilu/**）。
    /// 非 Option：安全默认不依赖接线，任何构造路径行为一致（fail closed）。
    /// 装载时机实测为**每工具调用一次**（AgentLoop.execute_tool 每次重建
    /// ToolContext；read_policy.rs:41 注释口径「每回合」与实现不符——
    /// 安全方向无害，IO 放大记为已知边界，收敛空间见评审 P3-15）。
    read_policy: crate::tools::read_policy::ReadPolicy,
    /// 父任务预算（built-in-subagent-roles 1.4）：子代理从这 fork 子预算。
    /// Option：缝关闭 = 子代理自建受限预算（行为可预期，不依赖接线）。
    task_budget: Option<Arc<crate::agent::TaskBudget>>,
    /// 父项目指令（P2-3）：None = 父未装，子代理不注入。
    project_instructions: Option<String>,
    context_policy: crate::compression::ContextPolicy,
    /// 回退摘要熔断器共享槽（评审 A2）：与 AgentLoop 自动压缩路共用同一
    /// SummaryFallback；None = 工具路首次压缩时自建（行为同前，无共享计数）。
    summary_fallback: Option<Arc<Mutex<Option<crate::compression::SummaryFallback>>>>,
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
            question_gateway: None,
            call_id: None,
            task_budget: None,
            project_instructions: None,
            context_policy: crate::compression::ContextPolicy::default(),
            summary_fallback: None,
            file_touch_capture: false,
        }
    }

    pub fn new(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
    ) -> Result<Self, ToolError> {
        Self::build(workspace_path, authorizer).finish()
    }

    /// 接入后台任务表；未接入时 bash 超时返回类型化错误而非转后台。
    pub fn with_background_tasks(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
        background_tasks: BackgroundTaskTable,
    ) -> Result<Self, ToolError> {
        Self::build(workspace_path, authorizer)
            .with_background_tasks(background_tasks)
            .finish()
    }

    /// 接入上下文控制句柄；未接入时四个 context_* 工具返回类型化错误。
    pub fn with_context_control(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
        context_control: Arc<ContextControl>,
    ) -> Result<Self, ToolError> {
        Self::build(workspace_path, authorizer)
            .with_context_control(context_control)
            .finish()
    }

    /// 接入语法校验器；未接入时写路径工具跳过校验（旧行为）。
    pub fn with_syntax_validator(
        workspace_path: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
        syntax_validator: Arc<SyntaxValidator>,
    ) -> Result<Self, ToolError> {
        Self::build(workspace_path, authorizer)
            .with_syntax_validator(syntax_validator)
            .finish()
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

    pub fn context_policy(&self) -> &crate::compression::ContextPolicy {
        &self.context_policy
    }

    pub fn fold_gate_config(&self) -> &crate::compression::FoldGateConfig {
        self.context_policy.fold_gate_config()
    }

    pub fn guard_tier_config(&self) -> &crate::compression::GuardTierConfig {
        self.context_policy.guard_tier_config()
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
    question_gateway: Option<Arc<dyn UserQuestionGateway>>,
    call_id: Option<String>,
    task_budget: Option<Arc<crate::agent::TaskBudget>>,
    context_policy: crate::compression::ContextPolicy,
    /// 回退摘要熔断器共享槽（评审 A2）。
    summary_fallback: Option<Arc<Mutex<Option<crate::compression::SummaryFallback>>>>,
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
            question_gateway: self.question_gateway,
            call_id: self.call_id,
            task_budget: self.task_budget,
            context_policy: self.context_policy,
            project_instructions: self.project_instructions,
            summary_fallback: self.summary_fallback,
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
        self.context_policy.context_token_limit()
    }

    /// 回退摘要熔断器共享槽（评审 A2）：context_compress 工具路用它与
    /// AgentLoop 自动压缩路共用熔断计数；None = 工具路自建私有熔断器。
    pub fn summary_fallback_slot(
        &self,
    ) -> Option<Arc<Mutex<Option<crate::compression::SummaryFallback>>>> {
        self.summary_fallback.clone()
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
        if consume_preauthorized_action(self, action) {
            return operation();
        }
        self.authorize_action(action)?;
        self.capture_file_touch_prior(action);
        operation()
    }

    /// 外层宿主已授权后调用插件；插件内部对同一动作的授权入口复用此判定。
    pub(crate) fn run_tool_call_authorized<T>(
        &self,
        action: &ToolAction,
        operation: impl FnOnce() -> Result<T, ToolError>,
    ) -> Result<T, ToolError> {
        self.authorize_action(action)?;
        self.capture_file_touch_prior(action);
        let _scope = PreauthorizedActionScope::new(self, action);
        operation()
    }

    fn authorize_action(&self, action: &ToolAction) -> Result<(), ToolError> {
        // 授权单次判定（P2 收敛）：决策同时供审计与闸门，不再三连调用
        // authorizer（隐含「authorize 必须纯函数」的未声明契约随之解除）。
        let decision = self.authorizer.authorize(action);
        self.emit_decision_with(action, decision);
        authorize_decision(decision)?;
        self.enforce_approval(action)?;
        Ok(())
    }

    fn capture_file_touch_prior(&self, action: &ToolAction) {
        if !self.file_touch_capture {
            return;
        }
        let path = match action {
            ToolAction::WriteFile { path } | ToolAction::EditFile { path } => path,
            _ => return,
        };

        let Some((resolved, existed)) = self.resolve_touch_target(path) else {
            return;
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
            let (prior, oversize) = self.read_prior_snapshot(&resolved);
            touch.prior = prior;
            touch.oversize = oversize;
        }
        let mut pending = self
            .file_touch_prior
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *pending = Some(touch);
    }

    /// 把输入路径折算成「工作区内绝对路径 + 是否已存在」：解析规则集中在
    /// tools::path::resolve_touch_target（收敛C 单一入口），方法保留为委托。
    fn resolve_touch_target(&self, path: &Path) -> Option<(PathBuf, bool)> {
        crate::tools::path::resolve_touch_target(&self.workspace, path)
    }

    /// 已存在目标的改动前快照：返回 (快照字节, 是否超限)。只对策略放行的
    /// 常规文件读；超限标记 oversize 不读内容；打开/读取失败静默降级为
    /// 无快照（快照是回滚辅助，不是主链路，不阻塞写入）。
    fn read_prior_snapshot(&self, resolved: &Path) -> (Option<Vec<u8>>, bool) {
        match self.workspace.metadata(resolved) {
            Ok(metadata) if metadata.is_file() => {
                if metadata.len() > crate::tools::file::FILE_TOUCH_SNAPSHOT_LIMIT {
                    return (None, true);
                }
                if let Ok(file) = self.workspace.open(resolved) {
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
                            return (Some(bytes), false);
                        }
                        Ok(_) => return (None, true),
                        Err(_) => {}
                    }
                }
                (None, false)
            }
            _ => (None, false),
        }
    }

    pub(crate) fn take_file_touch_prior(&self) -> Option<crate::tools::file::FileTouchPrior> {
        // 锁中毒透传而非静默丢：静默 None 会让回滚把中间态当新建误删进回收站。
        self.file_touch_prior
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// 只读授权：状态查询类动作走这里（单次判定，同 run_authorized）。
    pub fn read_authorized(&self, action: &ToolAction) -> Result<(), ToolError> {
        if consume_preauthorized_action(self, action) {
            return Ok(());
        }
        self.authorize_action(action)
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
    /// 决策树单源化（B3）：逐分支行为见 approval::enforce_action_approval。
    /// Deny 带理由进错误 detail；Ask 无网关 / 拒绝 / 超时一律拒绝（fail closed）。
    fn enforce_approval(&self, action: &ToolAction) -> Result<(), ToolError> {
        crate::approval::enforce_action_approval(
            self.event_bus.as_deref(),
            self.approval.as_deref(),
            self.approval_gateway.as_deref(),
            action,
            self.authorizer.tier(),
            crate::approval::ApprovalAuditName::FromAction,
            crate::approval::ApprovalSeamPolicy {
                note_approval: true,
                pass_rationale: true,
                prompt_outcome_source: Some("user_prompt"),
                decline_denial_audit: false,
                deny_prefix: None,
            },
        )
    }

    /// 审计决策事件（audit-event-stream）：记决策而非调用——只落动作类型 +
    /// 目标摘要 + 决策 + 来源，不含命令原文与凭据。决策由 run_authorized /
    /// read_authorized 单次判定后传入，不再二次调用 authorizer。
    fn emit_decision_with(&self, action: &ToolAction, decision: AuthorizationDecision) {
        let Some(bus) = self.event_bus.as_ref() else {
            return;
        };
        let decision = match decision {
            AuthorizationDecision::Allowed => "allowed",
            AuthorizationDecision::Denied => "denied",
            AuthorizationDecision::Indeterminate => "indeterminate",
        };
        let (action_name, target_digest) = audit_action_fields(action);
        crate::events::emit_authorization_decision(
            Some(bus),
            action_name,
            target_digest.as_deref(),
            decision,
            "application_tier",
        );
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
        crate::events::emit_authorization_decision(
            Some(bus),
            action_name,
            target_digest.as_deref(),
            "denied",
            source,
        );
    }

    /// 读禁区策略（read-zones）：工具执行点据此拒读/跳过。
    pub(crate) fn read_policy(&self) -> &crate::tools::read_policy::ReadPolicy {
        &self.read_policy
    }

    /// 问题网关读取：仅交互式根会话有值；子代理/headless/btw 返回 None。
    pub fn question_gateway(&self) -> Option<Arc<dyn UserQuestionGateway>> {
        self.question_gateway.clone()
    }

    /// 当前工具调用 ID（问题请求关联用）。
    pub fn call_id(&self) -> Option<&str> {
        self.call_id.as_deref()
    }
}

pub trait Tool: NativePlugin + Send + Sync {
    fn name(&self) -> &'static str;
    fn definition(&self) -> ToolDefinition;

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError>;

    /// 是否需要交互式用户通道：为 true 的工具只在注入对应网关的根交互会话可见，
    /// code mode 等无交互门面必须拒绝。
    fn requires_interaction(&self) -> bool {
        false
    }

    /// 授权动作推导（单一事实源）：工具自己声明本次输入对应的 ToolAction，
    /// code mode 门面等外部预授权方从这里取，不再维护第二份名字→动作映射。
    /// None = 无法从输入构造动作，调用方必须 fail closed 拒绝。
    /// execute 内部仍走 run_authorized（同一引擎），本方法只消除映射漂移。
    fn action(&self, input: &Value, context: &ToolContext) -> Option<ToolAction> {
        let _ = (input, context);
        None
    }

    /// code mode 专用入口。实现需遵守给定截止时间，或把长任务转成有界后台任务。
    /// 未实现的工具沿用普通执行路径，保持所有已注册能力可由门面调用的契约。
    fn execute_for_code_mode(
        &self,
        input: &Value,
        context: &ToolContext,
        deadline: std::time::Instant,
    ) -> Result<Value, ToolError> {
        let _ = deadline;
        self.execute(input, context)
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

/// 决策到结果的唯一映射（P2 单次判定的共用尾部）：Allowed 放行，
/// Denied/Indeterminate 类型化拒绝。
fn authorize_decision(decision: AuthorizationDecision) -> Result<(), ToolError> {
    match decision {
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
        ToolAction::RunCodeMode => ("code_mode", None),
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

    /// 问题网关注入（仅根交互会话）：不调 = 问题工具不可用。
    pub fn with_question_gateway_opt(
        mut self,
        gateway: Option<Arc<dyn UserQuestionGateway>>,
    ) -> Self {
        self.question_gateway = gateway;
        self
    }

    /// 当前工具调用 ID 注入。
    pub fn with_call_id(mut self, call_id: String) -> Self {
        self.call_id = Some(call_id);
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

    pub fn with_context_policy(mut self, policy: crate::compression::ContextPolicy) -> Self {
        self.context_policy = policy;
        self
    }

    /// 上下文压缩阈值注入（1.6）：宿主把继承值传给 delegate，子代理同口径。
    pub fn with_context_token_limit(mut self, limit: Option<u32>) -> Self {
        self.context_policy = self.context_policy.with_context_token_limit(limit);
        self
    }

    /// 经济闸门参数注入（auto-compression-economics D7）。
    pub fn with_fold_gate_config_param(
        mut self,
        config: crate::compression::FoldGateConfig,
    ) -> Self {
        self.context_policy = self.context_policy.with_fold_gate_config(config);
        self
    }

    /// 守护层参数注入（context-guard-tier）。
    pub fn with_guard_tier_config_param(
        mut self,
        config: crate::compression::GuardTierConfig,
    ) -> Self {
        self.context_policy = self.context_policy.with_guard_tier_config(config);
        self
    }

    /// 回退摘要熔断器共享槽注入（评审 A2）：AgentLoop 自动压缩路与工具路
    /// 共用同一 SummaryFallback；不调 = 工具路自建私有熔断器（行为同前）。
    pub fn with_summary_fallback_opt(
        mut self,
        fallback: Option<Arc<Mutex<Option<crate::compression::SummaryFallback>>>>,
    ) -> Self {
        self.summary_fallback = fallback;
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
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;

    use super::{
        AuthorizationDecision, ToolAction, ToolAuthorizer, ToolContext, ToolError, ToolErrorKind,
        authorize_decision,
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

    /// 决策→结果映射（P2 单次判定收敛后 authorize_decision 是唯一尾部）：
    /// Denied/Indeterminate 类型化拒绝，Allowed 放行。
    #[test]
    fn denied_decision_is_typed_rejection() {
        let result = authorize_decision(AuthorizationDecision::Denied);
        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationDenied,
                detail: None,
                code: None,
            })
        ));
    }

    #[test]
    fn indeterminate_decision_is_typed_rejection() {
        let result = authorize_decision(AuthorizationDecision::Indeterminate);
        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationIndeterminate,
                detail: None,
                code: None,
            })
        ));
    }

    #[test]
    fn allowed_decision_is_pass_through() {
        assert_eq!(authorize_decision(AuthorizationDecision::Allowed), Ok(()));
    }

    /// 授权单次判定（P2 收敛回归）：一次 run_authorized 全程只调一次
    /// authorizer——旧实现 emit_decision/闸门/with_authorization 三连调用。
    #[test]
    fn run_authorized_invokes_authorizer_exactly_once() {
        static NEXT_WS: AtomicU64 = AtomicU64::new(0);
        let ws = std::env::temp_dir().join(format!(
            "dilu-single-auth-{}-{}",
            std::process::id(),
            NEXT_WS.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        std::fs::create_dir(&ws).unwrap();

        struct Counting(Arc<AtomicU64>);
        impl ToolAuthorizer for Counting {
            fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
                self.0.fetch_add(1, AtomicOrdering::Relaxed);
                AuthorizationDecision::Allowed
            }
        }
        let calls = Arc::new(AtomicU64::new(0));
        let context = ToolContext::build(ws.clone(), Arc::new(Counting(calls.clone())))
            .finish()
            .unwrap();
        let action = ToolAction::SearchFiles {
            query: "needle".to_owned(),
        };
        let result = context.run_authorized(&action, || Ok::<u8, ToolError>(7));
        assert_eq!(result, Ok(7));
        assert_eq!(calls.load(AtomicOrdering::Relaxed), 1, "exactly once");
        std::fs::remove_dir_all(&ws).ok();
    }
}
