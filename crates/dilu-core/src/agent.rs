use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::compression::{
    ContextRestoration, ContextSnapshot, FoldDecision, OverlayViewProjection, SummaryFallback,
    SummaryInput, SummaryOverlay, ToolResultOffloader, apply_summary_overlays_with_projection,
};
use crate::plugins::PluginRegistry;
use crate::tools::file::FileTouchPrior;
use crate::tools::{
    BackgroundTaskTable, ContextControl, OverlayUpdate, ToolAuthorizer, ToolContext,
};
use crate::{ImageAttachment, Message, ModelRequest, ProviderError, Role, ToolCall, UserInput};

const SYSTEM_PROMPT: &str = "You are a coding agent working in the selected workspace. Use the available tools to inspect and change files. Follow tool permissions. Do not claim an action succeeded unless its tool result confirms it.";
const BUDGET_EXHAUSTED_MESSAGE: &str =
    "The task budget is exhausted. Stop here and report the completed work.";

pub use crate::task_budget::TaskBudget;

/// respond 主循环单轮的终止性结论：哪个熔断收尾要执行、哪些调用因它被跳过。
struct TurnStop {
    /// Some = 打断收尾（finish_interrupted），携带被跳过调用的 id。
    interrupt: Option<Vec<String>>,
    /// true = 本轮曾因预算耗尽跳过调用。粘住不放：预算耗尽是回合内单调事实，
    /// 即使工具执行间隙后台结算把额度填回来，已记过「预算耗尽未执行」错误的
    /// 回合也必须以预算答案收尾，不能带着这些错误再发起新模型请求。
    budget_exhausted: bool,
}

impl TurnStop {
    fn none() -> Self {
        Self {
            interrupt: None,
            budget_exhausted: false,
        }
    }
}

/// 运行中注入元素（收敛J）：seq 供 UI 镜像与注入队列按序号对账（消除
/// 重复内容的镜像歧义），prompt 是投递原文；drain 组装只用 prompt。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueuedInjection {
    pub seq: u64,
    pub prompt: String,
    pub attachments: Vec<ImageAttachment>,
}

/// 硬打断标志：TUI/后端持有句柄触发，agent 循环在自然边界轮询。
/// 用户主权，内核保证不被拦截；工具/模型请求内部不可中断，秒级延迟可接受。
#[derive(Clone, Default)]
pub struct InterruptFlag(Arc<AtomicBool>);

impl InterruptFlag {
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn trigger(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_triggered(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl fmt::Debug for InterruptFlag {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InterruptFlag")
            .field("triggered", &self.is_triggered())
            .finish()
    }
}

const INTERRUPTED_TOOL_ERROR: &str = "Interrupted by user; this call was not run.";
const BUDGET_EXHAUSTED_TOOL_ERROR: &str = "Task budget exhausted; this call was not run.";
const INTERRUPTED_NOTICE: &str =
    "The turn was interrupted by the user. Pending tool calls were not run.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentError {
    Provider,
    Session,
    /// 守护层移出耗尽仍超线（context-guard-tier D4）：不发注定被拒收的
    /// 请求，本轮显式终止；携带估算占用与触发线供用户自行减负。
    ContextOverflow {
        estimated_tokens: u32,
        guard_trigger_limit: u32,
    },
}

impl fmt::Display for AgentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider => formatter.write_str("provider request failed"),
            Self::Session => formatter.write_str("session could not be read or written"),
            Self::ContextOverflow {
                estimated_tokens,
                guard_trigger_limit,
            } => write!(
                formatter,
                "context exceeds the hard window limit even after guard eviction \
                 (estimated {estimated_tokens} tokens, trigger line {guard_trigger_limit}); \
                 start a new session or shorten the input"
            ),
        }
    }
}

impl Error for AgentError {}

pub trait AgentJournal {
    fn load_messages(&self) -> Result<Vec<Message>, AgentError>;
    fn append_message(&mut self, message: &Message) -> Result<(), AgentError>;

    fn remove_summary_overlay(&mut self, index: usize) -> Result<(), AgentError> {
        let _ = index;
        Err(AgentError::Session)
    }

    fn load_context(&self) -> Result<ContextSnapshot, AgentError> {
        let messages = self.load_messages()?;
        let message_ids = (0..messages.len())
            .map(|index| format!("message-{index}"))
            .collect();
        Ok(ContextSnapshot {
            message_ids,
            messages,
            overlays: Vec::new(),
        })
    }

    fn append_summary_overlay(&mut self, _: &SummaryOverlay) -> Result<(), AgentError> {
        Err(AgentError::Session)
    }
}

/// 工具目录阈值：注册工具达到该数即收窄 provider 可见面（code-mode D5）。
pub const TOOL_CATALOG_THRESHOLD: usize = 12;

/// Provider 可见工具面（code-mode design D5）：遮蔽而非删，注册表与授权不变。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibleTools {
    /// 全量直出：所有注册工具完整定义。
    All,
    /// 目录模式：tool_catalog + tool_search + code_mode 三个完整定义；
    /// 注册工具数低于 `TOOL_CATALOG_THRESHOLD` 时行为与 All 相同。
    CatalogWithSearch,
}

pub struct AgentLoop {
    provider_id: String,
    model: String,
    registry: Arc<PluginRegistry>,
    workspace: PathBuf,
    authorizer: Arc<dyn ToolAuthorizer>,
    /// 工具白名单（built-in-subagent-roles 1.3）：Some 时 provider 可见面与
    /// 实际执行都只允许名单内工具；None = 不限（父会话默认）。只能收紧。
    tool_allowlist: Option<Vec<String>>,
    unpersisted_response: Mutex<Option<String>>,
    context_policy: crate::compression::ContextPolicy,
    background_tasks: Option<BackgroundTaskTable>,
    interrupt_flag: Option<InterruptFlag>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<crate::syntax::SyntaxValidator>>,
    symbol_enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    sandbox: Option<Arc<dyn crate::tools::SandboxSpawn>>,
    project_instructions: Option<String>,
    skill_index: Option<String>,
    /// 单次调用的技能正文；只插入 provider 请求视图，不写入 journal。
    ephemeral_system_instruction: Option<String>,
    memory_index: Option<String>,
    /// 工具次数上限（观测用；不再作为独立硬停止条件，1.4 起按任务预算熔断）。
    /// None 用默认。保留字段只为统计与旧测试兼容。
    tool_call_limit: Option<usize>,
    /// 任务预算（built-in-subagent-roles 1.4）：Some 时按 token/轮次熔断；
    /// None = 无预算（交互主会话默认，行为同旧的无预算路径）。
    task_budget: Option<Arc<TaskBudget>>,
    /// 委托深度：本会话作为潜在父会话的深度（父 0 → 子代理会话 1）。
    delegation_depth: usize,
    /// 生命周期事件总线（hooks 等订阅者挂在上面；空总线发射成本趋零）。
    event_bus: Arc<crate::events::EventBus>,
    /// 运行中注入队列：TUI/后端 push，respond 在工具边界 drain（ADR-0017 时机插入）。
    pending_injections: Option<Arc<Mutex<std::collections::VecDeque<QueuedInjection>>>>,
    /// 配置层对当前模型的元数据覆盖（None = 只用 provider 目录）。
    model_metadata_override: Option<crate::ModelMetadataOverride>,
    /// Provider 可见工具面（code-mode 渐进披露；默认全量）。
    visible_tools: VisibleTools,
    /// 审批拦截器（approval-engine）：Some 时执行类动作经其收紧；None = 缝关闭。
    /// Arc 而非 &dyn：后台委托线程要 clone 缝进子代理（built-in-subagent-roles P0-1）。
    approval_interceptor: Option<Arc<dyn crate::approval::ApprovalInterceptor>>,
    /// 回退摘要熔断器共享槽（评审 A2）：自动压缩路与 context_compress
    /// 工具路共用同一 SummaryFallback（跨轮失败计数 + 熔断）。OnceLock 惰性创建。
    summary_fallback: Arc<std::sync::OnceLock<Arc<Mutex<Option<SummaryFallback>>>>>,
    /// Ask 升级的用户询问网关；None = Ask 直接拒绝（fail closed）。
    approval_gateway: Option<Arc<dyn crate::approval::ApprovalGateway>>,
    /// 结构化用户提问网关；仅交互式根会话注入，子代理/headless 不继承。
    question_gateway: Option<Arc<dyn crate::user_question::UserQuestionGateway>>,
    /// 共享授权缓存代（approval-cache 场景 3）：plugin_manager 停用/启用插件时
    /// 调 invalidate_all，让已批准动作立即重新询问；None = 缓存不接进程内失效。
    approval_cache: Option<Arc<crate::approval::ApprovalCacheState>>,
    /// 文件触达缝（file-pair-rollback D1）：Some 时 write/edit/delete/restore
    /// 成功后向其中追加 FileTouch；None = 缝关闭，成功路径零额外开销。
    file_touches: Option<Arc<Mutex<Vec<crate::tools::FileTouch>>>>,
}

impl AgentLoop {
    pub fn new(
        provider_id: impl Into<String>,
        model: impl Into<String>,
        registry: Arc<PluginRegistry>,
        workspace: impl AsRef<Path>,
        authorizer: Arc<dyn ToolAuthorizer>,
    ) -> Self {
        Self {
            provider_id: provider_id.into(),
            model: model.into(),
            registry,
            workspace: workspace.as_ref().to_path_buf(),
            authorizer,
            unpersisted_response: Mutex::new(None),
            context_policy: crate::compression::ContextPolicy::default(),
            background_tasks: None,
            interrupt_flag: None,
            context_control: None,
            syntax_validator: None,
            symbol_enhancer: None,
            sandbox: None,
            project_instructions: None,
            skill_index: None,
            ephemeral_system_instruction: None,
            memory_index: None,
            tool_call_limit: None,
            task_budget: None,
            delegation_depth: 0,
            event_bus: Arc::new(crate::events::EventBus::new()),
            pending_injections: None,
            model_metadata_override: None,
            visible_tools: VisibleTools::All,
            tool_allowlist: None,
            approval_interceptor: None,
            approval_gateway: None,
            question_gateway: None,
            approval_cache: None,
            file_touches: None,
            summary_fallback: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// 文件触达缝（file-pair-rollback D1）：None = 缝关闭（默认，零开销）。
    pub fn with_file_touches(
        mut self,
        touches: Option<Arc<Mutex<Vec<crate::tools::FileTouch>>>>,
    ) -> Self {
        self.file_touches = touches;
        self
    }

    /// 审批拦截器与询问网关（approval-engine）：None = 缝关闭（off 模式）。
    /// Arc 入参：缝要被后台委托线程跨线程共享（built-in-subagent-roles P0-1）。
    pub fn with_approval_opt(
        mut self,
        interceptor: Option<Arc<dyn crate::approval::ApprovalInterceptor>>,
        gateway: Option<Arc<dyn crate::approval::ApprovalGateway>>,
    ) -> Self {
        self.approval_interceptor = interceptor;
        self.approval_gateway = gateway;
        self
    }

    /// 结构化用户提问网关：仅交互式根会话注入；None 时 ask_user_question 不可见/不可调用。
    pub fn with_question_gateway_opt(
        mut self,
        gateway: Option<Arc<dyn crate::user_question::UserQuestionGateway>>,
    ) -> Self {
        self.question_gateway = gateway;
        self
    }

    /// 接共享授权缓存代：plugin_manager 停用插件时据此失效进程内批准。
    pub fn with_approval_cache(mut self, cache: Arc<crate::approval::ApprovalCacheState>) -> Self {
        self.approval_cache = Some(cache);
        self
    }

    /// 挂运行中注入队列（时机插入；None = 不支持，行为与无句柄一致）。
    pub fn with_pending_injection(
        mut self,
        queue: Arc<Mutex<std::collections::VecDeque<QueuedInjection>>>,
    ) -> Self {
        self.pending_injections = Some(queue);
        self
    }

    /// 设定 provider 可见工具面（code-mode D6：code mode on 时目录模式）。
    pub fn with_visible_tools(mut self, mode: VisibleTools) -> Self {
        self.visible_tools = mode;
        self
    }

    /// 工具白名单（built-in-subagent-roles 1.3）：子代理按 profile 交集收紧。
    /// 只影响模型可见面与注册工具执行；tool_catalog/tool_search 纯只读目录查询
    /// 不受名单限制；plugin_manager 受限（名单不含即拒，见 execute_plugin_manager_tool）。
    pub fn with_tool_allowlist(mut self, allowlist: Option<Vec<String>>) -> Self {
        self.tool_allowlist = allowlist;
        self
    }

    /// 按可见面组装发给 provider 的工具定义；目录模式且达阈值时收窄为
    /// tool_catalog / tool_search / code_mode / plugin_manager 四个完整定义（遮蔽而非删）。
    /// 工具白名单（built-in-subagent-roles 1.3）先于目录收窄：名单外注册工具不进面。
    fn visible_tool_definitions(&self) -> Vec<crate::ToolDefinition> {
        let mut all = self.registry.tool_definitions();
        if let Some(allowlist) = self.tool_allowlist.as_ref() {
            all.retain(|definition| allowlist.iter().any(|name| name == &definition.name));
        }
        if self.question_gateway.is_none() {
            all.retain(|definition| {
                self.registry
                    .tool(&definition.name)
                    .is_none_or(|tool| !tool.requires_interaction())
            });
        }
        // plugin_manager 不进注册表；仍按 allowlist 控制可见面与执行面一致。
        if self
            .tool_allowlist
            .as_ref()
            .is_none_or(|allowlist| allowlist.iter().any(|name| name == "plugin_manager"))
        {
            all.push(crate::ToolDefinition {
                name: "plugin_manager".to_owned(),
                description: "Manage locally registered plugins: list (kind and enabled state), enable or disable one by id. Disabling shadows a plugin's tools from the model-visible tool set without deleting its registration.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": {"type": "string", "enum": ["list", "enable", "disable"]},
                        "plugin": {"type": "string", "description": "Plugin id; required for enable and disable."}
                    }
                }),
            });
        }
        let catalog_mode = self.visible_tools == VisibleTools::CatalogWithSearch
            && all.len() >= TOOL_CATALOG_THRESHOLD;
        if !catalog_mode {
            return all;
        }
        let catalog_text = tool_catalog_text(&all);
        // plugin_manager 是管理面工具，目录收窄时必须保留（否则模型失去启停插件的入口）。
        let plugin_manager_definition = all
            .iter()
            .find(|definition| definition.name == "plugin_manager")
            .cloned();
        let code_mode_definition = all
            .iter()
            .find(|definition| definition.name == "code_mode")
            .cloned();
        let mut visible = Vec::with_capacity(4);
        visible.push(crate::ToolDefinition {
            name: "tool_catalog".to_owned(),
            description: catalog_text,
            input_schema: json!({"type": "object", "properties": {}}),
        });
        visible.push(crate::ToolDefinition {
            name: "tool_search".to_owned(),
            description: "Search the full tool catalog by substring; returns complete definitions (name, description, input_schema) of matching tools. Use before calling any tool that is not in the catalog text.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["query"],
                "properties": {
                    "query": {"type": "string", "description": "Substring to match against tool names and descriptions."}
                }
            }),
        });
        if let Some(definition) = plugin_manager_definition {
            visible.push(definition);
        }
        if let Some(definition) = code_mode_definition {
            visible.push(definition);
        }
        visible
    }

    /// 挂生命周期事件总线（hooks 装配入口；默认空总线）。
    pub fn with_event_bus(mut self, bus: Arc<crate::events::EventBus>) -> Self {
        self.event_bus = bus;
        self
    }

    /// 显式注入项目指令文本（仓库逐目录 AGENTS.md 等，见 instructions 模块）。
    /// 传 `None`（默认）保持纯内置提示；文本随首个 system 消息永久入库。
    pub fn with_project_instructions(mut self, instructions: String) -> Self {
        self.project_instructions = Some(instructions);
        self
    }

    /// 显式注入技能索引文本（`.agents/skills` 扫描结果，见 skills 模块）。
    /// 传 `None`（默认）不产生技能段；文本随首个 system 消息永久入库。
    pub fn with_skill_index(mut self, index: String) -> Self {
        self.skill_index = Some(index);
        self
    }

    /// 为当前 AgentLoop 的每次模型请求附加临时 system 指令，不写入会话记录。
    pub fn with_ephemeral_system_instruction(mut self, instruction: String) -> Self {
        self.ephemeral_system_instruction = Some(instruction);
        self
    }

    /// 通过 plugin_manager 共用的 ManagePlugins 审批缝授权 TUI 管理动作。
    /// target 只以摘要进入审批缓存和审计记录。
    pub fn authorize_plugin_management(&self, target: &str) -> Result<(), String> {
        crate::virtual_tools::authorize_plugin_management(self.virtual_deps(), target)
    }

    /// 显式注入记忆索引文本（`.dilu/memory/MEMORY.md`，见 memory 模块）。
    /// 传 `None`（默认）不产生记忆段；文本随首个 system 消息永久入库，
    /// 会话中写记忆不回灌（memory-files D3）。
    pub fn with_memory_index(mut self, index: String) -> Self {
        self.memory_index = Some(index);
        self
    }

    /// 子代理专用：观测用工具次数统计上限（不再独立硬停止；1.4 起按任务预算熔断）。
    pub fn with_tool_call_limit(mut self, limit: usize) -> Self {
        self.tool_call_limit = Some(limit);
        self
    }

    /// 挂任务预算（built-in-subagent-roles 1.4）：Some 时按 token/轮次熔断。
    pub fn with_task_budget(mut self, budget: Arc<TaskBudget>) -> Self {
        self.task_budget = Some(budget);
        self
    }

    /// 子代理会话的委托深度（比父会话深一层）；影响其后续委托判定。
    pub fn with_delegation_depth(mut self, depth: usize) -> Self {
        self.delegation_depth = depth;
        self
    }

    pub fn with_context_policy(mut self, policy: crate::compression::ContextPolicy) -> Self {
        self.context_policy = policy;
        self
    }

    /// 显式设定上下文 token 上限；超过即触发回退摘要（None 表示不启用）。
    /// 厂商 context_window 元数据目前全是默认值，不可靠，因此只在调用方
    /// 显式给出阈值时才压缩。
    pub fn with_context_token_limit(mut self, limit: u32) -> Self {
        self.context_policy = self.context_policy.with_context_token_limit(Some(limit));
        self
    }

    /// 经济闸门参数（auto-compression-economics D7）；缺省即 spec 缺省
    /// （0.6/50000/2），调用方可经 RuntimeConfig 覆盖。
    pub fn with_fold_gate_config(mut self, config: crate::compression::FoldGateConfig) -> Self {
        self.context_policy = self.context_policy.with_fold_gate_config(config);
        self
    }

    /// 守护层参数（context-guard-tier）；缺省即 spec 缺省（0.9/0.8），
    /// 调用方可经 RuntimeConfig 覆盖。
    pub fn with_guard_tier_config(mut self, config: crate::compression::GuardTierConfig) -> Self {
        self.context_policy = self.context_policy.with_guard_tier_config(config);
        self
    }

    /// 接入后台任务表；接入后 bash 超时不再杀进程而是转后台。
    /// 表可跨多次 respond 复用（Arc 共享），任务在会话周期内可查。
    pub fn with_background_tasks(mut self, tasks: BackgroundTaskTable) -> Self {
        self.background_tasks = Some(tasks);
        self
    }

    /// 接入硬打断标志；respond 在模型请求前与每工具执行前检查，触发即收尾。
    pub fn with_interrupt_flag(mut self, flag: InterruptFlag) -> Self {
        self.interrupt_flag = Some(flag);
        self
    }

    /// 接入上下文控制句柄（compress/decompress/search/status 四工具的共享状态）。
    /// overlay 差量在每轮 respond 结束后对账写回 journal。
    pub fn with_context_control(mut self, control: Arc<ContextControl>) -> Self {
        self.context_control = Some(control);
        self
    }

    /// 回退摘要熔断器共享槽只读访问（评审 A2）：execute_tool 装配 ToolContext
    /// 时穿线给 context_compress 工具路，两路共用同一熔断计数。
    pub(crate) fn summary_fallback_slot(&self) -> Arc<Mutex<Option<SummaryFallback>>> {
        Arc::clone(
            self.summary_fallback
                .get_or_init(|| Arc::new(Mutex::new(None))),
        )
    }

    /// 接入写路径语法校验器；未接入时写工具跳过校验（ADR-0014 第二层）。
    pub fn with_syntax_validator(mut self, validator: Arc<crate::syntax::SyntaxValidator>) -> Self {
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

    /// 沙箱启动器注入（opt-in，os-sandbox）：不调 = 直连执行（旧行为）。
    pub fn with_sandbox_opt(mut self, spawn: Option<Arc<dyn crate::tools::SandboxSpawn>>) -> Self {
        self.sandbox = spawn;
        self
    }

    /// 配置层模型元数据覆盖（模型能力只由模型元数据决定，配置是唯一覆盖来源）。
    pub fn with_model_metadata_override(
        mut self,
        metadata_override: Option<crate::ModelMetadataOverride>,
    ) -> Self {
        self.model_metadata_override = metadata_override;
        self
    }

    fn effective_model_metadata(&self, provider: &dyn crate::Provider) -> crate::ModelMetadata {
        let mut metadata = provider.metadata(&self.model);
        if let Some(metadata_override) = &self.model_metadata_override {
            metadata_override.apply_to(&mut metadata);
        }
        metadata
    }

    pub fn respond(
        &self,
        prompt: String,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
        self.respond_with_input(UserInput::text(prompt), journal)
    }

    pub fn respond_with_input(
        &self,
        input: UserInput,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
        let UserInput {
            text: prompt,
            attachments,
        } = input;
        if prompt.trim().is_empty() && attachments.is_empty() {
            return Err(AgentError::Provider);
        }
        if !attachments.is_empty() {
            crate::validate_image_attachments(&attachments).map_err(|_| AgentError::Provider)?;
            let provider = self
                .registry
                .provider(&self.provider_id)
                .ok_or(AgentError::Provider)?;
            let supported = self
                .effective_model_metadata(provider)
                .capabilities
                .as_ref()
                .is_some_and(|capabilities| {
                    capabilities.contains(&crate::ModelCapability::ImageInput)
                });
            if !supported {
                return Err(AgentError::Provider);
            }
        }
        if let Ok(mut response) = self.unpersisted_response.lock() {
            *response = None;
        }
        let mut session_started = false;
        if journal.load_messages()?.is_empty() {
            session_started = true;
            let mut content = String::from(SYSTEM_PROMPT);
            if let Some(instructions) = self
                .project_instructions
                .as_ref()
                .filter(|text| !text.is_empty())
            {
                content.push_str("\n\n");
                content.push_str(instructions);
            }
            if let Some(index) = self.skill_index.as_ref().filter(|text| !text.is_empty()) {
                content.push_str("\n\n");
                content.push_str(index);
            }
            if let Some(index) = self.memory_index.as_ref().filter(|text| !text.is_empty()) {
                content.push_str("\n\n");
                content.push_str(index);
            }
            let system = Message {
                role: Role::System,
                content,
                attachments: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            };
            journal.append_message(&system)?;
        }

        let user = Message {
            role: Role::User,
            content: prompt,
            attachments,
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        journal.append_message(&user)?;

        // SessionStart 生命周期点：会话首回合（journal 此前为空）开始时发射一次。
        // 发射在 system/user 已入库之后，hook 失败不阻断会话（deny 语义只在 PreToolUse）。
        if session_started {
            self.event_bus
                .emit(&crate::events::LifecycleEvent::session_start());
        }

        // 回合开始前已触发打断：直接收尾，不发起模型请求。
        if self.interrupted() {
            return self.finish_interrupted(journal);
        }

        loop {
            // 模型请求前的自然边界：打断即收尾，不再发请求。
            if self.interrupted() {
                return self.finish_interrupted(journal);
            }
            // 任务预算熔断（1.4）：token/轮次耗尽即停，不再发起模型请求；
            // 工具次数只统计，不构成独立停止条件（design D6）。
            if self.budget_exhausted() {
                return self.finish_budget_exhausted(journal);
            }
            // 自然边界注入（ADR-0017）：上一轮工具消息已落盘、下一轮请求未发起。
            // 打断优先于注入：打断触发已在循环顶收尾，到不了这里；首轮请求前
            // 不注入（那时注入与普通投递无异，属 TUI 排队面职责）。drain-all
            // 合并为一条 user 记录（缓存作废面最小）。
            if let Some(queue) = self.pending_injections.as_ref()
                && journal
                    .load_messages()?
                    .last()
                    .is_some_and(|message| message.role == Role::Tool)
                && let Ok(mut pending) = queue.lock()
                && !pending.is_empty()
            {
                // drain 组装只用 prompt；seq 是 UI 对账标识，不进 journal。
                let mut joined = String::new();
                let mut attachments = Vec::new();
                for injection in pending.drain(..) {
                    if !joined.is_empty() {
                        joined.push('\n');
                    }
                    joined.push_str(&format!("[queued] {}", injection.prompt));
                    attachments.extend(injection.attachments);
                }
                journal.append_message(&Message {
                    role: Role::User,
                    content: joined,
                    attachments,
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                })?;
            }
            // 每轮把 journal 最新快照灌回控制句柄，工具看到的消息 ID 才与真实记录对齐。
            if let Some(control) = self.context_control.as_ref() {
                let snapshot = journal.load_context()?;
                control.reload(snapshot.message_ids, snapshot.messages, snapshot.overlays);
            }
            // 模型请求吃覆盖层映射后的视图；原始消息只进 journal，不直接发模型。
            let snapshot = journal.load_context()?;
            let projection = apply_summary_overlays_with_projection(
                &snapshot.message_ids,
                &snapshot.messages,
                &snapshot.overlays,
            )
            .map_err(|_| AgentError::Session)?;
            let source_messages = snapshot.messages;
            let snapshot_overlays = snapshot.overlays.clone();
            let mut view = self.compress_view_if_over_limit(
                projection,
                &snapshot.message_ids,
                &source_messages,
                &snapshot_overlays,
                journal,
            )?;
            if let Some(instruction) = self.ephemeral_system_instruction.as_ref() {
                let position = usize::from(
                    view.first()
                        .is_some_and(|message| message.role == Role::System),
                );
                view.insert(
                    position,
                    Message {
                        role: Role::System,
                        content: instruction.clone(),
                        attachments: Vec::new(),
                        tool_calls: Vec::new(),
                        tool_call_id: None,
                    },
                );
            }
            let provider = self
                .registry
                .provider(&self.provider_id)
                .ok_or(AgentError::Provider)?;
            let request_start_unix = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_secs());
            let has_images = view.iter().any(|message| !message.attachments.is_empty());
            if has_images {
                for message in &view {
                    crate::validate_image_attachments(&message.attachments)
                        .map_err(|_| AgentError::Provider)?;
                }
                let metadata = self.effective_model_metadata(provider);
                let supported = metadata.capabilities.as_ref().is_some_and(|capabilities| {
                    capabilities.contains(&crate::ModelCapability::ImageInput)
                });
                if !supported {
                    return Err(AgentError::Provider);
                }
            }
            let started = std::time::Instant::now();
            let response = provider
                .complete(&ModelRequest {
                    model: self.model.clone(),
                    messages: view,
                    tools: self.visible_tool_definitions(),
                    max_output_tokens: None,
                    temperature: None,
                })
                .map_err(|_: ProviderError| AgentError::Provider)?;
            // provider 完成点（audit-event-stream）：回合级观测，失败不计（ProviderError
            // 直接转 AgentError::Provider，此处只观测成功返回的回合）。
            let duration_ms = started.elapsed().as_millis() as u64;
            let usage_summary = response.usage.as_ref().and_then(|usage| {
                let metadata = self.effective_model_metadata(provider);
                let evaluation_unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|duration| duration.as_secs());
                let conditions = crate::usage::BillingConditions {
                    service_tier: Some(crate::usage::ServiceTier::Standard),
                    cache_mode: Some(crate::usage::CacheMode::Implicit),
                    request_start_unix_seconds: request_start_unix,
                    evaluation_unix_seconds: evaluation_unix,
                    ..crate::usage::BillingConditions::default()
                };
                let record = crate::usage::UsageRecord::from_token_usage(usage);
                let cost = provider.cost_summary(&self.model, Some(&record), &conditions);
                crate::usage::UsageSummary::from_token_usage(usage, &metadata, duration_ms)
                    .map(|summary| summary.with_cost(cost))
            });
            self.event_bus.emit(
                &crate::events::LifecycleEvent::provider_completed_with_protocol(
                    provider.vendor().as_str(),
                    Some(provider.protocol().as_str()),
                    &self.model,
                    duration_ms,
                    usage_summary,
                ),
            );
            // 任务预算记账（1.4）：每个模型回合的 token 与轮次都计入同一预算。
            if let Some(budget) = self.task_budget.as_ref() {
                budget.record_round(response.usage);
            }
            let assistant = Message {
                role: Role::Assistant,
                content: response.text,
                tool_calls: response.tool_calls,
                tool_call_id: None,
                attachments: Vec::new(),
            };
            if let Err(error) = journal.append_message(&assistant) {
                if assistant.tool_calls.is_empty() {
                    self.preserve_unpersisted_response(&assistant.content);
                }
                return Err(error);
            }
            if assistant.tool_calls.is_empty() {
                return Ok(assistant.content);
            }

            let stop = self.execute_tool_turn(&assistant.tool_calls, journal)?;
            if stop.interrupt.is_some() {
                return self.finish_interrupted(journal);
            }
            // 预算在回合内耗尽（含最后一个工具执行后）：不再回到循环顶发起新
            // 模型请求，直接记录预算答案收尾（spec 场景：停止后续模型与工具执行）。
            // 粘性标记 OR 实时判定：实时判定覆盖「本轮没有调用被跳过但回合结束后
            // 预算已尽」；粘性标记覆盖「执行间隙后台结算回填了额度」的竞态。
            if stop.budget_exhausted || self.budget_exhausted() {
                return self.finish_budget_exhausted(journal);
            }
        }
    }

    /// respond 主循环的单轮工具段：逐个执行 assistant 携带的工具调用并落账。
    /// 返回回合终止性结论——打断（记录被跳过的调用 id）或预算耗尽只改变收尾
    /// 路径，调用结果的落账在两种情况下都已完成后才返回。
    fn execute_tool_turn(
        &self,
        calls: &[ToolCall],
        journal: &mut dyn AgentJournal,
    ) -> Result<TurnStop, AgentError> {
        let mut stop = TurnStop::none();
        for call in calls {
            let tool_message = if self.interrupted() {
                stop.interrupt
                    .get_or_insert_with(Vec::new)
                    .push(call.id.clone());
                Message {
                    role: Role::Tool,
                    content: json!({"error": INTERRUPTED_TOOL_ERROR}).to_string(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some(call.id.clone()),
                    attachments: Vec::new(),
                }
            } else if self.budget_exhausted() {
                // 任务预算在回合中途耗尽：跳过剩余工具调用（不执行），
                // 循环顶的下一次模型请求也会被同一判定拦住。
                stop.budget_exhausted = true;
                Message {
                    role: Role::Tool,
                    content: json!({"error": BUDGET_EXHAUSTED_TOOL_ERROR}).to_string(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some(call.id.clone()),
                    attachments: Vec::new(),
                }
            } else {
                // PreToolUse 生命周期点：hook deny 即拦截（扩展只收紧的唯一通道）。
                let pre_event = crate::events::LifecycleEvent::pre_tool_use(
                    &call.name,
                    Some(crate::events::digest_prefix(&call.arguments.to_string())),
                );
                // 先发射再判定：被 deny 的调用也留 pre span（无 post 行即可诊断）；
                // HookSubscriber 观测通道对 PreToolUse 早返回，不会重复执行 hook。
                self.event_bus.emit(&pre_event);
                if let Some(reason) = self.event_bus.pre_tool_use_veto(&pre_event) {
                    // 审计决策事件（audit-event-stream）：hook 否决单独落账，
                    // 与应用层决策（application_tier）区分来源。
                    let digest = crate::events::digest_prefix(&call.arguments.to_string());
                    crate::events::emit_authorization_decision(
                        Some(&self.event_bus),
                        &call.name,
                        Some(&digest),
                        "denied",
                        "hook_veto",
                    );
                    Message {
                        role: Role::Tool,
                        content: json!({
                            "error": format!("Blocked by pre_tool_use hook: {reason}")
                        })
                        .to_string(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(call.id.clone()),
                        attachments: Vec::new(),
                    }
                } else {
                    let started = std::time::Instant::now();
                    let message = self.execute_tool(&call.id, &call.name, &call.arguments);
                    self.event_bus
                        .emit(&crate::events::LifecycleEvent::post_tool_use(
                            &call.name,
                            started.elapsed().as_millis() as u64,
                        ));
                    // overlay 差量即时对账：工具返回后就写回 journal，崩溃最多丢本轮增量。
                    if let Some(control) = self.context_control.as_ref() {
                        self.reconcile_overlays(control, journal)?;
                    }
                    message
                }
            };
            journal.append_message(&tool_message)?;
        }
        Ok(stop)
    }

    pub fn take_unpersisted_response(&self) -> Option<String> {
        self.unpersisted_response.lock().ok()?.take()
    }

    fn interrupted(&self) -> bool {
        self.interrupt_flag
            .as_ref()
            .is_some_and(|flag| flag.is_triggered())
    }

    /// 任务预算熔断判定（1.4）：None = 无预算（交互主会话），永不算耗尽。
    /// respond 里三处同句谓词与 finish 判定共用这一个读法。
    fn budget_exhausted(&self) -> bool {
        self.task_budget
            .as_ref()
            .is_some_and(|budget| budget.exhausted())
    }

    /// 打断收尾：补齐的待处理调用错误结果已入 journal，再追加打断通知
    /// assistant 消息并以 Ok 结束（打断是正常收尾，不是错误）。被跳过调用
    /// id 已随 INTERRUPTED_TOOL_ERROR 消息落账，无需再传。
    fn finish_interrupted(&self, journal: &mut dyn AgentJournal) -> Result<String, AgentError> {
        self.finish_with_notice(INTERRUPTED_NOTICE, journal)
    }

    /// 预算熔断收尾（1.4）：追加预算耗尽通知并以 Ok 结束。两处熔断点
    /// （循环顶 / 工具执行后）共用同一组装，落账失败保护未持久化响应。
    fn finish_budget_exhausted(
        &self,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
        self.finish_with_notice(BUDGET_EXHAUSTED_MESSAGE, journal)
    }

    /// 终止性通知的统一收尾：组装 assistant 消息 → 落账 → 失败时保护未
    /// 持久化响应。打断与预算两条路径仅文案不同。
    fn finish_with_notice(
        &self,
        content: &str,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
        let notice = Message {
            role: Role::Assistant,
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        };
        if let Err(error) = journal.append_message(&notice) {
            self.preserve_unpersisted_response(&notice.content);
            return Err(error);
        }
        Ok(notice.content)
    }

    /// 视图 token 超过显式阈值时，把「系统提示之后、最新一条之前」的历史交给
    /// 回退摘要；覆盖层追加落盘后重读视图。摘要失败或无摘要插件时原样返回，
    /// 不阻塞对话。
    fn compress_view_if_over_limit(
        &self,
        projection: OverlayViewProjection,
        source_ids: &[String],
        source_messages: &[Message],
        snapshot_overlays: &[crate::compression::SummaryOverlay],
        journal: &mut dyn AgentJournal,
    ) -> Result<Vec<Message>, AgentError> {
        let OverlayViewProjection { view, view_sources } = projection;
        let Some(limit) = self.context_policy.context_token_limit() else {
            return Ok(view);
        };
        if view.len() < 3 {
            // 至少要留得住系统提示和最新一条消息，历史不足不压。
            return Ok(view);
        }
        // 经济闸门（auto-compression-economics 2.4）：有效窗口 × min_fold ×
        // 净收益 + 保护区统一判定；Defer 挂起本次折叠，原样返回视图，后续
        // 触发点重估（spec：不为凑量拆小折叠）。
        // 有效窗口 = 显式阈值 × ratio（闸门契约：effective_window_limit 由
        // 调用方预算好传入）；下限 clamp 到 1，防止 ratio<1 且阈值极小时
        // 窗口归零。显式阈值语义由 ratio=1 承载（测试与配置覆盖面）。
        // 闸门内部同样做视图侧吸附，Fold 给出的候选区间已对齐完整工具轮次
        // 且排除了保护区。
        let effective_window_limit = (limit as f32
            * self
                .context_policy
                .fold_gate_config()
                .effective_window_ratio)
            .floor()
            .max(1.0) as u32;
        let estimated = crate::compression::estimate_view_tokens(view.iter());
        let (view, fold_range) = match crate::compression::fold_decision(
            &view,
            effective_window_limit,
            self.context_policy.fold_gate_config(),
        ) {
            FoldDecision::Fold {
                start_index,
                end_index,
            } => (view, Some((start_index, end_index))),
            FoldDecision::Defer { reason } => {
                // 账本记账（3.1）：挂起事件也入账（估算口径），status 可观测
                // 「为什么没折」。内存追加，无落盘路径。
                if let Some(control) = self.context_control.as_ref() {
                    control.record_fold_event(crate::tools::FoldLedgerEvent {
                        estimated_tokens: estimated,
                        effective_window_limit,
                        folded_messages: 0,
                        folded_tokens: 0,
                        folded: false,
                        guard: false,
                        defer_reason: Some(reason),
                    });
                }
                (view, None)
            }
        };
        // 摘要路（D5 优先）：闸门 Fold 且执行器可用时执行；未发生则进守护路。
        let summarized = match fold_range {
            Some((start_index, end_index)) => self.run_summary_fold(
                &view_sources,
                start_index,
                end_index,
                source_ids,
                source_messages,
                snapshot_overlays,
                effective_window_limit,
                journal,
            )?,
            None => None,
        };
        if let Some(new_view) = summarized {
            return Ok(new_view);
        }
        // 守护路（context-guard-tier）：只补摘要路的位——摘要未发生（Defer/
        // 无执行器/覆盖层应用失败）且估算超守护线才到这；同轮不与摘要路竞争。
        self.run_guard_evict(
            &view,
            &view_sources,
            source_ids,
            source_messages,
            limit,
            journal,
        )
    }

    /// 摘要路：闸门候选区间执行摘要折叠（熔断器/嵌套摘要/账本记账，原逻辑
    /// 搬移）。返回 None = 摘要未发生（无执行器或执行失败），调用方进守护路。
    /// 折叠坐标全部来自 view_sources 折算后的源区间。
    #[allow(clippy::too_many_arguments)] // 坐标/源/覆盖层/账本同源，合参反而遮蔽
    fn run_summary_fold(
        &self,
        view_sources: &[(usize, usize)],
        start_index: usize,
        end_index: usize,
        source_ids: &[String],
        source_messages: &[Message],
        snapshot_overlays: &[crate::compression::SummaryOverlay],
        effective_window_limit: u32,
        journal: &mut dyn AgentJournal,
    ) -> Result<Option<Vec<Message>>, AgentError> {
        let Some(summary_executor) = self.registry.first_summary_executor() else {
            return Ok(None);
        };

        // 覆盖范围来自闸门 Fold 判定（2.4）：已跳过系统提示、最新一条与
        // 保护区轮次，且在视图上对齐完整工具轮次。
        // 视图坐标必须经投影折算回全量坐标（auto-compression-economics
        // 1.1）：视图里一条摘要占位代表整个源区间，按视图下标索引全量
        // 序列会坐标错位，落盘出与既有覆盖层部分交叠的区间，应用校验
        // 拒绝、整次自动压缩失败。
        // 折算后端点再按源吸附兜底（源侧轮次在视图折叠时可能被摘要吞掉，
        // 视图对齐不能保证源端点对齐）。
        let (source_start_index, _) = view_sources[start_index];
        let (_, source_end_index) = view_sources[end_index];
        let (source_start_index, source_end_index) = crate::compression::snap_range_to_tool_turns(
            source_messages,
            source_start_index,
            source_end_index,
        );
        let source_start_id = source_ids[source_start_index].clone();
        let source_end_id = source_ids[source_end_index].clone();
        // 熔断器跨轮持久（A2）：挂在共享槽上，自动压缩路与 context_compress
        // 工具路共用同一失败计数，3 次失败后整体熔断不再调摘要执行器。
        // 首次创建定执行器；两路执行器在生产装配中同源（runtime.rs 同取
        // registry.first_summary_executor），交叉计数语义等价。
        // 槽本身 OnceLock 惰性创建：&self 借用下安全首建，并发调用共享同一槽。
        let fallback_slot = Arc::clone(
            self.summary_fallback
                .get_or_init(|| Arc::new(Mutex::new(None::<SummaryFallback>))),
        );
        let executor = summary_executor;
        let mut guard = match fallback_slot.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let fallback = guard.get_or_insert_with(|| SummaryFallback::new(Arc::clone(&executor)));
        // 嵌套摘要（4.3）：折叠范围内完整包含的既有覆盖层文本进摘要输入，
        // 要点并入输出校验；部分交叠不可能存在（apply 校验拒绝交叠区间）。
        let prior_overlays: Vec<crate::compression::SummaryOverlay> = snapshot_overlays
            .iter()
            .filter(|overlay| {
                let contains_start = source_ids
                    .iter()
                    .take(source_start_index + 1)
                    .any(|id| id == &overlay.source_start_id);
                let contains_end = source_ids
                    .iter()
                    .skip(source_end_index)
                    .any(|id| id == &overlay.source_end_id);
                contains_start && contains_end
            })
            .cloned()
            .collect();
        // 摘要输入不带旧图片字节：折叠只影响模型视图，原始记录与附件保持不动。
        let summary_messages = source_messages[source_start_index..=source_end_index]
            .iter()
            .cloned()
            .map(|mut message| {
                message.attachments.clear();
                message
            })
            .collect();
        let outcome = fallback.summarize(SummaryInput {
            source_start_id: source_start_id.clone(),
            source_end_id: source_end_id.clone(),
            messages: summary_messages,
            restoration: ContextRestoration::default(),
            prior_overlays,
        });
        let Some(overlay) = outcome.overlay else {
            return Ok(None);
        };
        // 账本记账（3.1）：折叠成功事件（估算口径）。内存追加，无落盘路径。
        if let Some(control) = self.context_control.as_ref() {
            control.record_fold_event(crate::tools::FoldLedgerEvent {
                estimated_tokens: 0, // 触发时估算已在 Defer 路记账；Fold 路覆盖量为主
                effective_window_limit,
                folded_messages: source_end_index - source_start_index + 1,
                folded_tokens: crate::compression::estimate_view_tokens(
                    source_messages[source_start_index..=source_end_index].iter(),
                ),
                folded: true,
                guard: false,
                defer_reason: None,
            });
        }
        journal.append_summary_overlay(&overlay)?;
        let reloaded = journal.load_context()?;
        Ok(Some(
            apply_summary_overlays_with_projection(
                &reloaded.message_ids,
                &reloaded.messages,
                &reloaded.overlays,
            )
            .map_err(|_| AgentError::Session)?
            .view,
        ))
    }

    /// 守护路（context-guard-tier 2.2）：估算超守护线时把最老完整工具轮次
    /// 以确定性占位覆盖层移出模型视图。产出是普通 SummaryOverlay：审计留痕、
    /// 坐标投影、配对校验、context_search / context_decompress 检索还原
    /// 全部免费复用（design D2：落盘而非内存态）。移出耗尽仍超线 →
    /// `AgentError::ContextOverflow` 显式终止本轮，不发注定被拒收的请求。
    fn run_guard_evict(
        &self,
        view: &[Message],
        view_sources: &[(usize, usize)],
        source_ids: &[String],
        source_messages: &[Message],
        limit: u32,
        journal: &mut dyn AgentJournal,
    ) -> Result<Vec<Message>, AgentError> {
        let guard_tier = self.context_policy.guard_tier_config();
        let guard_trigger_limit = (limit as f32 * guard_tier.guard_trigger_ratio)
            .floor()
            .max(1.0) as u32;
        let guard_target_limit = (limit as f32 * guard_tier.guard_target_ratio)
            .floor()
            .max(1.0) as u32;
        let estimated = crate::compression::estimate_view_tokens(view.iter());
        let crate::compression::GuardDecision::Evict {
            start_index,
            end_index,
        } = crate::compression::guard_decision(
            view,
            guard_trigger_limit,
            guard_target_limit,
            self.context_policy.fold_gate_config().protect_recent_turns,
        )
        else {
            // 移出耗尽仍超线：显式终止本轮，不发注定被拒收的请求（D4）。
            // 触发线下已在 guard_decision 内 StandDown，不会到这分支的误报。
            if estimated > guard_trigger_limit {
                return Err(AgentError::ContextOverflow {
                    estimated_tokens: estimated,
                    guard_trigger_limit,
                });
            }
            return Ok(view.to_vec());
        };
        // 视图坐标投影折算回源坐标（与摘要路同一折算），端点再按源吸附兜底。
        let (source_start_index, _) = view_sources[start_index];
        let (_, source_end_index) = view_sources[end_index];
        let (source_start_index, source_end_index) = crate::compression::snap_range_to_tool_turns(
            source_messages,
            source_start_index,
            source_end_index,
        );
        let source_start_id = source_ids[source_start_index].clone();
        let source_end_id = source_ids[source_end_index].clone();
        // 确定性占位说明：列移出范围与找回方式（spec：占位文本指明检索还原）。
        let placeholder = format!(
            "[Context guard] Oldest tool turns ({}, {}) were evicted from this view to stay under the context window. Their full text remains in the session record: use context_search to retrieve the original content and context_decompress to restore it into the view.",
            source_start_id, source_end_id
        );
        let overlay =
            crate::compression::SummaryOverlay::new(source_start_id, source_end_id, placeholder)
                .map_err(|_| AgentError::Session)?;
        journal.append_summary_overlay(&overlay)?;
        // 账本记守护事件（spec：status 输出可区分于摘要折叠）。
        if let Some(control) = self.context_control.as_ref() {
            control.record_fold_event(crate::tools::FoldLedgerEvent {
                estimated_tokens: estimated,
                effective_window_limit: guard_trigger_limit,
                folded_messages: source_end_index - source_start_index + 1,
                folded_tokens: crate::compression::estimate_view_tokens(
                    source_messages[source_start_index..=source_end_index].iter(),
                ),
                folded: true,
                guard: true,
                defer_reason: None,
            });
        }
        let reloaded = journal.load_context()?;
        apply_summary_overlays_with_projection(
            &reloaded.message_ids,
            &reloaded.messages,
            &reloaded.overlays,
        )
        .map(|projection| projection.view)
        .map_err(|_| AgentError::Session)
    }

    fn preserve_unpersisted_response(&self, response: &str) {
        if let Ok(mut stored_response) = self.unpersisted_response.lock() {
            *stored_response = Some(response.to_owned());
        }
    }

    fn execute_tool(&self, call_id: &str, name: &str, arguments: &Value) -> Message {
        // 虚拟工具特判（code-mode D5）：不进注册表，只读定义查询通道。
        if matches!(name, "tool_catalog" | "tool_search") {
            return self.execute_virtual_tool(call_id, name, arguments);
        }
        // plugin_manager 特判（ADR-0016 决策 3）：热启停是注册表操作，非注册表实体工具；
        // 走 ToolAction::ManagePlugins 执行类审批。
        if name == "plugin_manager" {
            return self.execute_plugin_manager_tool(call_id, arguments);
        }
        let Some(tool) = self.registry.tool(name) else {
            return tool_error_message(call_id, "Tool is not registered.");
        };
        // 工具白名单执行面（built-in-subagent-roles 1.3）：可见面被目录模式遮蔽时，
        // 模型仍可能凭目录文本调用名单外工具；执行点同口径拦截，双面一致。
        if let Some(allowlist) = self.tool_allowlist.as_ref()
            && !allowlist.iter().any(|allowed| allowed == name)
        {
            return tool_error_message(call_id, "Tool is outside the delegated tool scope.");
        }
        let builder = ToolContext::build(&self.workspace, Arc::clone(&self.authorizer))
            // 红线：委托深度必须随 ToolContext 传入，否则子代理内恒视为第 0 层，
            // 封顶判定被构造性绕过（评审 P1）。
            .with_delegation_depth(self.delegation_depth);
        let builder = match self.background_tasks.clone() {
            Some(tasks) => builder.with_background_tasks(tasks),
            None => builder,
        };
        let builder = match self.context_control.clone() {
            Some(control) => builder.with_context_control(control),
            None => builder,
        };
        let builder = match self.syntax_validator.clone() {
            Some(validator) => builder.with_syntax_validator(validator),
            None => builder,
        };
        let builder = match self.symbol_enhancer.clone() {
            Some(enhancer) => builder.with_symbol_enhancer(enhancer),
            None => builder,
        };
        let builder = match self.sandbox.clone() {
            Some(spawn) => builder.with_sandbox_opt(Some(spawn)),
            None => builder,
        };
        // 审计事件缝（audit-event-stream）：agent 持有的总线同步传给工具上下文，
        // 决策事件在 run_authorized / read_authorized 内发射。
        let builder = builder.with_event_bus_opt(Some(self.event_bus.clone()));
        let builder = builder.with_file_touch_capture(self.file_touches.is_some());
        // 任务预算缝（built-in-subagent-roles 1.4）：agent 预算传给工具上下文，
        // delegate 再从这 fork 子预算；无预算时子代理自建受限预算。
        let builder = builder.with_task_budget_opt(self.task_budget.clone());
        let builder = builder.with_context_policy(self.context_policy.clone());
        // 熔断器共享槽穿线（评审 A2）：context_compress 工具路与自动压缩路
        // 共用同一 SummaryFallback（跨轮失败计数 + 熔断）。
        let builder = builder.with_summary_fallback_opt(Some(self.summary_fallback_slot()));
        // 项目指令透传（P2-3，design D9）：delegate 从这读父指令同面注入子代理。
        let builder = builder.with_project_instructions_opt(self.project_instructions.clone());
        let builder = builder
            .with_approval_opt(self.approval_interceptor.clone())
            .with_approval_gateway_opt(self.approval_gateway.clone())
            .with_question_gateway_opt(self.question_gateway.clone())
            .with_call_id(call_id.to_owned());
        let context = match builder.finish() {
            Ok(context) => context,
            Err(_) => return tool_error_message(call_id, "The selected workspace is unavailable."),
        };
        match tool.execute(arguments, &context) {
            Ok(value) => {
                self.record_file_touch(name, arguments, context.take_file_touch_prior(), &value);
                match ToolResultOffloader.offload(&value.to_string(), &context) {
                    Ok(view) => view.into_message(call_id),
                    Err(error) => tool_error_message(call_id, &error.to_string()),
                }
            }
            Err(error) => crate::virtual_tools::tool_error_message_typed(call_id, &error),
        }
    }

    /// 成功后的触达落账（file-pair-rollback D1）：只记成功动作，失败不记。
    fn record_file_touch(
        &self,
        name: &str,
        arguments: &Value,
        prior: Option<FileTouchPrior>,
        result: &Value,
    ) {
        let Some(sink) = self.file_touches.clone() else {
            return;
        };
        let (action, path): (&str, Option<&str>) = match name {
            "write_file" | "edit_file" => (
                name.trim_end_matches("_file"),
                arguments.get("path").and_then(Value::as_str),
            ),
            // delete 落原路径（result.original_path）；restore 落回填的原路径
            // （result.path），两者都退回 arguments.path 兼容非标准实现。
            "delete_file" | "restore_file" => (
                name.trim_end_matches("_file"),
                result
                    .get("original_path")
                    .or_else(|| result.get("path"))
                    .or_else(|| arguments.get("path"))
                    .and_then(Value::as_str),
            ),
            _ => return,
        };
        let Some(path) = path else {
            return;
        };
        let prior = prior.unwrap_or(FileTouchPrior {
            path: PathBuf::from(path),
            existed: true,
            prior: None,
            oversize: false,
        });
        let recycle_entry = result
            .get("entry_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        // 锁中毒时静默丢落账会让回滚漏恢复该文件，直接透传 poison 让上层感知。
        let mut rows = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        rows.push(crate::tools::FileTouch {
            action: action.to_owned(),
            path: prior.path,
            prior: prior.prior,
            existed: prior.existed,
            oversize: prior.oversize,
            recycle_entry,
        });
    }

    /// plugin_manager 执行：转调 virtual_tools 模块（B2-c 拆分，行为原样）。
    fn execute_plugin_manager_tool(&self, call_id: &str, arguments: &Value) -> Message {
        crate::virtual_tools::execute_plugin_manager_tool(self.virtual_deps(), call_id, arguments)
    }

    /// 虚拟工具执行：转调 virtual_tools 模块（B2-c 拆分，行为原样）。
    fn execute_virtual_tool(&self, call_id: &str, name: &str, arguments: &Value) -> Message {
        crate::virtual_tools::execute_virtual_tool(self.virtual_deps(), call_id, name, arguments)
    }

    /// 虚拟工具执行依赖快照：借用 AgentLoop 的注册表/授权器/审批缝字段，
    /// 不复制不持有；生命周期不出该方法调用。
    fn virtual_deps(&self) -> crate::virtual_tools::VirtualDeps<'_> {
        crate::virtual_tools::VirtualDeps {
            registry: &self.registry,
            authorizer: self.authorizer.as_ref(),
            tool_allowlist: self.tool_allowlist.as_deref(),
            event_bus: &self.event_bus,
            approval_interceptor: self.approval_interceptor.as_deref(),
            approval_gateway: self.approval_gateway.as_deref(),
            approval_cache: self.approval_cache.as_deref(),
            question_gateway_available: self.question_gateway.is_some(),
        }
    }

    /// 把 ContextControl 累积的 overlay 差量对账写回 journal。
    /// Append/Remove 按发生顺序重放；写失败时先清空控制态快照，避免下次重放重复增量。
    fn reconcile_overlays(
        &self,
        control: &ContextControl,
        journal: &mut dyn AgentJournal,
    ) -> Result<(), AgentError> {
        let updates = control.take_overlay_updates();
        if updates.is_empty() {
            return Ok(());
        }
        for update in updates {
            let result = match update {
                OverlayUpdate::Append(overlay) => journal.append_summary_overlay(&overlay),
                OverlayUpdate::Remove(index) => journal.remove_summary_overlay(index),
            };
            if result.is_err() {
                control.reset();
                return Err(AgentError::Session);
            }
        }
        Ok(())
    }
}

/// 工具错误消息统一组装：实现移入 virtual_tools 模块（B2-c），此处 re-export
/// 供 agent.rs 其余调用点与本 crate 内引用保持原路径可用。
pub(crate) use crate::virtual_tools::tool_error_message;

/// 目录文本：逐行列出工具名与一句话描述，作为 tool_catalog 的 description。
fn tool_catalog_text(definitions: &[crate::ToolDefinition]) -> String {
    let mut text =
        String::from("Registered tools (call tool_search to get full definitions before use):\n");
    for definition in definitions {
        text.push_str("- ");
        text.push_str(&definition.name);
        text.push_str(": ");
        text.push_str(definition.description.lines().next().unwrap_or(""));
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use super::InterruptFlag;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::{AgentJournal, AgentLoop, QueuedInjection, TaskBudget};
    use crate::compression::{SummaryError, SummaryExecutor, SummaryInput};
    use crate::plugins::{
        NativePlugin, PluginCapability, PluginDescriptor, PluginPermission, PluginRegistry,
    };
    use crate::tools::{ApplicationAuthorizer, PermissionTier};
    use crate::tools::{
        AuthorizationDecision, ReadFileTool, Tool, ToolAction, ToolAuthorizer, ToolContext,
        ToolError,
    };
    use crate::{
        Message, ModelMetadata, ModelRequest, ModelResponse, ProtocolId, Provider, ProviderError,
        ProviderErrorKind, Role, ToolCall, ToolDefinition, VendorId,
    };

    static NEXT_WORKSPACE: AtomicU64 = AtomicU64::new(0);

    struct TempWorkspace(PathBuf);

    impl TempWorkspace {
        fn new() -> std::io::Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "dilu-agent-test-{}-{}",
                std::process::id(),
                NEXT_WORKSPACE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct AllowAll;

    impl Clone for AllowAll {
        fn clone(&self) -> Self {
            AllowAll
        }
    }

    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    struct ProbeTool(Arc<AtomicUsize>);

    impl NativePlugin for ProbeTool {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "probe_tool",
                permissions: &[PluginPermission::ReadWorkspace],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Tool(self)
        }
    }

    impl Tool for ProbeTool {
        fn name(&self) -> &'static str {
            "probe_tool"
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name().to_owned(),
                description: "Return the probe value.".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {"value": {"type": "string"}}
                }),
            }
        }

        fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
            let action = ToolAction::ReadFile {
                path: PathBuf::from("probe.txt"),
            };
            context.run_authorized(&action, || {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(json!({"value": input["value"]}))
            })
        }
    }

    struct LargeTool;

    impl NativePlugin for LargeTool {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "large_tool",
                permissions: &[PluginPermission::ReadWorkspace],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Tool(self)
        }
    }

    impl Tool for LargeTool {
        fn name(&self) -> &'static str {
            "large_tool"
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name().to_owned(),
                description: "Return a large value.".to_owned(),
                input_schema: json!({"type": "object"}),
            }
        }

        fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
            context.run_authorized(
                &ToolAction::ReadFile {
                    path: PathBuf::from("large.txt"),
                },
                || Ok(Value::String("é".repeat(50_001))),
            )
        }
    }

    struct MockProvider {
        responses: Mutex<VecDeque<ModelResponse>>,
        requests: Arc<Mutex<Vec<ModelRequest>>>,
    }

    impl NativePlugin for MockProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.test",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for MockProvider {
        fn vendor(&self) -> &VendorId {
            static VENDOR: std::sync::OnceLock<VendorId> = std::sync::OnceLock::new();
            VENDOR.get_or_init(|| VendorId::from_static("openai"))
        }

        fn protocol(&self) -> ProtocolId {
            ProtocolId::OpenAiChat
        }

        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            self.requests
                .lock()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Transport, None))?
                .push(request.clone());
            self.responses
                .lock()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Transport, None))?
                .pop_front()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    #[derive(Default)]
    struct MemoryJournal {
        messages: Vec<Message>,
        overlays: Vec<super::SummaryOverlay>,
    }

    impl AgentJournal for MemoryJournal {
        fn load_messages(&self) -> Result<Vec<Message>, super::AgentError> {
            Ok(self.messages.clone())
        }

        fn append_message(&mut self, message: &Message) -> Result<(), super::AgentError> {
            self.messages.push(message.clone());
            Ok(())
        }

        fn append_summary_overlay(
            &mut self,
            overlay: &super::SummaryOverlay,
        ) -> Result<(), super::AgentError> {
            self.overlays.push(overlay.clone());
            Ok(())
        }

        fn load_context(&self) -> Result<super::ContextSnapshot, super::AgentError> {
            Ok(super::ContextSnapshot {
                message_ids: self
                    .messages
                    .iter()
                    .enumerate()
                    .map(|(index, _)| format!("message-{index}"))
                    .collect(),
                messages: self.messages.clone(),
                overlays: self.overlays.clone(),
            })
        }
    }

    /// 返回带覆盖层的快照：两条源消息被摘要替换，原始消息仍可从 load_messages 读到。
    struct OverlayJournal {
        messages: Vec<Message>,
        overlay: super::SummaryOverlay,
    }

    impl AgentJournal for OverlayJournal {
        fn load_messages(&self) -> Result<Vec<Message>, super::AgentError> {
            Ok(self.messages.clone())
        }

        fn append_message(&mut self, message: &Message) -> Result<(), super::AgentError> {
            self.messages.push(message.clone());
            Ok(())
        }

        fn load_context(&self) -> Result<super::ContextSnapshot, super::AgentError> {
            Ok(super::ContextSnapshot {
                message_ids: self
                    .messages
                    .iter()
                    .enumerate()
                    .map(|(index, _)| format!("message-{index}"))
                    .collect(),
                messages: self.messages.clone(),
                overlays: vec![self.overlay.clone()],
            })
        }
    }

    fn injection_agent_fixture(
        requests: Arc<Mutex<Vec<ModelRequest>>>,
    ) -> (Arc<PluginRegistry>, AllowAll) {
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_owned(),
                        name: "probe_tool".to_owned(),
                        arguments: json!({"value": "seen"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ])),
            requests,
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("registry ok");
        registry
            .register(ProbeTool(Arc::new(AtomicUsize::new(0))))
            .expect("registry ok");
        let registry = Arc::new(registry);
        (registry, AllowAll)
    }

    /// hook 否决落审计（audit-event-stream spec Req2）：deny hook 拦一次工具调用，
    /// 审计文件出一条 authorization_decision / denied / hook_veto 行，含摘要无原文。
    #[test]
    fn hook_veto_lands_denied_decision_in_audit() -> Result<(), Box<dyn std::error::Error>> {
        use crate::hooks;

        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = injection_agent_fixture(requests.clone());

        // deny hook：对 probe_tool 退出码 2。
        let script = workspace.0.join("deny.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 2\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        }
        let hooks_config = hooks::load_hooks_config_for_test(&format!(
            r#"[{{"on":"pre_tool_use","match":"probe_tool","command":["{}"]}}]"#,
            script.display()
        ));

        let audit_path = workspace.0.join("audit-test.jsonl");
        let audit = crate::audit::AuditSubscriber::open(&audit_path)?;
        let mut bus = crate::events::EventBus::new();
        hooks::attach_hooks(
            &mut bus,
            hooks::HookSubscriber::new(
                hooks_config,
                crate::tools::PermissionTier::CommandExecution,
            ),
        );
        bus.subscribe(Box::new(audit));

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_event_bus(Arc::new(bus));
        let mut journal = MemoryJournal::default();
        let answer = agent.respond("inspect the workspace".to_owned(), &mut journal)?;
        // veto 后调用被拦：模型收到 tool 错误消息后收尾，不再重试。
        assert_eq!(answer, "done");

        let content = std::fs::read_to_string(&audit_path)?;
        let rows: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("audit line json"))
            .collect();
        let veto_row = rows
            .iter()
            .find(|row| row["event"] == "authorization_decision" && row["source"] == "hook_veto")
            .expect("hook_veto decision row present");
        assert_eq!(veto_row["decision"], "denied");
        assert_eq!(veto_row["action"], "probe_tool");
        assert!(
            !content.contains("seen"),
            "tool arguments must not land in audit"
        );
        Ok(())
    }

    #[test]
    fn queued_prompt_is_injected_at_tool_boundary() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = injection_agent_fixture(requests.clone());
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from([
            QueuedInjection {
                seq: 1,
                prompt: "focus on file A".to_owned(),
                attachments: Vec::new(),
            },
        ])));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_pending_injection(queue);
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("inspect the workspace".to_owned(), &mut journal)?;

        assert_eq!(answer, "done");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert_eq!(captured.len(), 2);
        // 注入只出现在第二轮请求（工具边界之后），首轮请求没有。
        assert!(
            !captured[0]
                .messages
                .iter()
                .any(|message| message.content.contains("[queued] "))
        );
        let injected = captured[1]
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.as_str())
            .expect("injected user message present");
        assert_eq!(injected, "[queued] focus on file A");
        // journal 里注入是一条普通 user 记录，位于 tool 记录之后。
        let journal_user_tail = journal
            .messages
            .iter()
            .filter(|message| message.role == Role::User)
            .map(|message| message.content.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            journal_user_tail,
            vec!["inspect the workspace", "[queued] focus on file A"]
        );
        Ok(())
    }

    #[test]
    fn multiple_queued_prompts_inject_fifo_in_one_record() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = injection_agent_fixture(requests.clone());
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from([
            QueuedInjection {
                seq: 1,
                prompt: "second thought A".to_owned(),
                attachments: Vec::new(),
            },
            QueuedInjection {
                seq: 2,
                prompt: "second thought B".to_owned(),
                attachments: Vec::new(),
            },
        ])));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_pending_injection(queue);
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("start".to_owned(), &mut journal)?;
        assert_eq!(answer, "done");

        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let injected = captured[1]
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.as_str())
            .expect("injected user message present");
        // FIFO 合并成一条记录（一个边界一条 user 记录，缓存作废面最小）。
        assert_eq!(
            injected,
            "[queued] second thought A\n[queued] second thought B"
        );
        let user_records = journal
            .messages
            .iter()
            .filter(|message| message.role == Role::User)
            .count();
        assert_eq!(user_records, 2);
        Ok(())
    }

    struct ImageMockProvider {
        responses: Mutex<VecDeque<ModelResponse>>,
        requests: Arc<Mutex<Vec<ModelRequest>>>,
    }

    impl NativePlugin for ImageMockProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.image",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for ImageMockProvider {
        fn vendor(&self) -> &VendorId {
            static VENDOR: std::sync::OnceLock<VendorId> = std::sync::OnceLock::new();
            VENDOR.get_or_init(|| VendorId::from_static("openai"))
        }

        fn protocol(&self) -> ProtocolId {
            ProtocolId::OpenAiChat
        }

        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            self.requests
                .lock()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Transport, None))?
                .push(request.clone());
            self.responses
                .lock()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Transport, None))?
                .pop_front()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            let mut capabilities = std::collections::BTreeSet::new();
            capabilities.insert(crate::ModelCapability::ImageInput);
            ModelMetadata {
                capabilities: Some(capabilities),
                ..ModelMetadata::default()
            }
        }
    }

    fn png_attachment() -> crate::ImageAttachment {
        crate::ImageAttachment::from_bytes(
            "image/png",
            Some("shot.png".to_string()),
            b"\x89PNG\r\n\x1a\nrest".to_vec(),
        )
    }

    fn image_fixture(
        responses: Vec<ModelResponse>,
        requests: Arc<Mutex<Vec<ModelRequest>>>,
    ) -> Arc<PluginRegistry> {
        let provider = ImageMockProvider {
            responses: Mutex::new(VecDeque::from(responses)),
            requests,
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("registry ok");
        Arc::new(registry)
    }

    #[test]
    fn respond_with_input_sends_images_and_allows_image_only_message()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = image_fixture(
            vec![ModelResponse {
                text: "ok".to_string(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            requests.clone(),
        );
        let agent = AgentLoop::new(
            "provider.image",
            "vision-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();
        let attachment = png_attachment();
        let answer = agent.respond_with_input(
            crate::UserInput::new("", vec![attachment.clone()]),
            &mut journal,
        )?;
        assert_eq!(answer, "ok");
        let user = journal
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .expect("user message");
        assert_eq!(user.content, "");
        assert_eq!(user.attachments, vec![attachment.clone()]);
        let captured = requests.lock().map_err(|_| std::io::Error::other("lock"))?;
        assert_eq!(captured.len(), 1);
        let sent = captured[0]
            .messages
            .iter()
            .find(|message| message.role == Role::User)
            .expect("sent user");
        assert_eq!(sent.attachments, vec![attachment]);
        Ok(())
    }

    #[test]
    fn respond_with_input_rejects_empty_and_invalid_before_journaling()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = image_fixture(
            vec![ModelResponse {
                text: "ok".to_string(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            requests.clone(),
        );
        let agent = AgentLoop::new(
            "provider.image",
            "vision-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();
        assert!(
            agent
                .respond_with_input(crate::UserInput::text("   "), &mut journal)
                .is_err()
        );
        let invalid = crate::ImageAttachment::from_bytes("image/png", None, b"not image".to_vec());
        assert!(
            agent
                .respond_with_input(crate::UserInput::new("x", vec![invalid]), &mut journal)
                .is_err()
        );
        assert!(journal.messages.is_empty());
        assert!(
            requests
                .lock()
                .map_err(|_| std::io::Error::other("lock"))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn respond_with_input_rejects_images_without_capability_before_journaling()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _) = injection_agent_fixture(requests.clone());
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();
        assert!(
            agent
                .respond_with_input(
                    crate::UserInput::new("look", vec![png_attachment()]),
                    &mut journal
                )
                .is_err()
        );
        assert!(journal.messages.is_empty());
        assert!(
            requests
                .lock()
                .map_err(|_| std::io::Error::other("lock"))?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn queued_injections_merge_attachments_in_order_at_tool_boundary()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = image_fixture(
            vec![
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_string(),
                        name: "probe_tool".to_string(),
                        arguments: json!({"value": "seen"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_string(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ],
            requests.clone(),
        );
        let mut registry = registry;
        Arc::get_mut(&mut registry)
            .expect("unique registry")
            .register(ProbeTool(Arc::new(AtomicUsize::new(0))))?;
        let first = png_attachment();
        let second = crate::ImageAttachment::from_bytes("image/gif", None, b"GIF89a".to_vec());
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from([
            QueuedInjection {
                seq: 1,
                prompt: "first".to_string(),
                attachments: vec![first.clone()],
            },
            QueuedInjection {
                seq: 2,
                prompt: "second".to_string(),
                attachments: vec![second.clone()],
            },
        ])));
        let agent = AgentLoop::new(
            "provider.image",
            "vision-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_pending_injection(queue);
        let mut journal = MemoryJournal::default();
        let answer = agent.respond_with_input(
            crate::UserInput::new("start", vec![first.clone()]),
            &mut journal,
        )?;
        assert_eq!(answer, "done");
        let injected = journal
            .messages
            .iter()
            .find(|message| message.content.contains("[queued] first"))
            .expect("injected record");
        assert_eq!(injected.content, "[queued] first\n[queued] second");
        assert_eq!(injected.attachments, vec![first, second]);
        Ok(())
    }

    #[test]
    fn interrupted_turn_leaves_queued_prompts_queued() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = injection_agent_fixture(requests.clone());
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from([
            QueuedInjection {
                seq: 1,
                prompt: "too late".to_owned(),
                attachments: Vec::new(),
            },
        ])));
        let flag = crate::agent::InterruptFlag::new();
        flag.trigger();
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_pending_injection(queue.clone())
        .with_interrupt_flag(flag);
        let mut journal = MemoryJournal::default();

        // 回合开始前已打断：直接收尾，注入不被消费。
        let answer = agent.respond("go".to_owned(), &mut journal)?;
        assert!(answer.contains("interrupted"));
        let still_queued = queue
            .lock()
            .map_err(|_| std::io::Error::other("queue lock poisoned"))?;
        assert_eq!(still_queued.len(), 1);
        assert_eq!(still_queued[0].prompt, "too late");
        drop(still_queued);
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert!(captured.is_empty());
        Ok(())
    }

    #[test]
    fn interrupt_during_tool_round_leaves_queued_prompts_queued()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let interrupting_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let interrupt = InterruptFlag::new();
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![tool_call("call-1", "interrupting_tool")],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ])),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(InterruptingTool(
            interrupting_calls.clone(),
            interrupt.clone(),
        ))?;

        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from([
            QueuedInjection {
                seq: 1,
                prompt: "mid-turn nudge".to_owned(),
                attachments: Vec::new(),
            },
        ])));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_pending_injection(queue.clone())
        .with_interrupt_flag(interrupt.clone());
        let mut journal = MemoryJournal::default();

        // 工具轮进行中打断：工具错误消息落盘后直接收尾，
        // 下一轮注入检查不可达，注入不被消费。
        let answer = agent.respond("go".to_owned(), &mut journal)?;
        assert!(answer.contains("interrupted"));
        assert_eq!(interrupting_calls.load(Ordering::SeqCst), 1);
        let still_queued = queue
            .lock()
            .map_err(|_| std::io::Error::other("queue lock poisoned"))?;
        assert_eq!(still_queued.len(), 1);
        assert_eq!(still_queued[0].prompt, "mid-turn nudge");
        drop(still_queued);
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        // 只有一次模型请求（首轮），工具轮打断后没有第二轮。
        assert_eq!(captured.len(), 1);
        assert!(
            !journal
                .messages
                .iter()
                .any(|message| message.content.contains("[queued] "))
        );
        Ok(())
    }

    #[test]
    fn turns_without_injections_keep_requests_unchanged() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = injection_agent_fixture(requests.clone());
        // 不挂注入句柄（None 短路）。
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("inspect the workspace".to_owned(), &mut journal)?;
        assert_eq!(answer, "done");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert_eq!(captured.len(), 2);
        for request in captured.iter() {
            assert!(
                request
                    .messages
                    .iter()
                    .all(|message| !message.content.contains("[queued] "))
            );
        }
        Ok(())
    }

    #[test]
    fn executes_registered_tool_and_returns_final_answer() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_owned(),
                        name: "probe_tool".to_owned(),
                        arguments: json!({"value": "seen"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ])),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(ProbeTool(tool_calls.clone()))?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("inspect the workspace".to_owned(), &mut journal)?;

        assert_eq!(answer, "done");
        assert_eq!(tool_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            journal
                .messages
                .last()
                .map(|message| message.content.as_str()),
            Some("done")
        );
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert_eq!(captured.len(), 2);
        assert_eq!(captured[0].model, "test-model");
        assert!(
            captured[0]
                .tools
                .iter()
                .any(|tool| tool.name == "probe_tool")
        );
        assert!(captured[0].messages.iter().any(|message| {
            message.role == Role::User && message.content == "inspect the workspace"
        }));
        assert!(captured[1].messages.iter().any(|message| {
            message.role == Role::Tool && message.tool_call_id.as_deref() == Some("call-1")
        }));
        Ok(())
    }

    #[test]
    fn oversized_tool_results_are_offloaded_and_recoverable_through_the_file_tool()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "large-call".to_owned(),
                        name: "large_tool".to_owned(),
                        arguments: json!({}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                ModelResponse {
                    text: "readable".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ])),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(LargeTool)?;
        registry.register(ReadFileTool)?;

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        assert_eq!(
            agent.respond("inspect large output".to_owned(), &mut journal)?,
            "readable"
        );
        let tool_message = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .ok_or_else(|| std::io::Error::other("tool result was not recorded"))?;
        let path = tool_message
            .content
            .split("Full output is saved at: ")
            .nth(1)
            .ok_or_else(|| std::io::Error::other("tool result was not offloaded"))?;
        let context = ToolContext::new(&workspace.0, Arc::new(AllowAll))?;
        let recovered = ReadFileTool.execute(&json!({"path": path}), &context)?;
        let expected = Value::String("é".repeat(50_001)).to_string();
        assert_eq!(recovered["content"].as_str(), Some(expected.as_str()));
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert!(captured[1].messages.iter().any(|message| {
            message.role == Role::Tool
                && message.tool_call_id.as_deref() == Some("large-call")
                && message.content.len() < 2_500
        }));
        Ok(())
    }

    struct DenyAll;

    impl ToolAuthorizer for DenyAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Denied
        }
    }

    struct FailingJournal {
        messages: Vec<Message>,
        append_count: usize,
        fail_at: usize,
    }

    impl AgentJournal for FailingJournal {
        fn load_messages(&self) -> Result<Vec<Message>, super::AgentError> {
            Ok(self.messages.clone())
        }

        fn append_message(&mut self, message: &Message) -> Result<(), super::AgentError> {
            self.append_count += 1;
            if self.append_count == self.fail_at {
                return Err(super::AgentError::Session);
            }
            self.messages.push(message.clone());
            Ok(())
        }
    }

    fn registry_with(
        responses: Vec<ModelResponse>,
        tool_calls: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<ModelRequest>>>,
    ) -> Result<Arc<PluginRegistry>, crate::plugins::PluginRegistryError> {
        let provider = MockProvider {
            responses: Mutex::new(responses.into()),
            requests,
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(ProbeTool(tool_calls))?;
        Ok(Arc::new(registry))
    }

    fn tool_call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: json!({"value": "seen"}),
            provider_metadata: None,
        }
    }

    /// 回退摘要达成的历史压缩：超过阈值时整段历史被覆盖层替换。
    #[derive(Clone)]
    struct SummarizingExecutor;

    impl NativePlugin for SummarizingExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.test",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for SummarizingExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
            Ok(format!("summarized {} messages", input.messages.len()))
        }
    }

    #[test]
    fn context_limit_triggers_summary_overlay_and_persists_it_append_only()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered after compression".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(SummarizingExecutor)?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1)
        // 显式阈值路径语义不变（spec）：旧触发行为由宽松闸门参数承载——
        // ratio=1 取全窗口、min_fold=1 不设量门槛、protect=0 不保护尾轮。
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        // 两条超阈值历史消息 + 一条新提问；触发时前两条被摘要覆盖。
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;

        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered after compression");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        assert!(sent.iter().any(|message| message.role == Role::System
            && message.content.contains("summarized 2 messages")));
        assert!(!sent.iter().any(|message| message.content == "x".repeat(64)));
        assert!(!sent.iter().any(|message| message.content == "y".repeat(64)));
        assert!(sent.iter().any(|message| message.content == "continue"));
        // 原始消息一条不少；覆盖层追加为独立记录。
        let raw = journal.load_messages()?;
        assert_eq!(raw.len(), 4);
        assert_eq!(raw[0].content, "x".repeat(64));
        assert_eq!(raw[3].content, "answered after compression");
        assert_eq!(journal.load_context()?.overlays.len(), 1);
        Ok(())
    }

    #[derive(Clone)]
    struct AttachmentRecordingExecutor {
        seen_attachments: Arc<AtomicUsize>,
    }

    impl NativePlugin for AttachmentRecordingExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.attachments",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for AttachmentRecordingExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
            let count: usize = input
                .messages
                .iter()
                .map(|message| message.attachments.len())
                .sum();
            self.seen_attachments.fetch_add(count, Ordering::Relaxed);
            Ok(format!("summarized {} messages", input.messages.len()))
        }
    }

    #[test]
    fn compression_omits_old_image_attachments_but_keeps_stored_records()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered after compression".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        let seen_attachments = Arc::new(AtomicUsize::new(0));
        registry.register(AttachmentRecordingExecutor {
            seen_attachments: Arc::clone(&seen_attachments),
        })?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1)
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        let image = crate::ImageAttachment::from_bytes(
            "image/png",
            Some("keep.png".to_owned()),
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 7],
        );
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            attachments: vec![image.clone()],
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            attachments: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;

        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered after compression");
        assert_eq!(seen_attachments.load(Ordering::Relaxed), 0);
        let raw = journal.load_messages()?;
        assert_eq!(raw[0].attachments, vec![image]);
        assert_eq!(raw.len(), 4);
        Ok(())
    }

    /// 自动压缩落盘端点对齐不变式（设计 D3）：overlay 磁盘端点必须是吸附后
    /// 的对齐端点，摘要输入与 overlay 声称的区间同口径。选区吸附已接入
    /// compress_view_if_over_limit；现存 respond 流的选区几乎恒对齐（终点
    /// 恒落轮末或普通消息），本测试守护该不变式不被后续改动破坏。
    #[test]
    fn context_limit_snaps_split_tool_turn_before_persisting_overlay()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered after compression".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(SummarizingExecutor)?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1)
        // 显式阈值路径语义不变（spec）：旧触发行为由宽松闸门参数承载——
        // ratio=1 取全窗口、min_fold=1 不设量门槛、protect=0 不保护尾轮。
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        // 历史含一个完整工具轮次（assistant(c1,c2) + 两条结果）夹在普通消息
        // 之间；新提问追加后覆盖范围把它们包进去。
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: vec![
                ToolCall {
                    id: "c1".to_owned(),
                    name: "probe".to_owned(),
                    arguments: serde_json::json!({}),
                    provider_metadata: None,
                },
                ToolCall {
                    id: "c2".to_owned(),
                    name: "probe".to_owned(),
                    arguments: serde_json::json!({}),
                    provider_metadata: None,
                },
            ],
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::Tool,
            content: "r1".repeat(32),
            tool_calls: Vec::new(),
            tool_call_id: Some("c1".to_owned()),
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        // 原始记录含悬空 c2（无结果，模拟历史工具结果落账失败）：悬空在
        // 基线内，压缩透传该缺口，不得因此报错。
        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered after compression");
        let overlays = journal.load_context()?.overlays;
        assert_eq!(overlays.len(), 1, "one overlay persisted");
        let ids = journal.load_context()?.message_ids;
        let start_pos = ids.iter().position(|id| *id == overlays[0].source_start_id);
        let end_pos = ids.iter().position(|id| *id == overlays[0].source_end_id);
        let (Some(start_pos), Some(end_pos)) = (start_pos, end_pos) else {
            return Err("overlay endpoints not in message ids".into());
        };
        // 落盘端点必须已对齐：覆盖范围 [start..=end] 内不得切开工具轮次
        // （起点扩到轮首、终点退到轮次之前）。
        let messages = journal.load_messages()?;
        let snapped = crate::compression::snap_range_to_tool_turns(&messages, start_pos, end_pos);
        assert_eq!(
            (start_pos, end_pos),
            snapped,
            "persisted overlay endpoints must already be aligned"
        );
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        assert!(
            sent.iter()
                .any(|message| message.role == Role::System
                    && message.content.contains("summarized"))
        );
        Ok(())
    }

    /// 端点坐标缺陷回归（auto-compression-economics 1.1）：已有一个覆盖层
    /// 生效时视图序列比全量记录短，二次触发自动压缩必须按视图坐标折算回
    /// 全量落盘端点。旧实现拿视图下标直接索引全量 id（坐标错位），新覆盖
    /// 层与旧覆盖层部分交叠，应用校验拒绝落盘（自动压缩整次失败）。
    #[test]
    fn context_limit_resolves_endpoints_against_overlaid_view()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered after compression".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(SummarizingExecutor)?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1)
        // 显式阈值路径语义不变（spec）：旧触发行为由宽松闸门参数承载——
        // ratio=1 取全窗口、min_fold=1 不设量门槛、protect=0 不保护尾轮。
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        // 预置一条已生效覆盖层（覆盖 message-1..message-3）：本次请求的视图
        // = [system, 旧摘要, 新提问]，比全量记录（5 条）短两条。
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::System,
            content: "sys".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "old question".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_summary_overlay(&super::SummaryOverlay::new(
            "message-1",
            "message-3",
            "first summary",
        )?)?;

        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered after compression");
        let context = journal.load_context()?;
        assert_eq!(
            context.overlays.len(),
            2,
            "second fold must persist a new overlay"
        );
        let newer = &context.overlays[1];
        let start_pos = context
            .message_ids
            .iter()
            .position(|id| id == &newer.source_start_id);
        let end_pos = context
            .message_ids
            .iter()
            .position(|id| id == &newer.source_end_id);
        let (Some(start_pos), Some(end_pos)) = (start_pos, end_pos) else {
            return Err("second overlay endpoints not in message ids".into());
        };
        // 新覆盖层必须完整覆盖旧覆盖层区间（包含关系取代语义），不得交叠。
        assert!(
            start_pos <= 1 && end_pos >= 3,
            "second overlay must fully cover the prior overlay range, got {start_pos}..{end_pos}"
        );
        // 模型看到的视图：旧摘要被新摘要取代，不再出现旧摘要文本。
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        assert!(
            sent.iter()
                .any(|message| message.role == Role::System
                    && message.content.contains("summarized"))
        );
        assert!(
            !sent
                .iter()
                .any(|message| message.content.contains("first summary"))
        );
        Ok(())
    }

    /// 回退摘要熔断跨轮持久（评审 A2 回归）：多轮 respond 连续失败 3 次后，
    /// 第 4 轮不再调用摘要执行器（旧实现每轮新建熔断器，计数永不累积，
    /// 每轮都会白调一次注定失败的执行器）。
    #[derive(Clone)]
    struct CountingFailingExecutor {
        calls: Arc<AtomicUsize>,
    }

    impl NativePlugin for CountingFailingExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.counting-failing",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for CountingFailingExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(SummaryError::ExecutionFailed)
        }
    }

    #[test]
    fn summary_fallback_circuit_breaks_across_respond_rounds()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let calls = Arc::new(AtomicUsize::new(0));
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![
                ModelResponse {
                    text: "round 1".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 2".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 3".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 4".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(CountingFailingExecutor {
            calls: Arc::clone(&calls),
        })?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1)
        // 显式阈值路径语义不变（spec）：旧触发行为由宽松闸门参数承载——
        // ratio=1 取全窗口、min_fold=1 不设量门槛、protect=0 不保护尾轮。
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;

        for round in 1..=4 {
            let answer = agent.respond(format!("round {round}"), &mut journal)?;
            assert_eq!(answer, format!("round {round}"));
        }

        // 前 3 轮各调一次失败执行器（计数 3 → 熔断）；第 4 轮熔断生效，
        // 不再调用（旧实现这里会是 4）。
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // 熔断后摘要不再写覆盖层；视图超守护线由守护层接管移出（D6 三态），
        // 占位覆盖层落盘，原文一条不删（Article 4）：2 条种子 + 4 轮×2 条。
        assert_eq!(journal.load_messages()?.len(), 10);
        assert!(
            journal
                .load_context()?
                .overlays
                .iter()
                .all(|overlay| overlay.summary.contains("context_search")),
            "only guard placeholders, no summary overlays"
        );
        Ok(())
    }

    #[test]
    fn summary_failure_keeps_the_original_view_and_still_answers()
    -> Result<(), Box<dyn std::error::Error>> {
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered from raw".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        // 失败替身：本地定义，三次失败即熔断回原视图。
        #[derive(Clone)]
        struct FailingExecutor;
        impl NativePlugin for FailingExecutor {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "summary.failing-local",
                    permissions: &[],
                }
            }

            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::SummaryExecutor(&FailingExecutor)
            }
        }

        impl SummaryExecutor for FailingExecutor {
            fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
                Arc::new(self.clone())
            }

            fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
                Err(SummaryError::ExecutionFailed)
            }
        }
        registry.register(FailingExecutor)?;

        let workspace = TempWorkspace::new()?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1)
        // 显式阈值路径语义不变（spec）：旧触发行为由宽松闸门参数承载——
        // ratio=1 取全窗口、min_fold=1 不设量门槛、protect=0 不保护尾轮。
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;

        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered from raw");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        // 摘要失败不再原样照发（D6 三态）：守护移出超线的老消息，视图
        // 换成占位，回合照常应答；原文仍在会话记录，未删（Article 4）。
        assert!(
            !sent.iter().any(|message| message.content == "x".repeat(64)),
            "evicted content must leave the view"
        );
        assert!(
            sent.iter()
                .any(|message| message.content.contains("context_search")),
            "sent view must contain the guard placeholder"
        );
        assert!(
            journal
                .load_messages()?
                .iter()
                .any(|message| message.content == "x".repeat(64)),
            "raw session record must keep the original"
        );
        assert!(
            journal
                .load_context()?
                .overlays
                .iter()
                .all(|overlay| overlay.summary.contains("context_search")),
            "only guard placeholders, no summary overlays"
        );
        Ok(())
    }

    #[test]
    fn model_request_uses_overlay_view_and_keeps_raw_messages()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered from summary".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = OverlayJournal {
            messages: vec![
                Message {
                    role: Role::User,
                    content: "first topic".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    attachments: Vec::new(),
                },
                Message {
                    role: Role::Assistant,
                    content: "long forgotten answer".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    attachments: Vec::new(),
                },
            ],
            overlay: super::SummaryOverlay::new("message-0", "message-1", "summary of both")?,
        };

        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered from summary");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        assert!(sent.iter().any(|message| message.role == Role::System
            && message.content.contains("summary of both")
            && message.content.contains("message-0..message-1")));
        assert!(!sent.iter().any(|message| message.content == "first topic"));
        assert!(
            !sent
                .iter()
                .any(|message| message.content == "long forgotten answer")
        );
        assert!(
            sent.iter()
                .any(|message| message.role == Role::User && message.content == "continue")
        );
        // 原始记录不被改写，仍可按原顺序读取（初始两条 + 追加的 user 共 3 条）。
        let raw = journal.load_messages()?;
        assert_eq!(raw.len(), 4);
        assert_eq!(raw[0].content, "first topic");
        assert_eq!(raw[1].content, "long forgotten answer");
        assert_eq!(raw[2].content, "continue");
        assert_eq!(raw[3].content, "answered from summary");
        Ok(())
    }

    #[test]
    fn denied_and_unknown_tool_calls_do_not_execute() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![
                        tool_call("call-missing", "missing_tool"),
                        tool_call("call-denied", "probe_tool"),
                    ],
                    usage: None,
                },
                ModelResponse {
                    text: "finished safely".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ],
            tool_calls.clone(),
            requests.clone(),
        )?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(DenyAll),
        );
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("inspect only".to_owned(), &mut journal)?;

        assert_eq!(answer, "finished safely");
        assert_eq!(tool_calls.load(Ordering::SeqCst), 0);
        let tool_results = journal
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tool_results.len(), 2);
        assert!(tool_results[0].content.contains("not registered"));
        assert!(tool_results[1].content.contains("denied"));
        Ok(())
    }

    /// 第一次执行即触发打断的工具：验证「工具执行间隙」边界的专用夹具。
    struct InterruptingTool(Arc<AtomicUsize>, InterruptFlag);

    impl NativePlugin for InterruptingTool {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "interrupting_tool",
                permissions: &[PluginPermission::ReadWorkspace],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Tool(self)
        }
    }

    impl Tool for InterruptingTool {
        fn name(&self) -> &'static str {
            "interrupting_tool"
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name().to_owned(),
                description: "Trigger the interrupt on execution.".to_owned(),
                input_schema: json!({"type": "object", "properties": {}}),
            }
        }

        fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
            let action = ToolAction::ReadFile {
                path: PathBuf::from("probe.txt"),
            };
            context.run_authorized(&action, || {
                self.0.fetch_add(1, Ordering::SeqCst);
                self.1.trigger();
                Ok(json!({"triggered": true}))
            })
        }
    }

    #[test]
    fn interrupt_stops_pending_tool_calls_and_records_the_fact()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: String::new(),
                tool_calls: vec![tool_call("call-1", "probe_tool")],
                usage: None,
            }],
            tool_calls.clone(),
            requests.clone(),
        )?;

        let interrupt = InterruptFlag::new();
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_interrupt_flag(interrupt.clone());
        // 回合开始前已触发：直接收尾，不发模型请求、不执行任何工具。
        interrupt.trigger();
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("probe things".to_owned(), &mut journal)?;

        assert!(answer.contains("interrupted"));
        assert_eq!(tool_calls.load(Ordering::SeqCst), 0);
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert_eq!(captured.len(), 0);
        let tool_results = journal
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .count();
        assert_eq!(tool_results, 0);
        assert!(
            journal
                .messages
                .iter()
                .any(|message| message.role == Role::Assistant
                    && message.content.contains("interrupted"))
        );
        Ok(())
    }

    #[test]
    fn interrupt_between_tool_executions_stops_remaining_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let probe_calls = Arc::new(AtomicUsize::new(0));
        let interrupting_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let interrupt = InterruptFlag::new();
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([ModelResponse {
                text: String::new(),
                tool_calls: vec![
                    tool_call("call-1", "interrupting_tool"),
                    tool_call("call-2", "probe_tool"),
                ],
                usage: None,
            }])),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(InterruptingTool(
            interrupting_calls.clone(),
            interrupt.clone(),
        ))?;
        registry.register(ProbeTool(probe_calls.clone()))?;

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_interrupt_flag(interrupt);
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("probe things".to_owned(), &mut journal)?;

        // 第一个工具执行后触发打断：第二个工具不执行，补错误结果，回合收尾
        assert!(answer.contains("interrupted"));
        assert_eq!(interrupting_calls.load(Ordering::SeqCst), 1);
        assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
        let tool_results = journal
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tool_results.len(), 2);
        assert_eq!(tool_results[0].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(tool_results[1].tool_call_id.as_deref(), Some("call-2"));
        assert!(tool_results[1].content.contains("Interrupted"));
        assert!(
            journal
                .messages
                .iter()
                .any(|message| message.role == Role::Assistant
                    && message.content.contains("interrupted"))
        );
        Ok(())
    }

    #[test]
    fn final_answer_remains_available_when_session_append_fails()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answer not saved".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests,
        )?;

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = FailingJournal {
            messages: Vec::new(),
            append_count: 0,
            fail_at: 3,
        };

        let result = agent.respond("give me an answer".to_owned(), &mut journal);

        assert_eq!(result, Err(super::AgentError::Session));
        assert_eq!(
            agent.take_unpersisted_response().as_deref(),
            Some("answer not saved")
        );
        assert_eq!(agent.take_unpersisted_response(), None);
        Ok(())
    }

    #[test]
    fn journal_failure_stops_before_the_requested_tool_runs()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: String::new(),
                tool_calls: vec![tool_call("call-1", "probe_tool")],
                usage: None,
            }],
            tool_calls.clone(),
            requests.clone(),
        )?;

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = FailingJournal {
            messages: Vec::new(),
            append_count: 0,
            fail_at: 3,
        };

        let result = agent.respond("do the requested work".to_owned(), &mut journal);

        assert_eq!(result, Err(super::AgentError::Session));
        assert_eq!(tool_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            requests.lock().map(|items| items.len()).unwrap_or_default(),
            1
        );
        Ok(())
    }

    /// 无预算时不设工具次数上限（1.4）：16 次硬截断已移除，循环只在预算/
    /// 打断/模型自然收尾时停止。未配预算的调用面由调用方自担（宿主默认
    /// 1.4 总预算，见 runtime 装配测试）。
    #[test]
    fn runs_past_sixteen_tool_calls_without_budget_until_provider_ends()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let rounds: usize = 18;
        let responses = (0..rounds)
            .map(|index| {
                let is_last = index == rounds - 1;
                ModelResponse {
                    text: if is_last {
                        "done".to_owned()
                    } else {
                        String::new()
                    },
                    tool_calls: if is_last {
                        Vec::new()
                    } else {
                        vec![tool_call(&format!("call-{index}"), "probe_tool")]
                    },
                    usage: None,
                }
            })
            .collect();
        let registry = registry_with(responses, tool_calls.clone(), requests.clone())?;

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("keep working".to_owned(), &mut journal)?;

        assert_eq!(answer, "done");
        assert_eq!(tool_calls.load(Ordering::SeqCst), rounds - 1);
        Ok(())
    }

    /// 任务预算按轮次熔断（1.4）：预算内工具调用不再受 16 次硬截断，
    /// 预算耗尽即停并记录预算答案（design D6）。
    #[test]
    fn stops_when_round_budget_is_exhausted_and_records_a_budget_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let rounds: usize = 5;
        let responses = (0..rounds + 1)
            .map(|index| ModelResponse {
                text: String::new(),
                tool_calls: vec![tool_call(&format!("call-{index}"), "probe_tool")],
                usage: None,
            })
            .collect();
        let registry = registry_with(responses, tool_calls.clone(), requests.clone())?;

        let budget = TaskBudget::new(None, Some(rounds as u64));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_task_budget(budget);
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("keep working".to_owned(), &mut journal)?;

        // 第 5 次记账后轮次归零，该轮已发出的工具调用被拦截不执行（安全优先），
        // 回合尾直接收预算答案，不再发起第 6 次模型请求。
        assert_eq!(answer, super::BUDGET_EXHAUSTED_MESSAGE);
        assert_eq!(tool_calls.load(Ordering::SeqCst), rounds - 1);
        assert_eq!(
            requests.lock().map(|items| items.len()).unwrap_or_default(),
            rounds
        );
        assert_eq!(
            journal.messages.last().map(|message| message.role.clone()),
            Some(Role::Assistant)
        );
        Ok(())
    }

    /// 超过旧 16 次硬截断后继续执行（1.4）：只要轮次预算有余量，
    /// 工具调用次数不构成停止条件（spec 场景：超 8 次继续）。
    #[test]
    fn keeps_running_past_sixteen_tool_calls_while_round_budget_remains()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let rounds: usize = 20;
        let responses = (0..rounds)
            .map(|index| {
                let is_last = index == rounds - 1;
                ModelResponse {
                    text: if is_last {
                        "done".to_owned()
                    } else {
                        String::new()
                    },
                    tool_calls: if is_last {
                        Vec::new()
                    } else {
                        vec![tool_call(&format!("call-{index}"), "probe_tool")]
                    },
                    usage: None,
                }
            })
            .collect();
        let registry = registry_with(responses, tool_calls.clone(), requests.clone())?;

        let budget = TaskBudget::new(None, Some(rounds as u64));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_task_budget(budget);
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("keep working".to_owned(), &mut journal)?;

        // 最后一轮不再带工具调用时，respond 正常收尾而非预算熔断。
        assert_eq!(tool_calls.load(Ordering::SeqCst), rounds - 1);
        assert_eq!(
            requests.lock().map(|items| items.len()).unwrap_or_default(),
            rounds
        );
        assert_ne!(answer, super::BUDGET_EXHAUSTED_MESSAGE);
        Ok(())
    }

    /// token 预算耗尽即停（1.4）：usage 累计超限后不再发起新模型请求。
    #[test]
    fn stops_when_token_budget_is_exhausted() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses: Vec<ModelResponse> = (0..3)
            .map(|index| ModelResponse {
                text: String::new(),
                tool_calls: vec![tool_call(&format!("call-{index}"), "probe_tool")],
                usage: Some(crate::TokenUsage {
                    input_tokens: 700,
                    output_tokens: 400,
                    ..Default::default()
                }),
            })
            .collect();
        let registry = registry_with(responses, tool_calls.clone(), requests.clone())?;

        // 预算 2000 token：两次回合耗 2200，第三次请求前即被拦住。
        let budget = TaskBudget::new(Some(2_000), None);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_task_budget(budget);
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("keep working".to_owned(), &mut journal)?;

        assert_eq!(answer, super::BUDGET_EXHAUSTED_MESSAGE);
        assert_eq!(
            requests.lock().map(|items| items.len()).unwrap_or_default(),
            2
        );
        Ok(())
    }

    // ===== 渐进披露（code-mode D5）=====

    fn catalog_tool_call(id: &str, name: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments: json!({"query": "probe"}),
            provider_metadata: None,
        }
    }

    /// 目录视图 agent：固定两条模型回合（先调 name 指定的工具，再收尾）。
    fn catalog_agent_fixture(
        requests: Arc<Mutex<Vec<ModelRequest>>>,
        tool_name: &'static str,
        extra_tools: usize,
    ) -> (Arc<PluginRegistry>, AllowAll) {
        let responses = vec![
            ModelResponse {
                text: String::new(),
                tool_calls: vec![catalog_tool_call("call-1", tool_name)],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ];
        let provider = MockProvider {
            responses: Mutex::new(responses.into()),
            requests,
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("registry ok");
        registry
            .register(ProbeTool(Arc::new(AtomicUsize::new(0))))
            .expect("registry ok");
        let mut registry = registry;
        for index in 0..extra_tools {
            registry
                .register(ProbeToolNamed {
                    name: Box::leak(format!("filler_{index}").into_boxed_str()),
                })
                .expect("registry ok");
        }
        let registry = Arc::new(registry);
        (registry, AllowAll)
    }

    /// 与 ProbeTool 同款但可自定义名称的填充工具（凑目录阈值用）。
    struct ProbeToolNamed {
        name: &'static str,
    }

    impl NativePlugin for ProbeToolNamed {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: self.name,
                permissions: &[PluginPermission::ReadWorkspace],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Tool(self)
        }
    }

    impl Tool for ProbeToolNamed {
        fn name(&self) -> &'static str {
            self.name
        }

        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name.to_owned(),
                description: format!("Filler tool {} for catalog threshold.", self.name),
                input_schema: json!({"type": "object"}),
            }
        }

        fn execute(&self, _: &Value, _: &ToolContext) -> Result<Value, ToolError> {
            Ok(json!({"ok": true}))
        }
    }

    #[test]
    fn below_threshold_sends_full_definitions() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = catalog_agent_fixture(requests.clone(), "probe_tool", 3);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_visible_tools(super::VisibleTools::CatalogWithSearch);
        let mut journal = MemoryJournal::default();

        agent.respond("go".to_owned(), &mut journal)?;

        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        // 低于阈值：全部工具完整定义直出（含 plugin_manager 定义，无目录虚拟工具）。
        let tools = &captured[0].tools;
        assert_eq!(tools.len(), 5);
        assert!(!tools.iter().any(|def| def.name == "tool_catalog"));
        assert!(!tools.iter().any(|def| def.name == "tool_search"));
        assert!(tools.iter().any(|def| def.name == "plugin_manager"));
        Ok(())
    }

    #[test]
    fn tool_allowlist_filters_special_tools_from_visible_definitions()
    -> Result<(), Box<dyn std::error::Error>> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _) = catalog_agent_fixture(requests, "probe_tool", 11);
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(crate::tools::codemode::CodeModeTool::new(
            crate::tools::codemode::CodeModeLimits::default(),
        ))?;
        let mut allowlist = vec!["probe_tool".to_owned()];
        allowlist.extend((0..11).map(|index| format!("filler_{index}")));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            std::env::temp_dir(),
            Arc::new(AllowAll),
        )
        .with_tool_allowlist(Some(allowlist))
        .with_visible_tools(super::VisibleTools::CatalogWithSearch);

        let tools = agent.visible_tool_definitions();

        assert!(
            tools
                .iter()
                .any(|definition| definition.name == "tool_catalog")
        );
        assert!(
            !tools
                .iter()
                .any(|definition| definition.name == "plugin_manager")
        );
        assert!(
            !tools
                .iter()
                .any(|definition| definition.name == "code_mode")
        );
        Ok(())
    }

    #[test]
    fn at_threshold_narrows_to_catalog_with_entries() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry_arc, _authorizer) = catalog_agent_fixture(requests.clone(), "probe_tool", 11);
        let mut registry =
            Arc::try_unwrap(registry_arc).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(crate::tools::codemode::CodeModeTool::new(
            crate::tools::codemode::CodeModeLimits::default(),
        ))?;
        let registry = Arc::new(registry);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_visible_tools(super::VisibleTools::CatalogWithSearch);
        let mut journal = MemoryJournal::default();

        agent.respond("go".to_owned(), &mut journal)?;

        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        // 达到阈值：只发 tool_catalog + tool_search + plugin_manager + code_mode。
        let tools = &captured[0].tools;
        let names: Vec<&str> = tools.iter().map(|def| def.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["tool_catalog", "tool_search", "plugin_manager", "code_mode"]
        );
        let catalog = tools
            .iter()
            .find(|def| def.name == "tool_catalog")
            .expect("catalog definition present");
        // 目录文本列出全部注册工具名。
        assert!(catalog.description.contains("probe_tool"));
        assert!(catalog.description.contains("filler_0"));
        Ok(())
    }

    #[test]
    fn all_mode_always_sends_full_definitions() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = catalog_agent_fixture(requests.clone(), "probe_tool", 11);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        agent.respond("go".to_owned(), &mut journal)?;

        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        // All 模式（默认 / code mode off）：工具多也全量直出（含 plugin_manager 定义）。
        assert_eq!(captured[0].tools.len(), 13);
        assert!(
            !captured[0]
                .tools
                .iter()
                .any(|def| def.name == "tool_catalog")
        );
        Ok(())
    }

    #[test]
    fn tool_search_returns_matching_definition() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = catalog_agent_fixture(requests.clone(), "tool_search", 11);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_visible_tools(super::VisibleTools::CatalogWithSearch);
        let mut journal = MemoryJournal::default();

        agent.respond("find write tool".to_owned(), &mut journal)?;

        // tool_search 调用返回命中工具的完整定义 JSON（含 input_schema）。
        let tool_message = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .expect("tool message present");
        let payload: Value = serde_json::from_str(&tool_message.content)?;
        let results = payload
            .as_array()
            .expect("search returns array")
            .iter()
            .find(|item| item["name"] == "probe_tool")
            .expect("probe_tool matched by name substring");
        assert!(results["input_schema"].is_object());
        Ok(())
    }

    #[test]
    fn tool_catalog_call_returns_catalog_json() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = catalog_agent_fixture(requests.clone(), "tool_catalog", 11);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_visible_tools(super::VisibleTools::CatalogWithSearch);
        let mut journal = MemoryJournal::default();

        agent.respond("list tools".to_owned(), &mut journal)?;

        let tool_message = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .expect("tool message present");
        let payload: Value = serde_json::from_str(&tool_message.content)?;
        let names = payload
            .as_array()
            .expect("catalog returns array")
            .iter()
            .filter_map(|item| item["name"].as_str())
            .collect::<Vec<_>>();
        assert!(names.contains(&"probe_tool"));
        assert!(!names.contains(&"tool_catalog"));
        Ok(())
    }

    /// plugin_manager 虚拟工具调用参数。
    fn plugin_manager_call(id: &str, action: &str, target: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: "plugin_manager".to_owned(),
            arguments: json!({"action": action, "plugin": target}),
            provider_metadata: None,
        }
    }

    #[test]
    fn plugin_manager_lists_disables_and_restores_tools() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = vec![
            ModelResponse {
                text: String::new(),
                tool_calls: vec![plugin_manager_call("call-1", "list", "")],
                usage: None,
            },
            ModelResponse {
                text: String::new(),
                tool_calls: vec![plugin_manager_call("call-2", "disable", "probe_tool")],
                usage: None,
            },
            ModelResponse {
                text: String::new(),
                tool_calls: vec![plugin_manager_call("call-3", "list", "")],
                usage: None,
            },
            ModelResponse {
                text: String::new(),
                tool_calls: vec![plugin_manager_call("call-4", "enable", "probe_tool")],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ];
        let provider = MockProvider {
            responses: Mutex::new(responses.into()),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("registry ok");
        registry
            .register(ProbeTool(Arc::new(AtomicUsize::new(0))))
            .expect("registry ok");
        let registry = Arc::new(registry);

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::clone(&registry),
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        agent.respond("manage plugins".to_owned(), &mut journal)?;

        let tool_messages = journal
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .collect::<Vec<_>>();
        assert_eq!(tool_messages.len(), 4);
        // list 1：probe_tool 在列且启用。
        let listed: Value = serde_json::from_str(&tool_messages[0].content)?;
        let entry = listed
            .as_array()
            .expect("list returns array")
            .iter()
            .find(|item| item["id"] == "probe_tool")
            .expect("probe_tool listed");
        assert_eq!(entry["enabled"], json!(true));
        assert_eq!(entry["kind"], json!("tool"));
        // list 2（disable 后）：probe_tool 仍在列但已停用（遮蔽而非删，ADR-0016 决策 7）。
        let listed_after: Value = serde_json::from_str(&tool_messages[2].content)?;
        let entry_after = listed_after
            .as_array()
            .expect("list returns array")
            .iter()
            .find(|item| item["id"] == "probe_tool")
            .expect("disabled plugin stays listed");
        assert_eq!(entry_after["enabled"], json!(false));
        // enable 返回单对象确认；恢复态由注册表直接验证（respond 已结束，工具面已还原）。
        let enable_result: Value = serde_json::from_str(&tool_messages[3].content)?;
        assert_eq!(enable_result, json!({"id": "probe_tool", "enabled": true}));
        assert!(registry.tool("probe_tool").is_some());
        Ok(())
    }

    #[test]
    fn plugin_manager_disable_unknown_plugin_reports_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = vec![
            ModelResponse {
                text: String::new(),
                tool_calls: vec![plugin_manager_call("call-1", "disable", "ghost")],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ];
        let provider = MockProvider {
            responses: Mutex::new(responses.into()),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("registry ok");

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();

        agent.respond("manage plugins".to_owned(), &mut journal)?;

        let tool_message = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .expect("tool message present");
        assert!(tool_message.content.contains("not registered"));
        Ok(())
    }

    #[test]
    fn plugin_manager_is_denied_below_command_execution_tier()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = vec![
            ModelResponse {
                text: String::new(),
                tool_calls: vec![plugin_manager_call("call-1", "disable", "probe_tool")],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ];
        let provider = MockProvider {
            responses: Mutex::new(responses.into()),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("registry ok");
        registry
            .register(ProbeTool(Arc::new(AtomicUsize::new(0))))
            .expect("registry ok");
        let registry = Arc::new(registry);
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::clone(&registry),
            &workspace.0,
            Arc::new(ApplicationAuthorizer::new(PermissionTier::ReadOnly)),
        );
        let mut journal = MemoryJournal::default();

        agent.respond("manage plugins".to_owned(), &mut journal)?;

        let tool_message = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .expect("tool message present");
        assert!(tool_message.content.contains("denied"));
        // 只读档下停用请求不生效：工具面不变。
        assert!(registry.tool("probe_tool").is_some());
        Ok(())
    }

    /// P1-2 返工端到端：拦截器 Ask + 无网关时 plugin_manager 停用必须被拒
    /// （拦截缝覆盖虚拟工具），禁用不得生效；换批准网关后同一请求放行。
    /// 同时验证拒绝路径发审计事件（source=approval_interceptor，与 tools.rs 同口径）。
    #[test]
    fn plugin_manager_disable_requires_interceptor_approval()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome, PromptRequest,
        };
        use crate::tools::PermissionTier as CoreTier;

        struct AskOnce;
        impl ApprovalInterceptor for AskOnce {
            fn decide(&self, _: &ToolAction, _: CoreTier) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }
        struct ApproveGate(bool);
        impl ApprovalGateway for ApproveGate {
            fn prompt(&self, _: PromptRequest) -> PromptOutcome {
                if self.0 {
                    PromptOutcome::Approved
                } else {
                    PromptOutcome::Declined
                }
            }
        }

        let run = |gateway: Option<Arc<dyn ApprovalGateway>>,
                   bus: Option<Arc<crate::events::EventBus>>|
         -> bool {
            let workspace = TempWorkspace::new().expect("workspace");
            let responses = vec![
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![plugin_manager_call("call-1", "disable", "probe_tool")],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ];
            let provider = MockProvider {
                responses: Mutex::new(responses.into()),
                requests: Arc::new(Mutex::new(Vec::new())),
            };
            let mut registry = PluginRegistry::default();
            registry.register(provider).expect("registry ok");
            registry
                .register(ProbeTool(Arc::new(AtomicUsize::new(0))))
                .expect("registry ok");
            let registry = Arc::new(registry);
            let interceptor: Arc<dyn ApprovalInterceptor> = Arc::new(AskOnce);
            let builder = AgentLoop::new(
                "provider.test",
                "test-model",
                Arc::clone(&registry),
                &workspace.0,
                Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution)),
            )
            .with_approval_opt(Some(interceptor), gateway)
            .with_event_bus(match bus {
                Some(bus) => bus,
                None => std::sync::Arc::new(crate::events::EventBus::new()),
            });
            let mut journal = MemoryJournal::default();
            builder
                .respond("manage plugins".to_owned(), &mut journal)
                .expect("respond ok");
            registry.tool("probe_tool").is_none()
        };

        // 无网关（headless）→ fail closed 拒绝，插件保持启用。
        assert!(!run(None, None), "headless ask must not disable plugin");
        // 拒绝网关 → 同样不生效（审计断言在下方捕获块内跑同场景）。
        assert!(
            !run(Some(Arc::new(ApproveGate(false))), None),
            "declined prompt must not disable plugin"
        );
        // 拒绝路径审计（两缝同口径）：拒绝场景经带捕获总线的 run 验证
        // source=approval_interceptor 的 denied 事件真实发出。
        {
            use crate::events::{EventBus, EventSubscriber, LifecycleEvent};
            struct DenialCapture(Arc<Mutex<Vec<(String, String)>>>);
            impl EventSubscriber for DenialCapture {
                fn on_event(&self, event: &LifecycleEvent) {
                    self.0.lock().expect("capture lock").push((
                        event.decision.unwrap_or_default().to_owned(),
                        event.decision_source.unwrap_or_default().to_owned(),
                    ));
                }
            }
            let rows = Arc::new(Mutex::new(Vec::new()));
            let mut bus = EventBus::new();
            bus.subscribe(Box::new(DenialCapture(rows.clone())));
            assert!(!run(
                Some(Arc::new(ApproveGate(false))),
                Some(Arc::new(bus))
            ));
            let rows = rows.lock().expect("rows lock").clone();
            assert!(
                rows.contains(&("denied".to_owned(), "approval_interceptor".to_owned())),
                "plugin seam denial must be audited, got {rows:?}"
            );
        }
        // 批准网关 → 停用生效。
        assert!(
            run(Some(Arc::new(ApproveGate(true))), None),
            "approved prompt must disable plugin"
        );
        Ok(())
    }

    // ---- 文件触达收集（file-pair-rollback D1）：红测试先行 ----

    fn file_tool_call(id: &str, name: &str, arguments: Value) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: name.to_owned(),
            arguments,
            provider_metadata: None,
        }
    }

    struct FileTouchesProvider {
        responses: Mutex<VecDeque<ModelResponse>>,
    }

    impl NativePlugin for FileTouchesProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.test",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for FileTouchesProvider {
        fn vendor(&self) -> &VendorId {
            static VENDOR: std::sync::OnceLock<VendorId> = std::sync::OnceLock::new();
            VENDOR.get_or_init(|| VendorId::from_static("openai"))
        }

        fn protocol(&self) -> ProtocolId {
            ProtocolId::OpenAiChat
        }

        fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            self.responses
                .lock()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Transport, None))?
                .pop_front()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    fn touches_registry(
        responses: VecDeque<ModelResponse>,
    ) -> Result<(Arc<PluginRegistry>, Arc<FileTouchesProvider>), Box<dyn std::error::Error>> {
        let provider = Arc::new(FileTouchesProvider {
            responses: Mutex::new(responses),
        });
        let mut registry = PluginRegistry::default();
        registry.register(provider.clone())?;
        registry.register(crate::tools::WriteFileTool)?;
        registry.register(crate::tools::EditFileTool)?;
        registry.register(crate::tools::DeleteFileTool)?;
        registry.register(crate::tools::RestoreFileTool)?;
        Ok((Arc::new(registry), provider))
    }

    fn touches_agent(
        registry: Arc<PluginRegistry>,
        workspace: &std::path::Path,
        touches: Arc<Mutex<Vec<crate::tools::FileTouch>>>,
        authorizer: Arc<ApplicationAuthorizer>,
    ) -> AgentLoop {
        AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            workspace,
            authorizer,
        )
        .with_file_touches(Some(touches))
    }

    #[test]
    fn file_touches_capture_write_edit_delete_restore() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let responses = Mutex::new(VecDeque::from(vec![
            // 改一个已存在的文件。
            ModelResponse {
                text: String::new(),
                tool_calls: vec![file_tool_call(
                    "call-edit",
                    "edit_file",
                    // 锚点编辑（edit_file 用 line/sha256/replacement）：散列回填见下。
                    json!({"path": "a.txt", "line": 1, "sha256": "__hash__", "replacement": "v2"}),
                )],
                usage: None,
            },
            // 新建一个文件。
            ModelResponse {
                text: String::new(),
                tool_calls: vec![file_tool_call(
                    "call-write",
                    "write_file",
                    json!({"path": "b.txt", "content": "fresh"}),
                )],
                usage: None,
            },
            // 删掉 b.txt 进回收站。
            ModelResponse {
                text: String::new(),
                tool_calls: vec![file_tool_call(
                    "call-delete",
                    "delete_file",
                    json!({"path": "b.txt"}),
                )],
                usage: None,
            },
            // 从回收站恢复 b.txt（entry 回填见下）。
            ModelResponse {
                text: String::new(),
                tool_calls: vec![file_tool_call(
                    "call-restore",
                    "restore_file",
                    json!({"entry": "__entry__"}),
                )],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ]));

        // 先造出 a.txt（v1）与 b.txt 的回收站条目：直接用工具在回合外准备。
        std::fs::write(workspace.0.join("a.txt"), "v1")?;
        let _authorizer = ApplicationAuthorizer::new(PermissionTier::CommandExecution);
        let context = ToolContext::new(&workspace.0, Arc::new(AllowAll))?;
        crate::tools::WriteFileTool.execute(&json!({"path": "b.txt", "content": "x"}), &context)?;
        let deleted = crate::tools::DeleteFileTool.execute(&json!({"path": "b.txt"}), &context)?;
        let entry = deleted["entry_id"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("delete returned no entry_id"))?
            .to_owned();

        // 回填真实 entry id 与第 1 行散列到对应调用的参数里。
        let line_hash = {
            let bytes = std::fs::read(workspace.0.join("a.txt"))?;
            let text =
                String::from_utf8(bytes).map_err(|_| std::io::Error::other("a.txt not utf-8"))?;
            let first = text.split('\n').next().unwrap_or_default();
            let first = first.strip_suffix('\r').unwrap_or(first);
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(first.as_bytes());
            digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let filled = responses
            .lock()
            .map_err(|_| std::io::Error::other("responses poisoned"))?
            .clone()
            .into_iter()
            .map(|mut response| {
                for call in &mut response.tool_calls {
                    if call.arguments.get("entry").and_then(Value::as_str) == Some("__entry__") {
                        call.arguments = json!({"entry": entry});
                    }
                    if call.arguments.get("sha256").and_then(Value::as_str) == Some("__hash__") {
                        call.arguments["sha256"] = json!(line_hash);
                    }
                }
                response
            })
            .collect::<VecDeque<_>>();
        let (registry, _provider) = touches_registry(filled)?;
        let touches = Arc::new(Mutex::new(Vec::new()));
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let agent = touches_agent(registry, &workspace.0, Arc::clone(&touches), authorizer);

        let mut journal = MemoryJournal::default();
        agent.respond("touch files".to_owned(), &mut journal)?;

        let rows = touches
            .lock()
            .map_err(|_| std::io::Error::other("touches poisoned"))?
            .clone();
        let find = |action: &str, path: &str| {
            rows.iter()
                .find(|touch| {
                    touch.action == action
                        && touch
                            .path
                            .to_string_lossy()
                            .replace('\\', "/")
                            .ends_with(path)
                })
                .ok_or_else(|| {
                    std::io::Error::other(format!("missing touch {action} {path}: {rows:?}"))
                })
        };
        let edit = find("edit", "a.txt")?;
        assert_eq!(edit.prior.as_deref(), Some(b"v1".as_slice()));
        assert!(!edit.oversize);
        let write = find("write", "b.txt")?;
        assert!(write.prior.is_none(), "new file has no prior content");
        let delete = find("delete", "b.txt")?;
        // 回合内 delete 生成的是新条目 id（与回合外准备用的不同进程内序号），
        // 断言存在即可；恢复动作自身已验证条目可解析。
        assert!(
            delete
                .recycle_entry
                .as_deref()
                .is_some_and(|id| !id.is_empty())
        );
        let restore = find("restore", "b.txt")?;
        assert!(restore.recycle_entry.is_none());
        Ok(())
    }

    #[test]
    fn failed_tool_call_records_no_touch() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let (registry, _provider) = touches_registry(VecDeque::from(vec![
            ModelResponse {
                text: String::new(),
                // 删不存在的文件：工具失败，不得产生触达。
                tool_calls: vec![file_tool_call(
                    "call-del-missing",
                    "delete_file",
                    json!({"path": "ghost.txt"}),
                )],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ]))?;
        let touches = Arc::new(Mutex::new(Vec::new()));
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let agent = touches_agent(registry, &workspace.0, Arc::clone(&touches), authorizer);

        let mut journal = MemoryJournal::default();
        agent.respond("try delete".to_owned(), &mut journal)?;
        let rows = touches
            .lock()
            .map_err(|_| std::io::Error::other("touches poisoned"))?;
        assert!(rows.is_empty(), "failed calls must not record touches");
        Ok(())
    }

    // ---- 守护层集成（context-guard-tier 2.1）----

    /// 闸门挂起且估算超守护线 → 守护占位覆盖层落盘、视图缩短、原文可检索。
    #[test]
    fn guard_tier_evicts_when_gate_suspends_and_view_exceeds_trigger()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered under guard".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        // 注册可用执行器：守护触发不是「无执行器」歧义路径，而是闸门挂起（D5）。
        registry.register(SummarizingExecutor)?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1000)
        // 折叠量门槛远超视图：摘要路必挂起（FoldVolumeTooSmall），
        // 守护层接管（D5：摘要路优先，守护路只补位）。
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 0.6,
            min_fold_tokens: 100_000,
            protect_recent_turns: 0,
        });
        let mut journal = MemoryJournal::default();
        for index in 0..12 {
            journal.append_message(&Message {
                role: if index % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                },
                content: "x".repeat(2_000),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            })?;
        }

        let answer = agent.respond("continue".to_owned(), &mut journal)?;
        assert_eq!(answer, "answered under guard");

        // 占位覆盖层落盘（普通覆盖层语义），原文保留在会话记录中。
        let overlays = journal.load_context()?.overlays;
        assert_eq!(overlays.len(), 1, "guard eviction must persist one overlay");
        assert!(overlays[0].summary.contains("context_search"));
        assert!(overlays[0].summary.contains("context_decompress"));

        // 视图缩短：最老内容被占位替换；原文与最新提问仍可达。
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        assert!(
            !sent
                .iter()
                .any(|message| message.content == "x".repeat(2_000))
        );
        assert!(
            sent.iter()
                .any(|message| message.content.contains("context_search")),
            "sent view must contain the guard placeholder"
        );
        assert!(sent.iter().any(|message| message.content == "continue"));
        // 会话原始记录一条不少（Article 4：守护只写覆盖层，不删原文）。
        // 12 条种子 + user 提问 + assistant 回复；journal 非空不追加系统提示。
        assert_eq!(journal.load_messages()?.len(), 14);
        Ok(())
    }

    /// 熔断开且超守护线 → 守护层接管（D6：熔断语义三态修订）。
    /// 大提示词让每轮视图都超窗口：第 2-4 轮各调一次失败执行器（计数 3 →
    /// 熔断），第 5 轮熔断生效、摘要不再被调，视图超守护线由守护移出。
    #[test]
    fn guard_tier_takes_over_when_summary_circuit_opens() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![
                ModelResponse {
                    text: "round 1".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 2".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 3".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 4".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                ModelResponse {
                    text: "round 5 under guard".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        let calls = Arc::new(AtomicUsize::new(0));
        registry.register(CountingFailingExecutor {
            calls: Arc::clone(&calls),
        })?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(400)
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 1,
            protect_recent_turns: 0,
        });
        let mut journal = MemoryJournal::default();
        let big_prompt = "x".repeat(2_000);

        // 第 1 轮：视图 = 系统 + 提示，不足 3 条消息不触发压缩。
        assert_eq!(agent.respond(big_prompt.clone(), &mut journal)?, "round 1");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        // 第 2-4 轮：视图超窗口 → 每轮调一次失败执行器；守护移出防超窗。
        assert_eq!(agent.respond(big_prompt.clone(), &mut journal)?, "round 2");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(agent.respond(big_prompt.clone(), &mut journal)?, "round 3");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(agent.respond(big_prompt.clone(), &mut journal)?, "round 4");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "circuit opens after 3 tries"
        );
        // 第 5 轮：熔断生效不再调执行器；视图超守护线 → 守护接管，回合不失败。
        let answer = agent.respond(big_prompt.clone(), &mut journal)?;
        assert_eq!(answer, "round 5 under guard");
        assert_eq!(calls.load(Ordering::SeqCst), 3, "circuit stays open");

        let overlays = journal.load_context()?.overlays;
        assert!(
            !overlays.is_empty(),
            "guard takeover must persist eviction overlays"
        );
        assert!(
            overlays
                .iter()
                .any(|overlay| overlay.summary.contains("context_search")),
            "eviction placeholder must direct retrieval"
        );
        Ok(())
    }

    /// 无可移内容仍超线 → 类型化错误终止本轮，provider 请求不发出。
    #[test]
    fn guard_tier_fails_explicitly_when_eviction_is_exhausted()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "never reached".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(SummarizingExecutor)?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(500)
        .with_fold_gate_config(crate::compression::FoldGateConfig {
            effective_window_ratio: 0.6,
            min_fold_tokens: 100_000,
            protect_recent_turns: 100,
        });
        let mut journal = MemoryJournal::default();
        // 工具轮次形态（assistant 带 tool_calls + tool 结果）：保护区把全部
        // 已完结轮次划入保护，可移单元为空 → NothingEvictable → 显式报错。
        journal.append_message(&Message {
            role: Role::User,
            content: "anchor task".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        })?;
        for turn in 0..3 {
            journal.append_message(&Message {
                role: Role::Assistant,
                content: "x".repeat(2_000),
                tool_calls: vec![tool_call(&format!("t{turn}"), "read_file")],
                tool_call_id: None,
                attachments: Vec::new(),
            })?;
            journal.append_message(&Message {
                role: Role::Tool,
                content: "x".repeat(2_000),
                tool_calls: Vec::new(),
                tool_call_id: Some(format!("t{turn}")),
                attachments: Vec::new(),
            })?;
        }

        let result = agent.respond("continue".to_owned(), &mut journal);
        let Err(error) = result else {
            panic!("oversized un-evictable view must fail the turn")
        };
        let crate::agent::AgentError::ContextOverflow {
            estimated_tokens,
            guard_trigger_limit,
        } = &error
        else {
            panic!("expected ContextOverflow, got {error:?}")
        };
        assert!(*estimated_tokens > *guard_trigger_limit);
        // provider 请求不发出。
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert!(captured.is_empty());
        Ok(())
    }

    /// 未配置 context_token_limit → 守护层不运行，视图原样发送。
    #[test]
    fn guard_tier_is_inert_without_a_configured_token_limit()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = registry_with(
            vec![ModelResponse {
                text: "answered raw".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            }],
            tool_calls,
            requests.clone(),
        )?;
        let mut registry =
            Arc::try_unwrap(registry).map_err(|_| std::io::Error::other("registry shared"))?;
        registry.register(SummarizingExecutor)?;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();
        for index in 0..12 {
            journal.append_message(&Message {
                role: if index % 2 == 0 {
                    Role::User
                } else {
                    Role::Assistant
                },
                content: "x".repeat(64),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            })?;
        }

        let answer = agent.respond("continue".to_owned(), &mut journal)?;
        assert_eq!(answer, "answered raw");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        assert!(sent.iter().any(|message| message.content == "x".repeat(64)));
        assert_eq!(journal.load_context()?.overlays.len(), 0);
        Ok(())
    }

    #[test]
    fn every_successful_provider_call_emits_its_own_usage_summary()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_owned(),
                        name: "probe_tool".to_owned(),
                        arguments: json!({"value": "seen"}),
                        provider_metadata: None,
                    }],
                    usage: Some(crate::TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        ..Default::default()
                    }),
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: Some(crate::TokenUsage {
                        input_tokens: 20,
                        output_tokens: 7,
                        ..Default::default()
                    }),
                },
            ])),
            requests: requests.clone(),
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(ProbeTool(Arc::new(AtomicUsize::new(0))))?;
        let observed = Arc::new(Mutex::new(Vec::new()));
        struct Capture(Arc<Mutex<Vec<Value>>>);
        impl crate::events::EventSubscriber for Capture {
            fn on_event(&self, event: &crate::events::LifecycleEvent) {
                if let Ok(mut rows) = self.0.lock() {
                    rows.push(event.to_json());
                }
            }
        }
        let mut bus = crate::events::EventBus::new();
        bus.subscribe(Box::new(Capture(observed.clone())));
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_event_bus(Arc::new(bus));
        let mut journal = MemoryJournal::default();
        assert_eq!(agent.respond("inspect".to_owned(), &mut journal)?, "done");
        let rows = observed
            .lock()
            .map_err(|_| std::io::Error::other("capture lock poisoned"))?;
        let summaries: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "provider_completed")
            .filter_map(|row| row.get("usage_summary"))
            .collect();
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0]["total_tokens"], 15);
        assert_eq!(summaries[1]["total_tokens"], 27);

        // 失败调用不新增任何 provider_completed 事件。
        let before = rows
            .iter()
            .filter(|row| row["event"] == "provider_completed")
            .count();
        drop(rows);
        let failing = MockProvider {
            responses: Mutex::new(VecDeque::new()),
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let mut registry = PluginRegistry::default();
        registry.register(failing)?;
        let failing_agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_event_bus(Arc::new(crate::events::EventBus::new()));
        assert!(
            failing_agent
                .respond("inspect".to_owned(), &mut MemoryJournal::default())
                .is_err()
        );
        assert_eq!(
            observed
                .lock()
                .map_err(|_| std::io::Error::other("capture lock poisoned"))?
                .iter()
                .filter(|row| row["event"] == "provider_completed")
                .count(),
            before
        );
        Ok(())
    }

    struct CountingQuestionGateway {
        calls: Arc<AtomicUsize>,
    }

    impl crate::user_question::UserQuestionGateway for CountingQuestionGateway {
        fn policy(&self) -> crate::user_question::UserQuestionPolicy {
            crate::user_question::UserQuestionPolicy::default()
        }

        fn ask(
            &self,
            _: &str,
            request: crate::user_question::UserQuestionRequest,
        ) -> crate::user_question::UserQuestionOutcome {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let answers = request
                .questions
                .iter()
                .map(|_| crate::user_question::UserQuestionAnswer {
                    selected: vec!["a".to_owned()],
                    other: None,
                })
                .collect();
            crate::user_question::UserQuestionOutcome::Answered { answers }
        }
    }

    fn question_agent_fixture(
        requests: Arc<Mutex<Vec<ModelRequest>>>,
        call: ToolCall,
        extra_tools: usize,
    ) -> Arc<PluginRegistry> {
        let provider = MockProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![call],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ])),
            requests,
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider).expect("provider registered");
        registry
            .register(crate::tools::AskUserQuestionTool)
            .expect("question tool registered");
        registry
            .register(ProbeTool(Arc::new(AtomicUsize::new(0))))
            .expect("probe registered");
        for index in 0..extra_tools {
            registry
                .register(ProbeToolNamed {
                    name: Box::leak(format!("question_filler_{index}").into_boxed_str()),
                })
                .expect("filler registered");
        }
        Arc::new(registry)
    }

    #[test]
    fn interaction_tool_visible_only_with_gateway_and_searchable()
    -> Result<(), Box<dyn std::error::Error>> {
        // 有网关 + 目录模式：搜索结果包含交互工具。
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = question_agent_fixture(
            requests.clone(),
            ToolCall {
                id: "search-1".to_owned(),
                name: "tool_search".to_owned(),
                arguments: json!({"query": "ask_user_question"}),
                provider_metadata: None,
            },
            11,
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let gateway: Arc<dyn crate::user_question::UserQuestionGateway> =
            Arc::new(CountingQuestionGateway {
                calls: Arc::clone(&calls),
            });
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_visible_tools(super::VisibleTools::CatalogWithSearch)
        .with_question_gateway_opt(Some(gateway));
        let mut journal = MemoryJournal::default();
        assert_eq!(agent.respond("go".to_owned(), &mut journal)?, "done");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert!(
            captured[0]
                .tools
                .iter()
                .any(|definition| definition.name == "tool_search")
        );
        let search_reply = journal
            .messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("search-1"))
            .ok_or_else(|| std::io::Error::other("missing search reply"))?;
        let definitions: Value = serde_json::from_str(&search_reply.content)?;
        assert!(definitions.as_array().is_some_and(|definitions| {
            definitions
                .iter()
                .any(|definition| definition["name"] == "ask_user_question")
        }));
        Ok(())
    }

    #[test]
    fn interaction_tool_hidden_without_gateway_and_direct_call_is_typed_error()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = question_agent_fixture(
            requests.clone(),
            ToolCall {
                id: "ask-1".to_owned(),
                name: "ask_user_question".to_owned(),
                arguments: json!({"questions":[{"question":"Pick one","options":[{"id":"a","label":"A"}]}]}),
                provider_metadata: None,
            },
            0,
        );
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        );
        let mut journal = MemoryJournal::default();
        assert_eq!(agent.respond("go".to_owned(), &mut journal)?, "done");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        assert!(
            !captured[0]
                .tools
                .iter()
                .any(|definition| definition.name == "ask_user_question")
        );
        let reply = journal
            .messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("ask-1"))
            .ok_or_else(|| std::io::Error::other("missing ask reply"))?;
        let payload: Value = serde_json::from_str(&reply.content)?;
        assert_eq!(payload["code"], "interactive_input_unavailable");
        assert!(
            payload["error"]
                .as_str()
                .is_some_and(|error| !error.is_empty())
        );
        Ok(())
    }

    #[test]
    fn pre_tool_use_veto_blocks_question_before_gateway() -> Result<(), Box<dyn std::error::Error>>
    {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let registry = question_agent_fixture(
            requests,
            ToolCall {
                id: "ask-1".to_owned(),
                name: "ask_user_question".to_owned(),
                arguments: json!({"questions":[{"question":"Pick one","options":[{"id":"a","label":"A"}]}]}),
                provider_metadata: None,
            },
            0,
        );
        let script = workspace.0.join("deny-question.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 2\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
        }
        let hooks_config = crate::hooks::load_hooks_config_for_test(&format!(
            r#"[{{"on":"pre_tool_use","match":"ask_user_question","command":["{}"]}}]"#,
            script.display()
        ));
        let mut bus = crate::events::EventBus::new();
        crate::hooks::attach_hooks(
            &mut bus,
            crate::hooks::HookSubscriber::new(
                hooks_config,
                crate::tools::PermissionTier::CommandExecution,
            ),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let gateway: Arc<dyn crate::user_question::UserQuestionGateway> =
            Arc::new(CountingQuestionGateway {
                calls: Arc::clone(&calls),
            });
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            registry,
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_event_bus(Arc::new(bus))
        .with_question_gateway_opt(Some(gateway));
        let mut journal = MemoryJournal::default();
        assert_eq!(agent.respond("go".to_owned(), &mut journal)?, "done");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let reply = journal
            .messages
            .iter()
            .find(|message| message.tool_call_id.as_deref() == Some("ask-1"))
            .ok_or_else(|| std::io::Error::other("missing veto reply"))?;
        assert!(reply.content.contains("Blocked by pre_tool_use hook"));
        Ok(())
    }
}
