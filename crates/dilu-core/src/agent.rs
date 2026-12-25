use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::compression::{
    ContextRestoration, ContextSnapshot, SummaryFallback, SummaryInput, SummaryOverlay,
    TokenCounter, ToolResultOffloader, Utf8ByteTokenUpperBound, apply_summary_overlays,
};
use crate::plugins::PluginRegistry;
use crate::tools::file::FileTouchPrior;
use crate::tools::{
    BackgroundTaskTable, ContextControl, OverlayUpdate, ToolAction, ToolAuthorizer, ToolContext,
};
use crate::{Message, ModelRequest, ProviderError, Role};

#[allow(dead_code)] // 保留：外部 crate 曾引用的公共常量，删除会破坏兼容
pub const MAX_TOOL_CALLS_PER_TURN: usize = 16;

const SYSTEM_PROMPT: &str = "You are a coding agent working in the selected workspace. Use the available tools to inspect and change files. Follow tool permissions. Do not claim an action succeeded unless its tool result confirms it.";
const BUDGET_EXHAUSTED_MESSAGE: &str =
    "The task budget is exhausted. Stop here and report the completed work.";

/// 任务预算（built-in-subagent-roles 1.4 / design D6）：按 token 与模型轮次熔断，
/// 不按工具次数截断。父任务建一份，子代理共享同一 Arc（消耗计入同一预算）；
/// 显式子预算 = fork 出更小的独立预算，剩余部分结算时归还父预算。
#[derive(Debug, Default)]
pub struct TaskBudget {
    inner: Mutex<TaskBudgetInner>,
}

#[derive(Debug, Default)]
struct TaskBudgetInner {
    /// 剩余 token 上限；None = 本层不限（跟随父链向上查找）。
    remaining_tokens: Option<u64>,
    /// 剩余模型轮次上限；None = 本层不限。
    remaining_rounds: Option<u64>,
    /// 显式 fork 的子预算基数：结算时把未用部分归还父预算。
    forked_base: Option<ForkedBase>,
}

#[derive(Debug)]
struct ForkedBase {
    parent: Arc<TaskBudget>,
    tokens: u64,
    rounds: u64,
}

impl TaskBudget {
    /// 主任务预算：None 字段 = 不限该项（只按另一项熔断）。
    pub fn new(max_tokens: Option<u64>, max_rounds: Option<u64>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(TaskBudgetInner {
                remaining_tokens: max_tokens,
                remaining_rounds: max_rounds,
                forked_base: None,
            }),
        })
    }

    /// 从父预算 fork 显式子预算：预扣父预算对应额度（父额度不足按剩余全额扣），
    /// 子预算耗尽或委托结束时由 settle_fork 把未用部分归还父预算。
    pub fn fork(parent: &Arc<Self>, max_tokens: Option<u64>, max_rounds: Option<u64>) -> Arc<Self> {
        let mut parent_inner = parent
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let take =
            |parent_remaining: &mut Option<u64>, requested: Option<u64>| -> (Option<u64>, u64) {
                match (parent_remaining, requested) {
                    // 父不限：子预算按请求数发放，基数记 0（无预扣）。
                    (None, requested) => (requested, 0),
                    // 父有限且子不限：子预扣父全部剩余。
                    (Some(parent_value), None) => {
                        let taken = *parent_value;
                        *parent_value = 0;
                        (Some(taken), taken)
                    }
                    // 双方有限：预扣 min(请求, 父剩余)。
                    (Some(parent_value), Some(requested_value)) => {
                        let taken = requested_value.min(*parent_value);
                        *parent_value -= taken;
                        (Some(taken), taken)
                    }
                }
            };
        let (child_tokens, base_tokens) = take(&mut parent_inner.remaining_tokens, max_tokens);
        let (child_rounds, base_rounds) = take(&mut parent_inner.remaining_rounds, max_rounds);
        Arc::new(Self {
            inner: Mutex::new(TaskBudgetInner {
                remaining_tokens: child_tokens,
                remaining_rounds: child_rounds,
                forked_base: Some(ForkedBase {
                    parent: Arc::clone(parent),
                    tokens: base_tokens,
                    rounds: base_rounds,
                }),
            }),
        })
    }

    /// 回合预算检查：任一项耗尽即 Some（调用方停止后续模型与工具执行）。
    pub fn exhausted(&self) -> bool {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.remaining_tokens == Some(0) || inner.remaining_rounds == Some(0)
    }

    /// 记账一次模型回合的消耗（usage 缺失按 0 token 计，只扣轮次）。
    pub fn record_round(&self, usage: Option<crate::TokenUsage>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(remaining) = inner.remaining_rounds.as_mut() {
            *remaining = remaining.saturating_sub(1);
        }
        if let Some(usage) = usage {
            let used = usage.input_tokens.saturating_add(usage.output_tokens);
            if let Some(remaining) = inner.remaining_tokens.as_mut() {
                *remaining = remaining.saturating_sub(used);
            }
        }
    }

    /// 委托结束结算：fork 子预算未用部分归还父预算（只归还，不追加）。
    /// 测试读取剩余额用 `remaining()`（inner 私有）。
    pub fn remaining(&self) -> (Option<u64>, Option<u64>) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (inner.remaining_tokens, inner.remaining_rounds)
    }

    pub fn settle_fork(&self) {
        let base = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            inner.forked_base.take()
        };
        let Some(base) = base else { return };
        let (return_tokens, return_rounds) = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let tokens = match inner.remaining_tokens {
                Some(remaining) => remaining.min(base.tokens),
                None => base.tokens,
            };
            let rounds = match inner.remaining_rounds {
                Some(remaining) => remaining.min(base.rounds),
                None => base.rounds,
            };
            (tokens, rounds)
        };
        let mut parent_inner = base
            .parent
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(parent_remaining) = parent_inner.remaining_tokens.as_mut() {
            *parent_remaining = parent_remaining.saturating_add(return_tokens);
        }
        if let Some(parent_remaining) = parent_inner.remaining_rounds.as_mut() {
            *parent_remaining = parent_remaining.saturating_add(return_rounds);
        }
        drop(parent_inner);
        // 归还后子预算基数清零，防重复结算。
        if let Some(inner) = self.inner.lock().ok().as_mut() {
            inner.forked_base = None;
        }
    }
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
const INTERRUPTED_NOTICE: &str =
    "The turn was interrupted by the user. Pending tool calls were not run.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AgentError {
    Provider,
    Session,
}

impl fmt::Display for AgentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider => formatter.write_str("provider request failed"),
            Self::Session => formatter.write_str("session could not be read or written"),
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
    context_token_limit: Option<u32>,
    background_tasks: Option<BackgroundTaskTable>,
    interrupt_flag: Option<InterruptFlag>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<crate::syntax::SyntaxValidator>>,
    symbol_enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    sandbox: Option<Arc<dyn crate::tools::SandboxSpawn>>,
    project_instructions: Option<String>,
    skill_index: Option<String>,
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
    pending_injections: Option<Arc<Mutex<std::collections::VecDeque<String>>>>,
    /// Provider 可见工具面（code-mode 渐进披露；默认全量）。
    visible_tools: VisibleTools,
    /// 审批拦截器（approval-engine）：Some 时执行类动作经其收紧；None = 缝关闭。
    /// Arc 而非 &dyn：后台委托线程要 clone 缝进子代理（built-in-subagent-roles P0-1）。
    approval_interceptor: Option<Arc<dyn crate::approval::ApprovalInterceptor>>,
    /// Ask 升级的用户询问网关；None = Ask 直接拒绝（fail closed）。
    approval_gateway: Option<Arc<dyn crate::approval::ApprovalGateway>>,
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
            context_token_limit: None,
            background_tasks: None,
            interrupt_flag: None,
            context_control: None,
            syntax_validator: None,
            symbol_enhancer: None,
            sandbox: None,
            project_instructions: None,
            skill_index: None,
            memory_index: None,
            tool_call_limit: None,
            task_budget: None,
            delegation_depth: 0,
            event_bus: Arc::new(crate::events::EventBus::new()),
            pending_injections: None,
            visible_tools: VisibleTools::All,
            tool_allowlist: None,
            approval_interceptor: None,
            approval_gateway: None,
            approval_cache: None,
            file_touches: None,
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

    /// 接共享授权缓存代：plugin_manager 停用插件时据此失效进程内批准。
    pub fn with_approval_cache(mut self, cache: Arc<crate::approval::ApprovalCacheState>) -> Self {
        self.approval_cache = Some(cache);
        self
    }

    /// 插件管理缝的拒绝审计补记（与 tools.rs 同口径）：source=approval_interceptor；
    /// ManagePlugins 无目标路径，target_digest = None。
    fn emit_approval_denial(&self, action_name: &'static str) {
        self.event_bus
            .emit(&crate::events::LifecycleEvent::authorization_decision(
                action_name,
                None,
                "denied",
                "approval_interceptor",
            ));
    }

    /// 挂运行中注入队列（时机插入；None = 不支持，行为与无句柄一致）。
    pub fn with_pending_injection(
        mut self,
        queue: Arc<Mutex<std::collections::VecDeque<String>>>,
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
        // plugin_manager 与 tool_catalog/tool_search 同型：AgentLoop 层虚拟工具，
        // 不进注册表，但定义必须进 provider 工具面（ADR-0016 决策 3）。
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
        let code_mode_definition = self
            .registry
            .tool("code_mode")
            .map(|tool| tool.definition());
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

    /// 显式设定上下文 token 上限；超过即触发回退摘要（None 表示不启用）。
    /// 厂商 context_window 元数据目前全是默认值，不可靠，因此只在调用方
    /// 显式给出阈值时才压缩。
    pub fn with_context_token_limit(mut self, limit: u32) -> Self {
        self.context_token_limit = Some(limit);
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

    pub fn respond(
        &self,
        prompt: String,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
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
                tool_calls: Vec::new(),
                tool_call_id: None,
            };
            journal.append_message(&system)?;
        }

        let user = Message {
            role: Role::User,
            content: prompt,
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
            return self.finish_interrupted(Vec::new(), journal);
        }

        loop {
            // 模型请求前的自然边界：打断即收尾，不再发请求。
            if self.interrupted() {
                return self.finish_interrupted(Vec::new(), journal);
            }
            // 任务预算熔断（1.4）：token/轮次耗尽即停，不再发起模型请求；
            // 工具次数只统计，不构成独立停止条件（design D6）。
            if self
                .task_budget
                .as_ref()
                .is_some_and(|budget| budget.exhausted())
            {
                let final_message = Message {
                    role: Role::Assistant,
                    content: BUDGET_EXHAUSTED_MESSAGE.to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                };
                if let Err(error) = journal.append_message(&final_message) {
                    self.preserve_unpersisted_response(&final_message.content);
                    return Err(error);
                }
                return Ok(final_message.content);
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
                let joined = pending
                    .drain(..)
                    .map(|prompt| format!("[queued] {prompt}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                journal.append_message(&Message {
                    role: Role::User,
                    content: joined,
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
            let view = apply_summary_overlays(
                &snapshot.message_ids,
                &snapshot.messages,
                &snapshot.overlays,
            )
            .map_err(|_| AgentError::Session)?;
            let view = self.compress_view_if_over_limit(view, &snapshot.message_ids, journal)?;
            let provider = self
                .registry
                .provider(&self.provider_id)
                .ok_or(AgentError::Provider)?;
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
            self.event_bus
                .emit(&crate::events::LifecycleEvent::provider_completed(
                    &self.model,
                    started.elapsed().as_millis() as u64,
                    response.usage.as_ref().map(|usage| usage.output_tokens),
                ));
            // 任务预算记账（1.4）：每个模型回合的 token 与轮次都计入同一预算。
            if let Some(budget) = self.task_budget.as_ref() {
                budget.record_round(response.usage);
            }
            let assistant = Message {
                role: Role::Assistant,
                content: response.text,
                tool_calls: response.tool_calls,
                tool_call_id: None,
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

            let mut budget_exhausted = false;
            let mut interrupted = false;
            let mut interrupt_skipped = Vec::new();
            for call in assistant.tool_calls {
                let tool_message = if self.interrupted() {
                    interrupted = true;
                    interrupt_skipped.push(call.id.clone());
                    Message {
                        role: Role::Tool,
                        content: json!({"error": INTERRUPTED_TOOL_ERROR}).to_string(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(call.id),
                    }
                } else if self
                    .task_budget
                    .as_ref()
                    .is_some_and(|budget| budget.exhausted())
                {
                    // 任务预算在回合中途耗尽：跳过剩余工具调用（不执行），
                    // 循环顶的下一次模型请求也会被同一判定拦住。
                    budget_exhausted = true;
                    Message {
                        role: Role::Tool,
                        content: json!({"error": "Task budget exhausted; this call was not run."})
                            .to_string(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(call.id),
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
                        self.event_bus.emit(
                            &crate::events::LifecycleEvent::authorization_decision(
                                &call.name,
                                Some(crate::events::digest_prefix(&call.arguments.to_string())),
                                "denied",
                                "hook_veto",
                            ),
                        );
                        let message = Message {
                            role: Role::Tool,
                            content: json!({
                                "error": format!("Blocked by pre_tool_use hook: {reason}")
                            })
                            .to_string(),
                            tool_calls: Vec::new(),
                            tool_call_id: Some(call.id),
                        };
                        journal.append_message(&message)?;
                        continue;
                    }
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
                };
                journal.append_message(&tool_message)?;
            }

            if interrupted {
                return self.finish_interrupted(interrupt_skipped, journal);
            }

            // 预算在回合内耗尽（含最后一个工具执行后）：不再回到循环顶发起新
            // 模型请求，直接记录预算答案收尾（spec 场景：停止后续模型与工具执行）。
            let budget_gone = budget_exhausted
                || self
                    .task_budget
                    .as_ref()
                    .is_some_and(|budget| budget.exhausted());
            if budget_gone {
                let final_message = Message {
                    role: Role::Assistant,
                    content: BUDGET_EXHAUSTED_MESSAGE.to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                };
                if let Err(error) = journal.append_message(&final_message) {
                    self.preserve_unpersisted_response(&final_message.content);
                    return Err(error);
                }
                return Ok(final_message.content);
            }
        }
    }

    pub fn take_unpersisted_response(&self) -> Option<String> {
        self.unpersisted_response.lock().ok()?.take()
    }

    fn interrupted(&self) -> bool {
        self.interrupt_flag
            .as_ref()
            .is_some_and(|flag| flag.is_triggered())
    }

    /// 打断收尾：补齐的待处理调用错误结果已入 journal，再追加打断通知
    /// assistant 消息并以 Ok 结束（打断是正常收尾，不是错误）。
    fn finish_interrupted(
        &self,
        _skipped_call_ids: Vec<String>,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
        let notice = Message {
            role: Role::Assistant,
            content: INTERRUPTED_NOTICE.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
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
        view: Vec<Message>,
        view_ids: &[String],
        journal: &mut dyn AgentJournal,
    ) -> Result<Vec<Message>, AgentError> {
        let Some(limit) = self.context_token_limit else {
            return Ok(view);
        };
        let estimated = estimate_view_tokens(&view);
        if estimated <= limit || view.len() < 3 {
            // 至少要留得住系统提示和最新一条消息，历史不足不压。
            return Ok(view);
        }
        let Some(summary_executor) = self.registry.first_summary_executor() else {
            return Ok(view);
        };

        // 覆盖范围：跳过系统提示，到最新一条（刚追加的用户消息）为止。
        // 覆盖层的源端点必须是 journal 里的真实消息 ID，否则校验不过。
        let start_index = usize::from(
            view.first()
                .is_some_and(|message| message.role == Role::System),
        );
        let end_index = view.len().saturating_sub(2);
        if end_index < start_index {
            return Ok(view);
        }
        let source_start_id = view_ids[start_index].clone();
        let source_end_id = view_ids[end_index].clone();
        let mut fallback = SummaryFallback::new(summary_executor);
        let outcome = fallback.summarize(SummaryInput {
            source_start_id: source_start_id.clone(),
            source_end_id: source_end_id.clone(),
            messages: view[start_index..=end_index].to_vec(),
            restoration: ContextRestoration {
                recent_files: Vec::new(),
                active_skills: Vec::new(),
                tool_definitions: Vec::new(),
            },
        });
        let Some(overlay) = outcome.overlay else {
            return Ok(view);
        };
        journal.append_summary_overlay(&overlay)?;
        let reloaded = journal.load_context()?;
        apply_summary_overlays(
            &reloaded.message_ids,
            &reloaded.messages,
            &reloaded.overlays,
        )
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
        // 上下文阈值随链继承（1.6）：agent 的压缩阈值传给工具上下文，
        // delegate 组装子代理时同口径注入。
        let builder = builder.with_context_token_limit(self.context_token_limit);
        // 项目指令透传（P2-3，design D9）：delegate 从这读父指令同面注入子代理。
        let builder = builder.with_project_instructions_opt(self.project_instructions.clone());
        let builder = builder
            .with_approval_opt(self.approval_interceptor.clone())
            .with_approval_gateway_opt(self.approval_gateway.clone());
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
            Err(error) => tool_error_message(call_id, &error.to_string()),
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

    /// plugin_manager 执行：list / enable / disable。改工具面必须过执行类审批；
    /// list 虽只读，但同一动作面统一审批，避免策略双轨（plugin-manager D0）。
    fn execute_plugin_manager_tool(&self, call_id: &str, arguments: &Value) -> Message {
        // 名单与注册工具同口径（P1-3）：plugin_manager 能改能力面并清审批缓存，
        // 不足「目录查询无危害」类；profile 子代理名单不含它即拒，通用委托不受影响。
        if let Some(allowlist) = self.tool_allowlist.as_ref()
            && !allowlist.iter().any(|allowed| allowed == "plugin_manager")
        {
            return tool_error_message(call_id, "Tool is outside the delegated tool scope.");
        }
        let payload = (|| -> Result<Value, String> {
            let action = arguments
                .get("action")
                .and_then(Value::as_str)
                .ok_or_else(|| "missing required string field 'action'".to_owned())?;
            // 授权在解析出动作后一次判定：整个 plugin_manager 动作面按执行类审批。
            if self.authorizer.authorize(&ToolAction::ManagePlugins)
                != crate::tools::AuthorizationDecision::Allowed
            {
                return Err("denied".to_owned());
            }
            // 审批拦截缝（approval-engine delta SHALL）：档位放行的执行类动作
            // 仍须过拦截器；Deny/Ask无网关（headless）一律拒绝（fail closed）。
            // 批准不入缓存（动作面自身就是缓存控制面），不调 note_approval。
            // 拒绝路径与 tools.rs 同口径补记审计（source=approval_interceptor），
            // 保证同一拦截语义两缝账面一致。
            if let Some(interceptor) = self.approval_interceptor.as_deref() {
                match interceptor.decide(&ToolAction::ManagePlugins, self.authorizer.tier()) {
                    crate::approval::ApprovalDecision::Allow => {}
                    crate::approval::ApprovalDecision::Deny(reason) => {
                        self.emit_approval_denial("manage_plugins");
                        return Err(format!("approval denied: {reason}"));
                    }
                    crate::approval::ApprovalDecision::Ask(_) => {
                        if let Some(gateway) = self.approval_gateway.as_deref() {
                            let mut request =
                                crate::approval::prompt_request(&ToolAction::ManagePlugins);
                            request.rationale = None;
                            let approved = matches!(
                                gateway.prompt(request),
                                crate::approval::PromptOutcome::Approved
                            );
                            if !approved {
                                self.emit_approval_denial("manage_plugins");
                                return Err("approval prompt declined or timed out".to_owned());
                            }
                        } else {
                            self.emit_approval_denial("manage_plugins");
                            return Err(
                                "approval required but no prompt gateway available".to_owned()
                            );
                        }
                    }
                }
            }
            match action {
                "list" => serde_json::to_value(self.registry.list_plugins())
                    .map_err(|error| error.to_string()),
                "enable" | "disable" => {
                    let id = arguments
                        .get("plugin")
                        .and_then(Value::as_str)
                        .ok_or_else(|| "missing required string field 'plugin'".to_owned())?;
                    self.registry
                        .set_enabled(id, action == "enable")
                        .map_err(|error| error.to_string())?;
                    // 授权缓存随遮蔽集变更失效（ADR-0016 决策 7；approval-cache
                    // 场景 3）：启停任一方向都清空进程内批准，动作重新询问。
                    if let Some(cache) = self.approval_cache.as_ref() {
                        cache.invalidate_all();
                    }
                    Ok(json!({"id": id, "enabled": action == "enable"}))
                }
                other => Err(format!(
                    "unknown action '{other}'; expected list, enable or disable"
                )),
            }
        })();
        let content = match payload {
            Ok(value) => value.to_string(),
            // 错误文案含模型可控的插件 ID，必须经 json! 转义，不能手拼 JSON 字符串。
            Err(error) => json!({"error": error}).to_string(),
        };
        Message {
            role: Role::Tool,
            content,
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_owned()),
        }
    }

    /// 虚拟工具执行：tool_catalog 返回目录 JSON；tool_search 子串匹配
    /// 名称与描述，命中返回完整定义数组。纯只读查询，不走授权动作；
    /// 定义面按名单过滤（P2-1）：与模型可见面一致，名单外定义不泄露。
    fn execute_virtual_tool(&self, call_id: &str, name: &str, arguments: &Value) -> Message {
        let mut definitions = self.registry.tool_definitions();
        if let Some(allowlist) = self.tool_allowlist.as_ref() {
            definitions.retain(|definition| allowlist.iter().any(|name| name == &definition.name));
        }
        let payload = if name == "tool_catalog" {
            serde_json::to_value(&definitions).unwrap_or_else(|_| Value::Array(vec![]))
        } else {
            let query = arguments
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_lowercase();
            let hits: Vec<crate::ToolDefinition> = definitions
                .into_iter()
                .filter(|definition| {
                    definition.name.to_lowercase().contains(&query)
                        || definition.description.to_lowercase().contains(&query)
                })
                .collect();
            serde_json::to_value(&hits).unwrap_or_else(|_| Value::Array(vec![]))
        };
        Message {
            role: Role::Tool,
            content: payload.to_string(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_owned()),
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

fn tool_error_message(call_id: &str, error: &str) -> Message {
    Message {
        role: Role::Tool,
        content: json!({"error": error}).to_string(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_owned()),
    }
}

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

/// 用 UTF-8 字节上界估算视图 token，不依赖厂商 tokenizer。
fn estimate_view_tokens(view: &[Message]) -> u32 {
    let counter = Utf8ByteTokenUpperBound;
    view.iter()
        .map(|message| counter.count_message(message))
        .fold(0_u32, u32::saturating_add)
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

    use super::{AgentJournal, AgentLoop, TaskBudget};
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
        Message, ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError,
        ProviderErrorKind, ProviderId, Role, ToolCall, ToolDefinition,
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
        fn id(&self) -> ProviderId {
            ProviderId::OpenAiChat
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
            "focus on file A".to_owned(),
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
            "second thought A".to_owned(),
            "second thought B".to_owned(),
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

    #[test]
    fn interrupted_turn_leaves_queued_prompts_queued() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (registry, _authorizer) = injection_agent_fixture(requests.clone());
        let queue = Arc::new(Mutex::new(std::collections::VecDeque::from([
            "too late".to_owned()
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
        assert_eq!(still_queued[0], "too late");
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
            "mid-turn nudge".to_owned(),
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
        assert_eq!(still_queued[0], "mid-turn nudge");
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
        .with_context_token_limit(1);
        // 两条超阈值历史消息 + 一条新提问；触发时前两条被摘要覆盖。
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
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

    #[test]
    fn summary_failure_keeps_the_original_view_and_still_answers()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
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

        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            Arc::new(registry),
            &workspace.0,
            Arc::new(AllowAll),
        )
        .with_context_token_limit(1);
        let mut journal = MemoryJournal::default();
        journal.append_message(&Message {
            role: Role::User,
            content: "x".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "y".repeat(64),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;

        let answer = agent.respond("continue".to_owned(), &mut journal)?;

        assert_eq!(answer, "answered from raw");
        let captured = requests
            .lock()
            .map_err(|_| std::io::Error::other("request lock poisoned"))?;
        let sent = &captured[0].messages;
        // 摘要失败时原视图照发，不阻塞对话。
        assert!(sent.iter().any(|message| message.content == "x".repeat(64)));
        assert_eq!(journal.load_context()?.overlays.len(), 0);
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
                },
                Message {
                    role: Role::Assistant,
                    content: "long forgotten answer".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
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

    /// fork 子预算：显式更小子预算耗尽即停，未用部分归还父预算（1.4）。
    #[test]
    fn forked_child_budget_stops_and_returns_unused_to_parent()
    -> Result<(), Box<dyn std::error::Error>> {
        let parent = TaskBudget::new(Some(1_000), Some(10));
        // 子预算 400 token / 4 轮：fork 即从父预扣，父仍有余量不熔断。
        let child = TaskBudget::fork(&parent, Some(400), Some(4));
        {
            let inner = parent.inner.lock().unwrap();
            assert_eq!(inner.remaining_tokens, Some(600));
            assert_eq!(inner.remaining_rounds, Some(6));
        }
        assert!(!parent.exhausted());

        // 三轮各花 100 token（子剩 100），第四轮把轮次耗光 → 轮次熔断。
        for _ in 0..3 {
            child.record_round(Some(crate::TokenUsage {
                input_tokens: 60,
                output_tokens: 40,
            }));
        }
        assert!(!child.exhausted());
        child.record_round(None);
        assert!(child.exhausted());

        child.settle_fork();
        // 子未花完的 100 token 归还父：600+100=700；轮次全部用完归还 0：6 不变。
        {
            let inner = parent.inner.lock().unwrap();
            assert_eq!(inner.remaining_tokens, Some(700));
            assert_eq!(inner.remaining_rounds, Some(6));
        }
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
        fn id(&self) -> ProviderId {
            ProviderId::OpenAiChat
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
}
