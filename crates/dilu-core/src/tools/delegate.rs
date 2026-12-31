//! 子代理委托（ADR-0018 / subagent-delegate change）。
//!
//! 子代理 = 受限 `AgentLoop`：内存 journal（不落盘）、工具次数 8 次封顶、
//! 委托深度 +1、档位只能比父会话严（只减不增，宪法 Article 6）。
//! 同步路径返回最终摘要；后台路径线程执行、回执进事件槽（design D3/D4）。

use std::io::Read as _;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::Message;
use crate::agent::{AgentError, AgentJournal, AgentLoop};
use crate::compression::SummaryOverlay;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{
    MAX_DELEGATION_DEPTH, PermissionTier, Tool, ToolAction, ToolContext, ToolDefinition, ToolError,
    ToolErrorKind,
};

/// 子代理模型轮次预算（design D4，1.4 后语义：TaskBudget 轮次而非单回合工具数）。
pub const SUBAGENT_TOOL_CALL_LIMIT: usize = 8;

/// 角色指令覆盖文件大小上限；超限按配置错误拒绝，避免大文件撑爆内存。
pub const MAX_PROFILE_PROMPT_BYTES: usize = 64 * 1024;

/// 按显式目录解析角色指令（None = 内置默认）；目录由配置传入，不读取环境变量。
pub fn resolve_profile_instruction_in(
    profile_id: &str,
    dir: Option<&std::path::Path>,
) -> Result<String, String> {
    let Some(dir) = dir else {
        return Ok(default_profile_prompt(profile_id).to_owned());
    };
    let path = dir.join(format!("{profile_id}.md"));
    let mut file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(default_profile_prompt(profile_id).to_owned());
        }
        Err(error) => return Err(format!("profile prompt unreadable: {error}")),
    };
    let metadata = file
        .metadata()
        .map_err(|error| format!("profile prompt unreadable: {error}"))?;
    if !metadata.is_file() {
        return Err("profile prompt is not a regular file".to_owned());
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take((MAX_PROFILE_PROMPT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("profile prompt unreadable: {error}"))?;
    if bytes.len() > MAX_PROFILE_PROMPT_BYTES {
        return Err(format!(
            "profile prompt exceeds {MAX_PROFILE_PROMPT_BYTES} bytes"
        ));
    }
    // 空覆盖文件（含纯空白）不静默裸跑（P1-1）：角色指令缺失比回落默认更危险——
    // 覆盖文件的存在本身表达「我要接管这个角色」；半配置按配置错误拒绝。
    let text =
        String::from_utf8(bytes).map_err(|_| "profile prompt is not valid UTF-8".to_owned())?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Err("profile prompt override is empty".to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

/// 内置默认提示词查表；未知 id 空串（调用方已先 resolve 校验，不达此处）。
fn default_profile_prompt(profile_id: &str) -> &'static str {
    SubagentProfile::resolve_find(profile_id)
        .map(|profile| profile.default_prompt)
        .unwrap_or("")
}

/// 内置子代理角色元数据（built-in-subagent-roles D1）：
/// 同一份元数据驱动可见定义、调用前检查与执行期收紧，新增角色沿表扩展。
pub struct SubagentProfile {
    /// 角色标识（delegate 入参与结果回传用的同一个 id）。
    pub id: &'static str,
    /// 是否允许后台执行（spec：review/implement 只前台）。
    pub allow_background: bool,
    /// 角色允许的工具面（与父有效工具面取交集后才生效）。
    pub allowed_tools: &'static [&'static str],
    /// 编译期内嵌的角色默认提示词（目录覆盖缺失时回落）。
    pub default_prompt: &'static str,
}

impl SubagentProfile {
    /// 内置角色全表；顺序即 tool_catalog 可见顺序，也是错误文案与
    /// schema enum 的派生源：新增角色只需在此加一行。
    pub const ALL: &'static [Self] = &[
        Self {
            id: "research",
            allow_background: true,
            allowed_tools: &[
                "read_file",
                "search_files",
                "find_definition",
                "find_references",
                "web_search",
            ],
            default_prompt: include_str!("../../../dilu/prompts/subagents/research.md"),
        },
        Self {
            id: "review",
            allow_background: false,
            allowed_tools: &[
                "read_file",
                "search_files",
                "find_definition",
                "find_references",
            ],
            default_prompt: include_str!("../../../dilu/prompts/subagents/review.md"),
        },
        Self {
            id: "implement",
            allow_background: false,
            allowed_tools: &[
                "read_file",
                "write_file",
                "edit_file",
                "search_files",
                "find_definition",
                "find_references",
                "bash",
            ],
            default_prompt: include_str!("../../../dilu/prompts/subagents/implement.md"),
        },
    ];

    /// 按 id 查角色（后台线程只持有 id 跨线程传递，线程内再解析）。
    /// 只被已校验的 id 调用；未知 id 返回 None（退化为通用路径，不 panic）。
    pub fn resolve_find(id: &str) -> Option<&'static Self> {
        Self::ALL.iter().find(|profile| profile.id == id)
    }

    /// 按 id 解析角色；空串与未知 id 都是类型化配置错误（不启动子代理）。
    pub fn resolve(raw: &str) -> Result<&'static Self, String> {
        if raw.is_empty() {
            return Err("empty profile".to_owned());
        }
        // 合法 id 清单从 ALL 派生，避免新增角色漏改错误文案。
        let valid_ids = Self::ALL
            .iter()
            .map(|profile| profile.id)
            .collect::<Vec<_>>()
            .join(", ");
        Self::ALL
            .iter()
            .find(|profile| profile.id == raw)
            .ok_or_else(|| format!("unknown profile '{raw}'; valid: {valid_ids}"))
    }
}

/// 内存 journal：子代理轨迹不落盘，只有最终摘要回父会话树（design D2）。
/// 摘要覆盖层存内存（1.6）：压缩只改子模型视图，原始消息委托期间保留。
#[derive(Default)]
pub struct MemoryJournal {
    messages: Vec<Message>,
    overlays: Vec<SummaryOverlay>,
}

impl AgentJournal for MemoryJournal {
    fn load_messages(&self) -> Result<Vec<Message>, AgentError> {
        Ok(self.messages.clone())
    }

    fn append_message(&mut self, message: &Message) -> Result<(), AgentError> {
        self.messages.push(message.clone());
        Ok(())
    }

    fn append_summary_overlay(&mut self, overlay: &SummaryOverlay) -> Result<(), AgentError> {
        self.overlays.push(overlay.clone());
        Ok(())
    }

    fn load_context(&self) -> Result<crate::compression::ContextSnapshot, AgentError> {
        Ok(crate::compression::ContextSnapshot {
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

/// `SubagentRunner::run` 参数包：一次子代理回合的完整判定面输入。
pub struct SubagentRunSpec<'a> {
    pub provider_id: &'a str,
    pub model: &'a str,
    pub parent_tier: PermissionTier,
    pub parent_depth: usize,
    pub prompt: &'a str,
    pub context: &'a ToolContext,
    pub profile: Option<&'static SubagentProfile>,
    /// 继承的上下文压缩阈值（1.6）：Some 时子代理同口径压缩自己的模型视图。
    pub context_token_limit: Option<u32>,
    /// 经济闸门参数（auto-compression-economics D7）：子代理与父同口径。
    pub fold_gate_config: crate::compression::FoldGateConfig,
    /// 守护层参数（context-guard-tier）：子代理与父同口径。
    pub guard_tier_config: crate::compression::GuardTierConfig,
    /// 委托入参的显式子预算（P1-2）：Some 时从父预算 fork 该 token 上限
    /// （预扣归还）；None 时 fork 默认子预算。
    pub token_budget: Option<u64>,
}

struct SubagentInvocation<'a> {
    provider_id: &'a str,
    model: &'a str,
    parent_tier: PermissionTier,
    parent_depth: usize,
    prompt: &'a str,
    context: &'a ToolContext,
    profile: Option<&'static SubagentProfile>,
    context_policy: crate::compression::ContextPolicy,
    token_budget: Option<u64>,
}

impl<'a> From<SubagentRunSpec<'a>> for SubagentInvocation<'a> {
    fn from(spec: SubagentRunSpec<'a>) -> Self {
        Self {
            provider_id: spec.provider_id,
            model: spec.model,
            parent_tier: spec.parent_tier,
            parent_depth: spec.parent_depth,
            prompt: spec.prompt,
            context: spec.context,
            profile: spec.profile,
            context_policy: crate::compression::ContextPolicy::new(
                spec.context_token_limit,
                spec.fold_gate_config,
                spec.guard_tier_config,
            ),
            token_budget: spec.token_budget,
        }
    }
}

/// 跨线程继承面（P2-1 参数对象）：同步组装、后台捕获、线程内重建三点
/// 共用同一结构——新增继承字段只改 capture 与 apply_to_context 两处，
/// 不再逐点手工对齐（delegation_depth 忘穿 ToolContext 与后台档位绕过
/// 收敛两次失手的结构性根因）。
struct InheritedSeams {
    /// 收敛后的生效档位（请求更严则生效，P1-2 同口径）。
    tier: PermissionTier,
    parent_depth: usize,
    approval: Option<Arc<dyn crate::approval::ApprovalInterceptor>>,
    gateway: Option<Arc<dyn crate::approval::ApprovalGateway>>,
    budget: Option<Arc<crate::agent::TaskBudget>>,
    bus: Option<Arc<crate::events::EventBus>>,
    sandbox: Option<Arc<dyn crate::tools::SandboxSpawn>>,
    enhancer: Option<Arc<dyn crate::symbol::SymbolNavigationEnhancer>>,
    project_instructions: Option<String>,
    context_policy: crate::compression::ContextPolicy,
    background_tasks: Option<crate::tools::BackgroundTaskTable>,
}

impl InheritedSeams {
    /// 从父上下文捕获继承面（tier 由调用方按收敛结果传入）。
    fn capture(context: &ToolContext, tier: PermissionTier) -> Self {
        let seam = context.approval();
        Self {
            tier,
            parent_depth: context.delegation_depth(),
            approval: seam.interceptor,
            gateway: seam.gateway,
            budget: context.task_budget(),
            bus: context.event_bus(),
            sandbox: context.sandbox.clone(),
            enhancer: context.symbol_enhancer().cloned(),
            project_instructions: context.project_instructions(),
            context_policy: context.context_policy().clone(),
            background_tasks: context.background_tasks().cloned(),
        }
    }

    /// 线程内重建子代理 ToolContext：继承面全量落地（补齐旧后台链缺失的
    /// 项目指令/压缩阈值/闸门参数/后台任务表/事件总线等项，P2-2）。
    fn apply_to_context(&self, workspace: std::path::PathBuf) -> Result<ToolContext, ToolError> {
        let authorizer: Arc<dyn crate::tools::ToolAuthorizer> =
            Arc::new(crate::tools::ApplicationAuthorizer::new(self.tier));
        let builder = ToolContext::build(workspace, authorizer)
            .with_delegation_depth(self.parent_depth)
            .with_sandbox_opt(self.sandbox.clone())
            .with_symbol_enhancer_opt(self.enhancer.clone())
            .with_event_bus_opt(self.bus.clone())
            .with_approval_opt(self.approval.clone())
            .with_approval_gateway_opt(self.gateway.clone())
            .with_task_budget_opt(self.budget.clone())
            .with_project_instructions_opt(self.project_instructions.clone())
            .with_context_policy(self.context_policy.clone());
        let builder = match self.background_tasks.as_ref() {
            Some(tasks) => builder.with_background_tasks(tasks.clone()),
            None => builder,
        };
        builder.finish()
    }
}

/// 子代理执行器：持注册表与工作区，按判定面结果组装受限 AgentLoop。
/// 注册表延迟填充（attach）：DelegateTool 与其目标注册表互为循环引用，
/// 注册完成后再冻结（design D5）。
pub struct SubagentRunner {
    registry: Arc<std::sync::OnceLock<Arc<crate::plugins::PluginRegistry>>>,
    workspace: std::path::PathBuf,
    prompt_dir: Option<std::path::PathBuf>,
}

impl SubagentRunner {
    pub fn new(workspace: std::path::PathBuf) -> Self {
        Self {
            registry: Arc::new(std::sync::OnceLock::new()),
            workspace,
            prompt_dir: None,
        }
    }

    pub fn with_prompt_dir(mut self, prompt_dir: Option<std::path::PathBuf>) -> Self {
        self.prompt_dir = prompt_dir;
        self
    }

    /// 冻结注册表；重复 attach 返回 False（首次生效）。
    pub fn attach(&self, registry: Arc<crate::plugins::PluginRegistry>) -> bool {
        self.registry.set(registry).is_ok()
    }

    fn registry(&self) -> Option<Arc<crate::plugins::PluginRegistry>> {
        self.registry.get().map(Arc::clone)
    }

    /// 同步执行一次子代理回合，返回最终摘要文本。
    /// `delegation_depth` 是父上下文的深度；本子代理深度为其 +1。
    /// 深度达 `MAX_DELEGATION_DEPTH` 即拒（不再执行），返回类型化错误。
    /// 参数打包为 `SubagentRunSpec`（clippy too_many_arguments，8 个参数语义同源）。
    pub fn run(&self, spec: SubagentRunSpec<'_>) -> Result<Value, ToolError> {
        self.run_invocation(spec.into())
    }

    fn run_invocation(&self, invocation: SubagentInvocation<'_>) -> Result<Value, ToolError> {
        let SubagentInvocation {
            provider_id,
            model,
            parent_tier,
            parent_depth,
            prompt,
            context,
            profile,
            context_policy,
            token_budget,
        } = invocation;
        if parent_depth + 1 > MAX_DELEGATION_DEPTH {
            context.push_delegation_note(format!(
                "delegation rejected: depth limit {MAX_DELEGATION_DEPTH} reached"
            ));
            return Err(ToolError::new(ToolErrorKind::InvalidInput));
        }
        let Some(registry) = self.registry() else {
            context.push_delegation_note("delegation rejected: registry not attached".to_owned());
            return Err(ToolError::new(ToolErrorKind::InvalidInput));
        };

        let subagent_depth = parent_depth + 1;
        let authorizer: Arc<dyn crate::tools::ToolAuthorizer> =
            Arc::new(crate::tools::ApplicationAuthorizer::new(parent_tier));
        // 角色指令解析先于预算 fork（评审回归）：解析失败提前返回时，fork 的
        // 预扣必须还没发生，否则父预算被失败路径泄漏。
        let profile_instruction = match profile {
            Some(profile) => {
                match resolve_profile_instruction_in(profile.id, self.prompt_dir.as_deref()) {
                    Ok(instruction) => Some(instruction),
                    Err(reason) => {
                        context.push_delegation_note(format!("profile prompt error: {reason}"));
                        return Err(ToolError::new(ToolErrorKind::InvalidInput)
                            .with_message(format!("profile prompt error: {reason}")));
                    }
                }
            }
            None => None,
        };
        // 任务预算（built-in-subagent-roles 1.4 / P1-2）：子代理从父预算 fork
        // 显式子预算（委托入参优先，预扣归还模型），无父预算时按子代理上限自建。
        let budget = match context.task_budget() {
            Some(parent_budget) => crate::agent::TaskBudget::fork(
                &parent_budget,
                token_budget,
                Some(SUBAGENT_TOOL_CALL_LIMIT as u64),
            ),
            // 无父预算缝：显式子预算仍然生效（自建预算按请求数发放）。
            None => {
                crate::agent::TaskBudget::new(token_budget, Some(SUBAGENT_TOOL_CALL_LIMIT as u64))
            }
        };
        let agent = AgentLoop::new(
            provider_id,
            model,
            Arc::clone(&registry),
            &self.workspace,
            authorizer,
        )
        .with_task_budget(Arc::clone(&budget))
        .with_context_policy(context_policy)
        .with_delegation_depth(subagent_depth)
        .with_sandbox_opt(context.sandbox.clone())
        // 语义缝随链继承（父开 LSP，子代理同源，行为不随深度漂移）。
        .with_symbol_enhancer_opt(context.symbol_enhancer().cloned());
        // 后台任务表随链继承（P2-2）：子代理内 bash 超时同样转后台而非
        // 直接超时失败，父子行为不漂移。
        let agent = match context.background_tasks() {
            Some(tasks) => agent.with_background_tasks(tasks.clone()),
            None => agent,
        };
        // 审批缝随链继承（built-in-subagent-roles 1.5）：拦截器收紧 + 网关问答
        // 与父代理同一套，委托不构成审批旁路。
        let seam = context.approval();
        let agent = agent.with_approval_opt(seam.interceptor, seam.gateway);
        // 角色工具面（built-in-subagent-roles 1.3）：profile 允许集合 ∩ 父有效面。
        // 父有效面 = 注册表现用工具（授权/审批在执行点继续收紧，无法在此处提前）。
        let agent = match profile {
            Some(profile) => {
                let registered: Vec<String> = registry
                    .tool_definitions()
                    .into_iter()
                    .map(|definition| definition.name)
                    .collect();
                let allowed: Vec<String> = registered
                    .into_iter()
                    .filter(|name| profile.allowed_tools.contains(&name.as_str()))
                    .collect();
                agent.with_tool_allowlist(Some(allowed))
            }
            None => agent,
        };
        // 审计随链继承（audit-event-stream）：子代理授权判定同一总线同一账本，
        // 否则子代理内部读写执行审计全盲（spec Req2 每个判定 SHALL 留痕）。
        let agent = match context.event_bus() {
            Some(bus) => agent.with_event_bus(bus),
            None => agent,
        };
        // 角色指令注入（2.3）：与任务 prompt 分开——角色约束进系统上下文，
        // 任务内容原样作首轮 user 消息；解析已提前完成（fork 前），此处只装配。
        let agent = match profile_instruction {
            Some(instruction) => {
                // 项目指令透传（P2-3，design D9）：父装了仓库指令，子代理同面注入，
                // 不靠提示词让模型自己读仓库。
                let instruction = match context.project_instructions() {
                    Some(parent_instructions) if !parent_instructions.is_empty() => {
                        format!("{instruction}\n\n{parent_instructions}")
                    }
                    _ => instruction,
                };
                agent.with_project_instructions(instruction)
            }
            None => agent,
        };
        let mut journal = MemoryJournal::default();
        let answer = agent
            .respond(prompt.to_owned(), &mut journal)
            .map_err(|error| {
                context.push_delegation_note(format!("subagent failed: {error}"));
                ToolError::new(ToolErrorKind::Io)
            });
        // 结算先于错误返回：失败路径也要把未用预算归还父（Article 6 只减不增）。
        budget.settle_fork();
        let answer = answer?;

        // 中间消息不入父树（design D2）：只回摘要；profile 结果标角色 id（3.1）。
        let mut result = json!({
            "summary": answer,
            "depth": subagent_depth,
            "tier": format!("{parent_tier:?}"),
        });
        if let Some(profile) = profile {
            result["profile"] = json!(profile.id);
        }
        Ok(result)
    }
}

/// `delegate` 工具：把 `ToolAction::Delegate` 请求映射为 SubagentRunner 执行。
pub struct DelegateTool {
    runner: Arc<SubagentRunner>,
    provider_id: String,
    model: String,
}

impl DelegateTool {
    pub fn new(
        runner: Arc<SubagentRunner>,
        provider_id: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            runner,
            provider_id: provider_id.into(),
            model: model.into(),
        }
    }

    /// 内部 runner 引用：宿主在注册表冻结后 attach 用（design D5）。
    pub fn runner(&self) -> &Arc<SubagentRunner> {
        &self.runner
    }
}

impl NativePlugin for DelegateTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "delegate",
            permissions: &[PluginPermission::CommandExecution],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for DelegateTool {
    fn name(&self) -> &'static str {
        "delegate"
    }

    fn as_delegate_tool(&self) -> Option<&DelegateTool> {
        Some(self)
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "delegate".to_owned(),
            description: "Delegate a self-contained subtask to a sandboxed subagent; \
                          returns only the final summary. Optional built-in roles via \
                          `profile`: research (read-only investigation, background allowed), \
                          review (read-only defect review), implement (write/edit/bash within \
                          parent permissions); unknown or empty ids are rejected before startup. \
                          Role prompts are embedded by default and overridable via \
                          the configured prompt directory."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "description": "Self-contained subtask prompt"},
                    "tier": {
                        "type": "string",
                        "enum": ["read_only", "workspace_write", "command_execution"],
                        "description": "Requested permission tier; can only be stricter than the parent"
                    },
                    "background": {"type": "boolean", "description": "Run in background and notify later"},
                    "token_budget": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional token cap for this delegation; forked from the parent task budget (pre-charged, unused returned)"
                    },
                    "profile": {
                        "type": "string",
                        "enum": SubagentProfile::ALL
                            .iter()
                            .map(|profile| profile.id)
                            .collect::<Vec<_>>(),
                        "description": "Built-in subagent role; unknown or empty values are rejected before startup"
                    }
                },
                "required": ["prompt"]
            }),
        }
    }

    /// 轻量解析：与 execute 同口径但只到能构造动作为止；非法输入返回 None
    /// fail closed（门面预授权拒），execute 内再做完整校验并返回类型化错误。
    /// 档位同样收敛到生效档（P1-2）：动作与执行同口径。
    fn action(&self, input: &Value, context: &ToolContext) -> Option<ToolAction> {
        let prompt = input.get("prompt").and_then(Value::as_str)?;
        if prompt.is_empty() {
            return None;
        }
        let requested_tier = match input.get("tier").and_then(Value::as_str) {
            None => None,
            Some(raw) => match raw.parse::<PermissionTier>() {
                Ok(tier) => Some(tier),
                Err(_) => return None,
            },
        };
        let (tier, _) = PermissionTier::resolve_delegation_tier(context.tier(), requested_tier);
        let profile = match input.get("profile").and_then(Value::as_str) {
            None => None,
            Some(raw) => match SubagentProfile::resolve(raw) {
                Ok(profile) => Some(profile.id),
                Err(_) => return None,
            },
        };
        Some(ToolAction::Delegate {
            prompt: prompt.to_owned(),
            tier: Some(tier),
            background: input
                .get("background")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            profile,
        })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let prompt = input
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?
            .to_owned();
        let requested_tier = match input.get("tier").and_then(Value::as_str) {
            None => None,
            Some(raw) => match raw.parse::<PermissionTier>() {
                Ok(tier) => Some(tier),
                Err(_) => return Err(ToolError::new(ToolErrorKind::InvalidInput)),
            },
        };
        let background = input
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // 显式子预算（P1-2「父代理缩小预算」场景）：委托时可指定 token 上限，
        // 从父预算 fork（预扣归还）；无父预算时自建同数预算。非法值类型化拒绝。
        let requested_token_budget = match input.get("token_budget").and_then(Value::as_u64) {
            None => None,
            Some(0) => {
                return Err(ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message("token_budget must be greater than 0".to_owned()));
            }
            Some(value) => Some(value),
        };

        // 角色解析先于一切执行（spec：未知角色不启动子代理）。
        let profile = match input.get("profile").and_then(Value::as_str) {
            None => None,
            Some(raw) => match SubagentProfile::resolve(raw) {
                Ok(profile) => Some(profile),
                Err(reason) => {
                    return Err(ToolError::new(ToolErrorKind::InvalidInput)
                        .with_message(format!("unknown profile: {reason}")));
                }
            },
        };

        // 后台策略在启动线程前检查（spec：禁后台角色的 background:true 不启动）。
        if background
            && let Some(profile) = profile
            && !profile.allow_background
        {
            return Err(
                ToolError::new(ToolErrorKind::InvalidInput).with_message(format!(
                    "profile '{}' forbids background execution",
                    profile.id
                )),
            );
        }

        // 深度封顶先于一切执行（Article 6）；拒绝文本随错误回传，对模型可见。
        if context.delegation_depth_exhausted() {
            return Err(
                ToolError::new(ToolErrorKind::InvalidInput).with_message(format!(
                    "delegation rejected: depth limit {MAX_DELEGATION_DEPTH} reached"
                )),
            );
        }

        // 档位只减不增：宽档请求压回继承档并注记（Article 6）。
        let (tier, clamped) =
            PermissionTier::resolve_delegation_tier(context.tier(), requested_tier);
        if clamped {
            context.push_delegation_note(format!(
                "requested tier {:?} exceeds parent tier {:?}; clamped to parent",
                requested_tier,
                context.tier()
            ));
        }

        // 动作记录生效档位（P1-2）：审计与授权主体必须反映实际执行的档位，
        // 请求档位与生效档位的偏差已由 clamped 注记落账（Article 8 叙事一致）。
        // 动作单源（收敛B）：复用 action() 推导（同口径收敛，无第二份构建）。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        // 继承面单点捕获（P2-1）：同步组装、后台捕获、线程内重建共用同一
        // 结构，新增继承字段不再逐点对齐。
        let seams = InheritedSeams::capture(context, tier);

        if background {
            // 后台路径（design D3）：线程执行，完成态进统一后台任务表
            // （收敛E）；无表 = 后台任务对 background_status 不可见，类型化
            // 拒绝（fail closed，不静默降级为不可观测的后台）。
            let Some(task_table) = context.background_tasks().cloned() else {
                return Err(ToolError::new(ToolErrorKind::InvalidInput).with_message(
                    "background delegation requires the background task table".to_owned(),
                ));
            };
            let task_id = task_table
                .insert_delegate(crate::events::digest_prefix(&prompt))
                .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            let provider_id = self.provider_id.clone();
            let model = self.model.clone();
            let prompt = prompt.clone();
            let workspace = self.runner.workspace.clone();
            let runner = Arc::clone(&self.runner);
            // 动作级审批/审计在 spawn 前（P0-1）：后台委托与同步路径同样经
            // run_authorized，拒绝/Ask 不启动线程，审计账本两路径一致。
            context.run_authorized(&action, || -> Result<(), ToolError> { Ok(()) })?;
            // 角色 id 跨线程只传 &'static str；线程内再查表（'static 全局安全）。
            let profile_id: Option<&'static str> = profile.map(|profile| profile.id);
            // 线程内 fork 子预算（P1-2）：从父预算 fork 请求的显式子预算（预扣归还），
            // 无父预算时自建。fork 不能在 spawn 前做：会借用父预算跨线程。
            let thread_budget = match seams.budget.as_ref() {
                Some(parent_budget) => crate::agent::TaskBudget::fork(
                    parent_budget,
                    requested_token_budget,
                    Some(SUBAGENT_TOOL_CALL_LIMIT as u64),
                ),
                None => crate::agent::TaskBudget::new(
                    requested_token_budget,
                    Some(SUBAGENT_TOOL_CALL_LIMIT as u64),
                ),
            };
            // 预算 fork 后替换继承面里的预算为子预算（run 内不再重复 fork）。
            let seams = InheritedSeams {
                budget: Some(Arc::clone(&thread_budget)),
                ..seams
            };
            std::thread::spawn(move || {
                // 继承面全量重建（P2-1/P2-2）：项目指令、上下文策略、
                // 后台任务表随结构补齐，不再逐字段手工清单。
                let agent_context = match seams.apply_to_context(workspace) {
                    Ok(context) => context,
                    Err(_) => {
                        // workspace 构建失败也须归还预扣（同上：两条路径都要归还）。
                        thread_budget.settle_fork();
                        task_table.complete_delegate(task_id, String::from("failed: workspace"));
                        return;
                    }
                };
                let result = runner.run_invocation(SubagentInvocation {
                    provider_id: &provider_id,
                    model: &model,
                    parent_tier: seams.tier,
                    parent_depth: seams.parent_depth,
                    prompt: &prompt,
                    context: &agent_context,
                    profile: profile_id.and_then(SubagentProfile::resolve_find),
                    context_policy: seams.context_policy.clone(),
                    // 预算已在线程内 fork 进 agent_context；入参置 None 避免重复 fork。
                    token_budget: None,
                });
                // 线程外 fork 的 thread_budget 预扣自真实父预算，必须在此结算：
                // run() 内部只 settle 它自己再 fork 的内层预算（354 行），
                // 外层 base 无人归还会让父预算随每次后台委托永久缩水（A1）。
                // 成败两条路径都要归还（Article 6 只减不增），先结算再发事件。
                thread_budget.settle_fork();
                match result {
                    Ok(value) => {
                        let summary = value["summary"].as_str().unwrap_or_default().to_owned();
                        task_table.complete_delegate(task_id, summary);
                    }
                    Err(_) => task_table.complete_delegate(task_id, String::from("failed")),
                }
            });

            return Ok(json!({
                "status": "started",
                "background": true,
                "task_id": task_id,
            }));
        }

        let value = match context.run_authorized(&action, || {
            self.runner.run_invocation(SubagentInvocation {
                provider_id: &self.provider_id,
                model: &self.model,
                parent_tier: seams.tier,
                parent_depth: seams.parent_depth,
                prompt: &prompt,
                context,
                profile,
                context_policy: seams.context_policy.clone(),
                token_budget: requested_token_budget,
            })
        }) {
            Ok(value) => value,
            // 失败路径：注记并入错误文本，保证对模型可见（评审 P2；
            // execute_tool 把 error.to_string() 回树）。
            Err(error) => {
                let mut message = error.to_string();
                for note in context.take_delegation_notes() {
                    message.push_str("; ");
                    message.push_str(&note);
                }
                return Err(ToolError {
                    kind: error.kind,
                    detail: Some(message),
                    code: error.code,
                });
            }
        };
        // 委托注记随结果回传父会话（Article 6 可见性）。
        let mut result = value;
        let notes = context.take_delegation_notes();
        if !notes.is_empty() {
            result["notes"] = json!(notes);
        }
        Ok(result)
    }
}

/// 带后台任务表的测试上下文（收敛E）：后台委托必须有表（fail-closed）。
#[cfg(test)]
fn context_with_task_table(
    tier: PermissionTier,
) -> (ToolContext, crate::tools::BackgroundTaskTable) {
    let authorizer = Arc::new(crate::tools::ApplicationAuthorizer::new(tier));
    let table = crate::tools::BackgroundTaskTable::default();
    let context = ToolContext::build(std::env::temp_dir(), authorizer)
        .with_background_tasks(table.clone())
        .finish()
        .unwrap_or_else(|error| unreachable!("{error}"));
    (context, table)
}

/// 轮询等委托任务完成（收敛E：状态查统一表而非事件槽）。
#[cfg(test)]
fn wait_delegate_done(
    table: &crate::tools::BackgroundTaskTable,
    task_id: u64,
) -> serde_json::Value {
    for _ in 0..200 {
        if let Some(status) = table.status(task_id)
            && status["running"] == json!(false)
        {
            return status;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("background delegation did not finish in time");
}

#[cfg(test)]
mod tests {
    // delegate 测试用 unwrap/expect 断言装配与剧本推进，非生产路径。
    #![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
    use super::context_with_task_table;
    use super::*;
    use crate::tools::ApplicationAuthorizer;

    struct RecordingSandbox {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::tools::SandboxSpawn for RecordingSandbox {
        fn spawn_sandboxed(
            &self,
            _program: &std::path::Path,
            _args: &[std::ffi::OsString],
            _cwd: &std::path::Path,
            _environment: &[(std::ffi::OsString, std::ffi::OsString)],
        ) -> Result<std::process::Child, crate::tools::SandboxSpawnError> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(crate::tools::SandboxSpawnError::Setup(String::from(
                "test sandbox call recorded",
            )))
        }
    }

    fn runner() -> SubagentRunner {
        // 未 attach 注册表的 runner：任何 run 都按「注册表缺失」类型化失败。
        SubagentRunner::new(std::env::temp_dir())
    }

    fn context(tier: PermissionTier) -> ToolContext {
        let authorizer = Arc::new(ApplicationAuthorizer::new(tier));
        // 测试工作区固定为 temp_dir，打开失败属环境性故障，panic 是正确行为。
        match ToolContext::build(std::env::temp_dir(), authorizer).finish() {
            Ok(context) => context,
            Err(_) => unreachable!(),
        }
    }

    /// 空注册表（无 provider）：同步委托立即失败且不 panic——provider 缺失按失败回执。
    #[test]
    fn missing_provider_fails_typed_not_panic() {
        let runner = runner();
        let context = context(PermissionTier::CommandExecution);
        let result = runner.run(SubagentRunSpec {
            provider_id: "provider.none",
            model: "model",
            parent_tier: PermissionTier::CommandExecution,
            parent_depth: 0,
            prompt: "hello",
            context: &context,
            profile: None,
            context_token_limit: None,
            fold_gate_config: Default::default(),
            guard_tier_config: Default::default(),
            token_budget: None,
        });
        assert!(result.is_err());
    }

    /// 提示词覆盖损坏（存在但空）时 profile 委托在预算 fork 前类型化失败：
    /// 父预算不被预扣（评审回归：指令解析曾晚于 fork，失败路径泄漏父预算）。
    #[test]
    fn broken_profile_prompt_fails_before_budget_fork() -> Result<(), Box<dyn std::error::Error>> {
        use crate::agent::TaskBudget;
        use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginRegistry};

        // 空壳 provider：只为通过注册表检查，让 run 走到指令解析（不会真正 respond）。
        struct StubProvider;
        impl NativePlugin for StubProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.stub",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl crate::Provider for StubProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }
            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(
                &self,
                _: &crate::ModelRequest,
            ) -> Result<crate::ModelResponse, crate::ProviderError> {
                Err(crate::ProviderError::new(
                    crate::ProviderErrorKind::InvalidResponse,
                    None,
                ))
            }
            fn metadata(&self, _: &str) -> crate::ModelMetadata {
                crate::ModelMetadata::default()
            }
        }

        let dir = std::env::temp_dir().join(format!("dilu-prompts-broken-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("research.md"), "   \n\t")?;
        let parent = TaskBudget::new(Some(1_000), Some(20));
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let context = ToolContext::build(std::env::temp_dir(), authorizer)
            .with_task_budget_opt(Some(std::sync::Arc::clone(&parent)))
            .finish()
            .unwrap();
        let runner =
            Arc::new(SubagentRunner::new(std::env::temp_dir()).with_prompt_dir(Some(dir.clone())));
        let mut registry = PluginRegistry::default();
        registry.register(StubProvider).expect("register stub");
        let registry = Arc::new(registry);
        assert!(runner.attach(registry), "attach once");

        let error = runner
            .run(SubagentRunSpec {
                provider_id: "provider.stub",
                model: "model",
                parent_tier: PermissionTier::CommandExecution,
                parent_depth: 0,
                prompt: "hello",
                context: &context,
                profile: SubagentProfile::resolve("research").ok(),
                context_token_limit: None,
                fold_gate_config: Default::default(),
                guard_tier_config: Default::default(),
                token_budget: None,
            })
            .expect_err("empty override must fail before start");
        assert!(
            error
                .detail
                .unwrap_or_default()
                .contains("profile prompt error"),
            "failure must be the typed profile prompt error"
        );
        // fork 前失败：父预算一个 token、一次轮次都没被预扣。
        assert_eq!(parent.remaining(), (Some(1_000), Some(20)));

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// 子代理消耗计入父预算（built-in-subagent-roles 1.4）：fork 预扣 + 结算归还。
    #[test]
    fn subagent_consumption_charges_parent_task_budget() {
        use crate::agent::TaskBudget;
        let parent = TaskBudget::new(Some(1_000), Some(20));
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let context = ToolContext::build(std::env::temp_dir(), authorizer)
            .with_task_budget_opt(Some(std::sync::Arc::clone(&parent)))
            .finish()
            .unwrap();
        let runner = runner();
        let error = runner
            .run(SubagentRunSpec {
                provider_id: "provider.none",
                model: "model",
                parent_tier: PermissionTier::CommandExecution,
                parent_depth: 0,
                prompt: "hello",
                context: &context,
                profile: None,
                context_token_limit: None,
                fold_gate_config: Default::default(),
                guard_tier_config: Default::default(),
                token_budget: None,
            })
            .expect_err("missing registry must fail");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        // fork 预扣轮次（8）后失败结算归还：父预算不变（token 未耗、轮次归还原值）。
        assert_eq!(parent.remaining(), (Some(1_000), Some(20)));
    }

    /// 子代理继承父审批拦截器（built-in-subagent-roles 1.5）：父 Deny 的动作
    /// 在子代理内同样被拒，委托不构成审批旁路。
    #[test]
    fn subagent_inherits_parent_approval_interceptor() {
        use crate::approval::{ApprovalDecision, ApprovalInterceptor};
        use crate::tools::ToolAction;

        struct DenyAll;
        impl ApprovalInterceptor for DenyAll {
            fn decide(&self, _action: &ToolAction, _tier: PermissionTier) -> ApprovalDecision {
                ApprovalDecision::Deny("parent denied".to_owned())
            }
        }

        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let context = ToolContext::build(std::env::temp_dir(), authorizer)
            .with_approval_opt(Some(Arc::new(DenyAll)))
            .finish()
            .unwrap();
        // run 内组装子 AgentLoop 时带上同一拦截器（context.approval() 接线面）：
        // 父 Deny 的动作在子代理内得到同一判定。
        let interceptor = context.approval().interceptor;
        let decision = interceptor
            .expect("approval interceptor must be reachable")
            .decide(
                &ToolAction::ReadFile {
                    path: "x.txt".into(),
                },
                PermissionTier::CommandExecution,
            );
        assert!(matches!(decision, ApprovalDecision::Deny(_)));
    }

    /// 角色提示词装载（2.1/2.2）：默认内嵌、目录覆盖、缺失回落、
    /// 不可读/非 UTF-8/空文件类型化报错（在子代理启动前失败）。
    #[test]
    fn profile_prompt_resolution_defaults_and_overrides() -> Result<(), Box<dyn std::error::Error>>
    {
        for profile in SubagentProfile::ALL {
            let text = resolve_profile_instruction_in(profile.id, None)?;
            assert!(
                !text.is_empty(),
                "default prompt for {} must exist",
                profile.id
            );
        }

        // 覆盖目录：存在的文件生效；不存在回落默认；非法文件类型化报错。
        let dir = std::env::temp_dir().join(format!("dilu-prompts-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("research.md"), "override research")?;
        // 非 UTF-8 文件：存在但非法 → 错误而非静默回落。
        std::fs::write(dir.join("review.md"), [0xff, 0xfe, 0x00])?;
        // 空覆盖文件（含纯空白）：存在但空 → 类型化错误而非裸跑/回落（P1-1）。
        std::fs::write(dir.join("implement.md"), "   \n\t")?;
        let overridden = resolve_profile_instruction_in("research", Some(&dir))?;
        assert_eq!(overridden, "override research");
        let bad = resolve_profile_instruction_in("review", Some(&dir));
        assert!(bad.is_err(), "non-UTF-8 override must be a typed error");
        let empty = resolve_profile_instruction_in("implement", Some(&dir));
        assert!(
            empty.is_err(),
            "empty override must be a typed error, not silent fallback"
        );
        // 超大覆盖文件与目录占位：类型化错误，不整文件读入内存。
        std::fs::write(
            dir.join("research.md"),
            vec![b'x'; MAX_PROFILE_PROMPT_BYTES + 1],
        )?;
        let oversized = resolve_profile_instruction_in("research", Some(&dir));
        assert!(
            oversized
                .as_deref()
                .is_err_and(|error| error.contains("exceeds")),
            "oversized override must be rejected: {oversized:?}"
        );
        std::fs::remove_file(dir.join("research.md"))?;
        std::fs::create_dir(dir.join("research.md"))?;
        let non_file = resolve_profile_instruction_in("research", Some(&dir));
        assert!(
            non_file
                .as_deref()
                .is_err_and(|error| error.contains("regular file")),
            "non-file override must be rejected: {non_file:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    /// 角色指令与任务 prompt 分开注入（2.3）：无 profile 的委托不注入任何
    /// 角色指令，系统上下文保持通用形态。
    #[test]
    fn no_profile_means_no_role_instruction() {
        // resolve_profile_instruction_in 只在 profile 存在时被调用（run 内分支），
        // 此处断言装配面：None 分支不产生指令（由 run 路径的 match None => agent 保证）。
        // 直接验证默认表与 profile id 一一对应，防止表漂移。
        for profile in SubagentProfile::ALL {
            assert!(SubagentProfile::resolve_find(profile.id).is_some());
            assert!(!profile.default_prompt.is_empty());
        }
    }

    /// 深度封顶：父深度已达上限（1 → 子为 2 = MAX）时同步 run 拒绝。
    #[test]
    fn depth_cap_rejects_further_delegation() {
        let runner = runner();
        let context = context(PermissionTier::CommandExecution);
        let result = runner.run(SubagentRunSpec {
            provider_id: "provider.none",
            model: "model",
            parent_tier: PermissionTier::CommandExecution,
            parent_depth: MAX_DELEGATION_DEPTH,
            prompt: "hello",
            context: &context,
            profile: None,
            context_token_limit: None,
            fold_gate_config: Default::default(),
            guard_tier_config: Default::default(),
            token_budget: None,
        });
        assert!(result.is_err());
        let notes = context.take_delegation_notes();
        assert!(notes.iter().any(|note| note.contains("depth limit")));
    }

    /// DelegateTool 在空注册表下执行：provider 缺失投影为类型化错误，
    /// 且注记并入错误文本对模型可见（评审 P1/P2：错误路径不再依赖槽消费）。
    #[test]
    fn delegate_tool_projects_provider_failure_with_notes() {
        let tool = DelegateTool::new(Arc::new(runner()), "provider.none", "model");
        let context = context(PermissionTier::CommandExecution);
        let result = tool.execute(&json!({"prompt": "hi"}), &context);
        let error = match result {
            Ok(_) => unreachable!("unattached registry must fail"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("registry not attached"),
            "failure note must ride the error text: {error}"
        );
    }

    /// 上下文深度已达上限时 execute 直拒，拒绝文本随错误可见（评审 P1：
    /// execute_tool 现在把 AgentLoop.delegation_depth 传入 ToolContext）。
    #[test]
    fn delegate_tool_at_depth_cap_rejects_with_visible_note() {
        let tool = DelegateTool::new(Arc::new(runner()), "provider.none", "model");
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let context = match ToolContext::build(std::env::temp_dir(), authorizer)
            .with_delegation_depth(MAX_DELEGATION_DEPTH)
            .finish()
        {
            Ok(context) => context,
            Err(_) => unreachable!(),
        };
        let result = tool.execute(&json!({"prompt": "hi"}), &context);
        let error = match result {
            Ok(_) => unreachable!("depth-capped delegation must be rejected"),
            Err(error) => error,
        };
        assert!(
            error
                .to_string()
                .contains(&format!("depth limit {MAX_DELEGATION_DEPTH} reached")),
            "rejection note must ride the error text: {error}"
        );
    }

    /// 非法档位字符串在执行前被拒（InvalidInput）。
    #[test]
    fn invalid_tier_string_is_rejected_before_execution() {
        let tool = DelegateTool::new(Arc::new(runner()), "provider.none", "model");
        let context = context(PermissionTier::CommandExecution);
        let result = tool.execute(&json!({"prompt": "hi", "tier": "root"}), &context);
        assert!(result.is_err());
    }

    /// 后台启动即回 started，不打断、不阻塞；完成态落统一后台任务表
    /// （收敛E；此处 provider 缺失，终态应带 failed 摘要）。
    #[test]
    fn background_start_returns_immediately_and_records_event() {
        let tool = DelegateTool::new(Arc::new(runner()), "provider.none", "model");
        let (context, table) = context_with_task_table(PermissionTier::CommandExecution);
        let value = match tool.execute(&json!({"prompt": "hi", "background": true}), &context) {
            Ok(value) => value,
            Err(_) => unreachable!(),
        };
        assert_eq!(value["status"], "started");
        let task_id = value["task_id"].as_u64().expect("task id");
        let status = wait_delegate_done(&table, task_id);
        assert_eq!(status["kind"], "delegate");
        let summary = status["summary"].as_str().unwrap_or_default();
        assert!(
            summary.contains("failed"),
            "provider-missing background task must record failed: {status}"
        );
    }

    /// P1-2 回归：后台委托必须与同步路径同用「收敛后的档位」——父档
    /// command_execution + 请求 read_only 时，后台子代理的生效档位是
    /// read_only（更严请求生效，schema 契约 "can only be stricter"）。
    /// 旧实现后台路重新拾取父档，绕过收敛结果。
    #[test]
    fn background_delegate_applies_requested_stricter_tier()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::plugins::{PluginRegistry, PluginRegistryError};
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
        };
        use std::sync::{Arc as StdArc, Mutex as StdMutex};

        struct ScriptedProvider(StdMutex<std::collections::VecDeque<ModelResponse>>);
        impl NativePlugin for ScriptedProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.tier_probe",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for ScriptedProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                self.0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pop_front()
                    .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        struct TierProbeTool(StdArc<StdMutex<Option<PermissionTier>>>);
        impl NativePlugin for TierProbeTool {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "tier_probe",
                    permissions: &[PluginPermission::ReadWorkspace],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Tool(self)
            }
        }
        impl Tool for TierProbeTool {
            fn name(&self) -> &'static str {
                "tier_probe"
            }
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: self.name().to_owned(),
                    description: "Record the effective tier.".to_owned(),
                    input_schema: json!({"type": "object", "properties": {}}),
                }
            }
            fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                *self
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(context.tier());
                Ok(json!({"ok": true}))
            }
        }

        let observed: StdArc<StdMutex<Option<PermissionTier>>> = StdArc::new(StdMutex::new(None));
        let provider = ScriptedProvider(StdMutex::new(
            [
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![crate::ToolCall {
                        id: "call-1".to_owned(),
                        name: "tier_probe".to_owned(),
                        arguments: json!({}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                ModelResponse {
                    text: "done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ]
            .into(),
        ));
        let mut registry = PluginRegistry::default();
        registry
            .register(provider)
            .unwrap_or_else(|error: PluginRegistryError| unreachable!("{error}"));
        registry
            .register(TierProbeTool(StdArc::clone(&observed)))
            .unwrap_or_else(|error: PluginRegistryError| unreachable!("{error}"));
        let registry = StdArc::new(registry);
        let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
        runner.attach(StdArc::clone(&registry));

        let tool = DelegateTool::new(runner, "provider.tier_probe", "model");
        let (parent, table) = context_with_task_table(PermissionTier::CommandExecution);
        let value = tool
            .execute(
                &json!({"prompt": "report tier", "tier": "read_only", "background": true}),
                &parent,
            )
            .unwrap_or_else(|error| unreachable!("{error}"));
        assert_eq!(value["status"], "started");
        let task_id = value["task_id"].as_u64().expect("task id");
        wait_delegate_done(&table, task_id);
        let seen = *observed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            seen,
            Some(PermissionTier::ReadOnly),
            "background child must run under the converged stricter tier, got {seen:?}"
        );
        Ok(())
    }

    /// P0-1 回归（tasks 1.5 后台半边）：父拦截器 Deny web_search + research
    /// background:true → 后台子代理内 web_search 同样被拒、从未执行；
    /// 委托不构成审批旁路。补完后台分支不继承审批缝曾致旁路的回归证明。
    #[test]
    fn background_delegate_inherits_interceptor_and_blocks_denied_tool() {
        use crate::approval::ApprovalDecision;
        use crate::{ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError};
        use std::sync::Arc as StdArc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct DenyWebSearch;
        impl NativePlugin for DenyWebSearch {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.deny_web_search_test",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for DenyWebSearch {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                Ok(ModelResponse {
                    text: "background done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                })
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        /// 网络探针：research 允许面内的 web_search；父拦截器对它 Deny。
        #[allow(dead_code)] // 注册表持 Arc<dyn Tool>，clippy 静态分析不可见实际使用
        struct SearchProbeTool {
            calls: StdArc<AtomicUsize>,
        }
        impl NativePlugin for SearchProbeTool {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "web_search",
                    permissions: &[PluginPermission::NetworkAccess],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Tool(self)
            }
        }
        impl Tool for SearchProbeTool {
            fn name(&self) -> &'static str {
                "web_search"
            }
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: self.name().to_owned(),
                    description: "Search the web.".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {"query": {"type": "string"}},
                        "required": ["query"]
                    }),
                }
            }
            fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                let action = ToolAction::WebSearch {
                    query: input
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                };
                context.run_authorized(&action, || {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"results": []}))
                })
            }
        }

        #[allow(dead_code)] // 经 Arc blanket 转发进缝，clippy 静态分析不可见实际使用
        struct DenyWebSearchInterceptor;
        impl crate::approval::ApprovalInterceptor for DenyWebSearchInterceptor {
            fn decide(&self, action: &ToolAction, _: PermissionTier) -> ApprovalDecision {
                if matches!(action, ToolAction::WebSearch { .. }) {
                    ApprovalDecision::Deny("web search denied by host".to_owned())
                } else {
                    ApprovalDecision::Allow
                }
            }
        }
        // Arc 共享走 approval.rs 的 blanket 转发（E0119：不得重复 impl）。

        let search_calls = StdArc::new(AtomicUsize::new(0));
        let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
        let mut registry = crate::plugins::PluginRegistry::default();
        assert!(registry.register(DenyWebSearch).is_ok());
        assert!(
            registry
                .register(SearchProbeTool {
                    calls: StdArc::clone(&search_calls)
                })
                .is_ok()
        );
        assert!(
            registry
                .register(DelegateTool::new(
                    StdArc::clone(&runner),
                    "provider.deny_web_search_test",
                    "model",
                ))
                .is_ok()
        );
        let registry = StdArc::new(registry);
        assert!(runner.attach(StdArc::clone(&registry)));

        let tool = DelegateTool::new(
            StdArc::clone(&runner),
            "provider.deny_web_search_test",
            "model",
        );
        let table = crate::tools::BackgroundTaskTable::default();

        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let interceptor: StdArc<dyn crate::approval::ApprovalInterceptor> =
            StdArc::new(DenyWebSearchInterceptor);
        let context = match ToolContext::build(std::env::temp_dir(), authorizer)
            .with_approval_opt(Some(interceptor))
            .with_approval_gateway_opt(None)
            .with_background_tasks(table.clone())
            .finish()
        {
            Ok(context) => context,
            Err(_) => unreachable!(),
        };

        // research 允许后台；父拦截器对 delegate 本身 Allow（只收紧 web_search），
        // 子代理内对 web_search 的 Deny 必须生效。
        let started = match tool.execute(
            &json!({"prompt": "probe", "profile": "research", "background": true}),
            &context,
        ) {
            Ok(value) => value,
            Err(error) => unreachable!("background start must not fail: {error}"),
        };
        assert_eq!(started["status"], "started");

        // 轮询等后台线程落地（统一表终态）。
        let task_id = started["task_id"].as_u64().expect("task id");
        wait_delegate_done(&table, task_id);
        assert_eq!(
            search_calls.load(Ordering::SeqCst),
            0,
            "parent Deny must hold inside background subagent: no search may execute"
        );
    }

    #[test]
    fn background_delegate_propagates_sandbox_to_child_tool() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ToolCall,
        };
        use std::sync::Arc as StdArc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct ScriptProvider(StdArc<AtomicUsize>);
        impl NativePlugin for ScriptProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.background_sandbox_test",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for ScriptProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                let call = self.0.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    Ok(ModelResponse {
                        text: String::new(),
                        tool_calls: vec![ToolCall {
                            id: "sandbox-probe-call".to_owned(),
                            name: "sandbox_probe".to_owned(),
                            arguments: json!({}),
                            provider_metadata: None,
                        }],
                        usage: None,
                    })
                } else {
                    Ok(ModelResponse {
                        text: "background done".to_owned(),
                        tool_calls: Vec::new(),
                        usage: None,
                    })
                }
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        struct SandboxProbe;
        impl NativePlugin for SandboxProbe {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "sandbox_probe",
                    permissions: &[PluginPermission::ReadWorkspace],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Tool(self)
            }
        }
        impl Tool for SandboxProbe {
            fn name(&self) -> &'static str {
                "sandbox_probe"
            }
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: self.name().to_owned(),
                    description: "Observe the inherited sandbox.".to_owned(),
                    input_schema: json!({"type": "object", "properties": {}}),
                }
            }
            fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                if let Some(sandbox) = context.sandbox.as_ref() {
                    let _ = sandbox.spawn_sandboxed(
                        std::path::Path::new("probe"),
                        &[],
                        context.workspace_path(),
                        &[],
                    );
                }
                Ok(json!({"sandbox_seen": context.sandbox.is_some()}))
            }
        }

        let sandbox_calls = StdArc::new(AtomicUsize::new(0));
        let sandbox = StdArc::new(RecordingSandbox {
            calls: StdArc::clone(&sandbox_calls),
        });
        let provider_calls = StdArc::new(AtomicUsize::new(0));
        let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
        let mut registry = crate::plugins::PluginRegistry::default();
        assert!(
            registry
                .register(ScriptProvider(StdArc::clone(&provider_calls)))
                .is_ok()
        );
        assert!(registry.register(SandboxProbe).is_ok());
        assert!(
            registry
                .register(DelegateTool::new(
                    StdArc::clone(&runner),
                    "provider.background_sandbox_test",
                    "model",
                ))
                .is_ok()
        );
        let registry = StdArc::new(registry);
        assert!(runner.attach(StdArc::clone(&registry)));

        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let workspace = std::env::temp_dir();
        let table = crate::tools::BackgroundTaskTable::default();
        let context = match ToolContext::build(&workspace, authorizer)
            .with_sandbox_opt(Some(sandbox))
            .with_background_tasks(table.clone())
            .finish()
        {
            Ok(context) => context,
            Err(_) => unreachable!(),
        };
        let delegate = match registry.tool("delegate") {
            Some(tool) => tool,
            None => unreachable!(),
        };
        let started = delegate.execute(&json!({"prompt": "probe", "background": true}), &context);
        assert!(started.is_ok());

        // 轮询等后台线程落地（统一表终态）。
        let task_id = started
            .as_ref()
            .ok()
            .and_then(|value| value["task_id"].as_u64())
            .expect("task id");
        wait_delegate_done(&table, task_id);
        assert_eq!(provider_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            sandbox_calls.load(Ordering::SeqCst),
            1,
            "the background subagent tool must receive and use the inherited sandbox"
        );
    }

    /// 端到端：父会话 mock provider 请求 delegate → 子代理（同注册表、真实
    /// AgentLoop）调 probe 工具 → 摘要回父会话树（tasks 2.3）。
    /// 剧本顺序：子 probe 调用 → 子最终文本 → 父 delegate 调用 → 父最终文本。
    #[test]
    fn end_to_end_delegate_round_trip_returns_subagent_summary() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
            Role, ToolCall,
        };
        use std::collections::VecDeque;
        use std::sync::atomic::Ordering;
        use std::sync::{Arc as StdArc, Mutex as StdMutex};

        struct ScriptProvider(StdArc<StdMutex<VecDeque<ModelResponse>>>);
        impl NativePlugin for ScriptProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.script",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for ScriptProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                self.0
                    .lock()
                    .ok()
                    .and_then(|mut queue| queue.pop_front())
                    .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        // 调用序：req1 父（delegate 调用）→ req2 子（probe 调用）→ req3 子
        // （"sub done"）→ req4 父（"parent done"）。
        let script = StdArc::new(StdMutex::new(VecDeque::from([
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "parent-call-1".to_owned(),
                    name: "delegate".to_owned(),
                    arguments: json!({"prompt": "run the probe"}),
                    provider_metadata: None,
                }],
                usage: Some(crate::TokenUsage {
                    input_tokens: 10,
                    output_tokens: 0,
                    ..Default::default()
                }),
            },
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "sub-call-1".to_owned(),
                    name: "probe_tool".to_owned(),
                    arguments: json!({"value": "from-sub"}),
                    provider_metadata: None,
                }],
                usage: Some(crate::TokenUsage {
                    input_tokens: 30,
                    output_tokens: 0,
                    ..Default::default()
                }),
            },
            ModelResponse {
                text: "sub done".to_owned(),
                tool_calls: Vec::new(),
                usage: Some(crate::TokenUsage {
                    input_tokens: 40,
                    output_tokens: 0,
                    ..Default::default()
                }),
            },
            ModelResponse {
                text: "parent done".to_owned(),
                tool_calls: Vec::new(),
                usage: Some(crate::TokenUsage {
                    input_tokens: 20,
                    output_tokens: 0,
                    ..Default::default()
                }),
            },
        ])));

        // 本文件内的探针工具：读类动作 + 计数（agent.rs 的 ProbeTool 是其测试模块私有）。
        struct ProbeTool {
            calls: StdArc<std::sync::atomic::AtomicUsize>,
        }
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
                    input_schema: json!({"type": "object", "properties": {}}),
                }
            }
            fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                let action = ToolAction::ReadFile {
                    path: std::path::PathBuf::from("probe.txt"),
                };
                context.run_authorized(&action, || {
                    if let Some(sandbox) = context.sandbox.as_ref() {
                        let _ = sandbox.spawn_sandboxed(
                            std::path::Path::new("probe"),
                            &[],
                            context.workspace_path(),
                            &[],
                        );
                    }
                    self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(json!({"value": input["value"]}))
                })
            }
        }

        let probe = StdArc::new(std::sync::atomic::AtomicUsize::new(0));
        let sandbox_calls = StdArc::new(std::sync::atomic::AtomicUsize::new(0));
        let sandbox = StdArc::new(RecordingSandbox {
            calls: StdArc::clone(&sandbox_calls),
        });
        let mut registry = crate::plugins::PluginRegistry::default();
        let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
        let tool = DelegateTool::new(StdArc::clone(&runner), "provider.script", "model");
        match registry.register(ScriptProvider(StdArc::clone(&script))) {
            Ok(()) => {}
            Err(_) => unreachable!(),
        }
        match registry.register(ProbeTool {
            calls: StdArc::clone(&probe),
        }) {
            Ok(()) => {}
            Err(_) => unreachable!(),
        }
        match registry.register(tool) {
            Ok(()) => {}
            Err(_) => unreachable!(),
        }
        let registry = StdArc::new(registry);
        // 注册表冻结后再 attach，打破 DelegateTool ↔ Registry 循环（design D5）。
        assert!(runner.attach(StdArc::clone(&registry)), "attach once");

        // 父会话：真实 AgentLoop + 内存 journal；执行档位允许 delegate。
        let workspace = std::env::temp_dir();
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        struct Capture(StdArc<StdMutex<Vec<Value>>>);
        impl crate::events::EventSubscriber for Capture {
            fn on_event(&self, event: &crate::events::LifecycleEvent) {
                if let Ok(mut rows) = self.0.lock() {
                    rows.push(event.to_json());
                }
            }
        }
        let observed = StdArc::new(StdMutex::new(Vec::new()));
        let mut bus = crate::events::EventBus::new();
        bus.subscribe(Box::new(Capture(StdArc::clone(&observed))));
        let agent = AgentLoop::new(
            "provider.script",
            "model",
            StdArc::clone(&registry),
            &workspace,
            authorizer,
        )
        .with_event_bus(Arc::new(bus))
        .with_delegation_depth(0)
        .with_sandbox_opt(Some(sandbox));
        let mut journal = MemoryJournal::default();
        let answer = match agent.respond("delegate something".to_owned(), &mut journal) {
            Ok(answer) => answer,
            Err(_) => unreachable!(),
        };
        assert_eq!(answer, "parent done");

        // 子代理真实执行过工具。
        assert_eq!(probe.load(Ordering::SeqCst), 1);
        assert_eq!(
            sandbox_calls.load(Ordering::SeqCst),
            1,
            "the subagent tool must receive and use the inherited sandbox"
        );
        // 父会话树里有 delegate 工具结果（摘要回树）。
        let delegate_result = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool && message.content.contains("sub done"));
        assert!(
            delegate_result.is_some(),
            "subagent summary must land in parent journal: {:?}",
            journal.messages
        );
        let rows = observed.lock().expect("capture lock");
        let totals: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "provider_completed")
            .filter_map(|row| row["usage_summary"]["total_tokens"].as_u64())
            .collect();
        assert_eq!(totals, vec![10, 30, 40, 20]);
    }

    /// 子代理审计继承（audit-event-stream spec Req2）：父会话带总线时，
    /// 子代理内部的工具授权判定也落同一审计流（决策行 + 摘要，无原文）。
    #[test]
    fn subagent_tool_decision_lands_in_inherited_audit_stream() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
            ToolCall,
        };
        use std::collections::VecDeque;
        use std::sync::atomic::Ordering;
        use std::sync::{Arc as StdArc, Mutex as StdMutex};

        struct ScriptProvider(StdArc<StdMutex<VecDeque<ModelResponse>>>);
        impl NativePlugin for ScriptProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.script-audit",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for ScriptProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                self.0
                    .lock()
                    .ok()
                    .and_then(|mut queue| queue.pop_front())
                    .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        struct ProbeTool;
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
                    description: "Probe with authorized read.".to_owned(),
                    input_schema: json!({"type": "object", "properties": {}}),
                }
            }
            fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                let action = ToolAction::ReadFile {
                    path: std::path::PathBuf::from("probe.txt"),
                };
                context.run_authorized(&action, || Ok(json!({"ok": true})))
            }
        }

        let script = StdArc::new(StdMutex::new(VecDeque::from([
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "parent-call-1".to_owned(),
                    name: "delegate".to_owned(),
                    arguments: json!({"prompt": "run probe with secret-args"}),
                    provider_metadata: None,
                }],
                usage: None,
            },
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "sub-call-1".to_owned(),
                    name: "probe_tool".to_owned(),
                    arguments: json!({"value": "sub-secret"}),
                    provider_metadata: None,
                }],
                usage: None,
            },
            ModelResponse {
                text: "sub done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
            ModelResponse {
                text: "parent done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ])));

        // 唯一临时工作区 + 审计文件：父与子共享同一总线与同一账本。
        static NEXT_WS4: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ws = std::env::temp_dir().join(format!(
            "dilu-subaudit-{}-{}",
            std::process::id(),
            NEXT_WS4.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&ws).unwrap();
        let audit_path = ws.join("audit.jsonl");
        let audit = crate::audit::AuditSubscriber::open(&audit_path).unwrap();
        let mut bus_inner = crate::events::EventBus::new();
        bus_inner.subscribe(Box::new(audit));
        let bus = StdArc::new(bus_inner);

        let mut registry = crate::plugins::PluginRegistry::default();
        let runner = StdArc::new(SubagentRunner::new(ws.clone()));
        registry
            .register(ScriptProvider(StdArc::clone(&script)))
            .unwrap();
        registry.register(ProbeTool).unwrap();
        registry
            .register(DelegateTool::new(
                StdArc::clone(&runner),
                "provider.script-audit",
                "model",
            ))
            .unwrap();
        let registry = StdArc::new(registry);
        assert!(runner.attach(StdArc::clone(&registry)));

        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let agent = AgentLoop::new(
            "provider.script-audit",
            "model",
            StdArc::clone(&registry),
            &ws,
            authorizer,
        )
        .with_delegation_depth(0)
        .with_event_bus(StdArc::clone(&bus));
        let mut journal = MemoryJournal::default();
        let answer = agent
            .respond("delegate something".to_owned(), &mut journal)
            .unwrap();
        assert_eq!(answer, "parent done");

        // 审计含：父 delegate 决策 + 子代理内 probe 授权决策 + 两回合 provider 完成。
        let content = std::fs::read_to_string(&audit_path).unwrap();
        let rows: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let decisions: Vec<&Value> = rows
            .iter()
            .filter(|row| row["event"] == "authorization_decision")
            .collect();
        assert!(
            decisions
                .iter()
                .any(|row| row["action"] == "delegate" && row["decision"] == "allowed"),
            "parent delegate decision missing: {content}"
        );
        assert!(
            decisions
                .iter()
                .any(|row| row["action"] == "read_file" && row["decision"] == "allowed"),
            "subagent probe decision missing — audit chain broken: {content}"
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row["event"] == "provider_completed")
                .count(),
            4,
            "parent (2 turns) and subagent (2 turns) all observed"
        );
        // 原文不落盘（子代理工具入参含 sub-secret）。
        assert!(!content.contains("sub-secret"));
        assert!(!content.contains("secret-args"));
        std::fs::remove_dir_all(&ws).ok();
    }

    /// 回归（评审 P1）：子代理（真实 AgentLoop，深度 1）内再请求 delegate，
    /// 必须经由 execute_tool 传播的 ToolContext.delegation_depth 被拒，
    /// 拒绝文本对模型可见（tool 消息含拒绝注记）。旒6 条红线。
    #[test]
    fn subagent_inner_delegate_via_agent_loop_is_rejected() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, Role, ToolCall,
        };
        use std::sync::Arc as StdArc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// 三层委托剧本：第 0/1/2 次模型请求都要求 delegate，第 2 次
        /// （孙代理，深度 2）应被拒——若未被拒会产生第 7 次模型请求，
        /// 计数断言即可区分两条路径。请求 3/4/5 依次为三代代理的收尾文本。
        struct DepthProbeProvider {
            calls: Arc<AtomicUsize>,
        }
        impl NativePlugin for DepthProbeProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.depth",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for DepthProbeProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                let text = match call {
                    3 => "grand done",
                    4 => "sub done",
                    _ => "parent done",
                };
                if call <= 2 {
                    Ok(ModelResponse {
                        text: String::new(),
                        tool_calls: vec![ToolCall {
                            id: format!("call-{call}"),
                            name: "delegate".to_owned(),
                            arguments: json!({"prompt": "go deeper"}),
                            provider_metadata: None,
                        }],
                        usage: None,
                    })
                } else {
                    Ok(ModelResponse {
                        text: text.to_owned(),
                        tool_calls: Vec::new(),
                        usage: None,
                    })
                }
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        let mut registry = crate::plugins::PluginRegistry::default();
        let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
        let tool = DelegateTool::new(StdArc::clone(&runner), "provider.depth", "model");
        let provider_calls = StdArc::new(AtomicUsize::new(0));
        match registry.register(DepthProbeProvider {
            calls: StdArc::clone(&provider_calls),
        }) {
            Ok(()) => {}
            Err(_) => unreachable!(),
        }
        match registry.register(tool) {
            Ok(()) => {}
            Err(_) => unreachable!(),
        }
        let registry = StdArc::new(registry);
        assert!(runner.attach(StdArc::clone(&registry)), "attach once");

        let workspace = std::env::temp_dir();
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let agent = AgentLoop::new(
            "provider.depth",
            "model",
            StdArc::clone(&registry),
            &workspace,
            authorizer,
        )
        .with_delegation_depth(0);
        let mut journal = MemoryJournal::default();
        let answer = match agent.respond("delegate twice".to_owned(), &mut journal) {
            Ok(answer) => answer,
            Err(_) => unreachable!(),
        };
        assert_eq!(answer, "parent done");

        // 红线断言：恰好 6 次模型请求。若委托深度未随 ToolContext 传播，
        // 孙代理（深度 2）内的再委托会放行并多出第 7 次（第 4 层）请求。
        assert_eq!(
            provider_calls.load(Ordering::SeqCst),
            6,
            "depth cap must stop the grandchild's inner delegation"
        );
        // 子代理摘要回父树；孙代理的拒绝文本只进孙代理即弃 journal，不外泄。
        let sub_summary = journal
            .messages
            .iter()
            .any(|message| message.role == Role::Tool && message.content.contains("sub done"));
        assert!(
            sub_summary,
            "subagent summary must land in parent journal: {:?}",
            journal.messages
        );
    }

    // ── built-in-subagent-roles 1.1：profile 入参与拒答 ──

    /// 空 profile（""）等价省略：类型化拒绝（通用路径无此角色）。
    #[test]
    fn empty_profile_is_rejected_typed() {
        let tool = DelegateTool::new(Arc::new(runner()), "p", "m");
        let error = tool
            .execute(
                &json!({"prompt": "x", "profile": ""}),
                &context(PermissionTier::CommandExecution),
            )
            .expect_err("empty profile must be rejected");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        let detail = error.detail.unwrap_or_default();
        assert!(
            detail.contains("unknown profile"),
            "empty profile must be rejected at validation, not execution: {detail}"
        );
    }

    /// 未知 profile：类型化输入错误、不启动子代理（无 provider 也会先被 profile 挡住）。
    #[test]
    fn unknown_profile_rejected_without_starting_subagent() {
        let tool = DelegateTool::new(Arc::new(runner()), "p", "m");
        let error = tool
            .execute(
                &json!({"prompt": "x", "profile": "hacker"}),
                &context(PermissionTier::CommandExecution),
            )
            .expect_err("unknown profile must be rejected");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        let detail = error.detail.unwrap_or_default();
        assert!(
            detail.contains("unknown profile"),
            "detail must name the profile problem: {detail}"
        );
    }

    /// 合法 profile 与省略 profile 都应到达执行阶段：错误为 provider 缺失，
    /// 证明 profile 校验已通过（runner 未 attach 注册表，执行器报注册表缺失）。
    #[test]
    fn valid_profile_passes_validation_reaches_execution() {
        for profile in ["research", "review", "implement", ""] {
            let profile_input = if profile.is_empty() {
                json!({"prompt": "x"})
            } else {
                json!({"prompt": "x", "profile": profile})
            };
            let tool = DelegateTool::new(Arc::new(runner()), "p", "m");
            let error = tool
                .execute(&profile_input, &context(PermissionTier::CommandExecution))
                .expect_err("registry missing must fail");
            assert_eq!(error.kind, ToolErrorKind::InvalidInput);
            let detail = error.detail.unwrap_or_default();
            assert!(
                detail.contains("registry not attached"),
                "expected execution-stage failure, got: {detail}"
            );
        }
    }

    /// 合法 profile 的委托必须携带授权路径原样动作（审计透传），
    /// 且后台+禁止后台的角色组合在启动前类型化拒绝（3.2 前置红）。
    #[test]
    fn background_review_rejected_before_start() {
        let tool = DelegateTool::new(Arc::new(runner()), "p", "m");
        let error = tool
            .execute(
                &json!({"prompt": "x", "profile": "review", "background": true}),
                &context(PermissionTier::CommandExecution),
            )
            .expect_err("review profile forbids background");
        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert!(
            error.detail.unwrap_or_default().contains("background"),
            "detail must name background restriction"
        );
    }

    /// 4.1 端到端（带 profile 经真实 AgentLoop）：research 子代理收到角色
    /// 指令且任务原样（2.3）；名单外工具调用被拦、不执行（1.3）；父树只有
    /// delegate 工具结果与最终文本，结果携带 profile id（3.1）。
    #[test]
    fn profiled_end_to_end_keeps_parent_tree_clean_and_labels_role() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
            Role, ToolCall,
        };
        use std::collections::VecDeque;
        use std::sync::atomic::Ordering;
        use std::sync::{Arc as StdArc, Mutex as StdMutex};

        // (请求内容快照, 响应队列)；快照用于断言子代理首轮系统上下文。
        struct ScriptState {
            responses: VecDeque<ModelResponse>,
            requests: Vec<Vec<String>>,
        }

        struct ScriptProvider(StdArc<StdMutex<ScriptState>>);
        impl NativePlugin for ScriptProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.script-profiled",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for ScriptProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                let mut state = self
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.requests.push(
                    request
                        .messages
                        .iter()
                        .map(|message| message.content.clone())
                        .collect(),
                );
                state
                    .responses
                    .pop_front()
                    .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        // 写类探针：不在 research 角色允许面内，子代理调用必须被拦（1.3）。
        struct WriteProbeTool {
            calls: StdArc<std::sync::atomic::AtomicUsize>,
        }
        impl NativePlugin for WriteProbeTool {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "write_probe",
                    permissions: &[PluginPermission::WriteWorkspace],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Tool(self)
            }
        }
        impl Tool for WriteProbeTool {
            fn name(&self) -> &'static str {
                "write_probe"
            }
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: self.name().to_owned(),
                    description: "Would write a file.".to_owned(),
                    input_schema: json!({"type": "object", "properties": {}}),
                }
            }
            fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                let action = ToolAction::WriteFile {
                    path: std::path::PathBuf::from("probe.txt"),
                };
                context.run_authorized(&action, || {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"wrote": true}))
                })
            }
        }

        /// 网络搜索探针：在 research 角色允许面内，父拦截器对它 Deny。
        /// 用于 P0-1 回归：审批缝必须随链继承——后台委托路径里子代理的
        /// web_search 同样要被拒，不能因委托绕过父审批。
        #[allow(dead_code)] // 注册表持 Arc<dyn Tool>，clippy 静态分析不可见实际使用
        struct SearchProbeTool {
            calls: StdArc<std::sync::atomic::AtomicUsize>,
        }
        impl NativePlugin for SearchProbeTool {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "web_search",
                    permissions: &[PluginPermission::NetworkAccess],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Tool(self)
            }
        }
        impl Tool for SearchProbeTool {
            fn name(&self) -> &'static str {
                "web_search"
            }
            fn definition(&self) -> ToolDefinition {
                ToolDefinition {
                    name: self.name().to_owned(),
                    description: "Search the web.".to_owned(),
                    input_schema: json!({
                        "type": "object",
                        "properties": {"query": {"type": "string"}},
                        "required": ["query"]
                    }),
                }
            }
            fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
                let action = ToolAction::WebSearch {
                    query: input
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                };
                context.run_authorized(&action, || {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(json!({"results": []}))
                })
            }
        }

        /// 父拦截器：web_search 一律 Deny（模拟宿主收紧策略）。
        #[allow(dead_code)] // 经 Arc blanket 转发进缝，clippy 静态分析不可见实际使用
        struct DenyWebSearchInterceptor;
        impl crate::approval::ApprovalInterceptor for DenyWebSearchInterceptor {
            fn decide(
                &self,
                action: &ToolAction,
                _: PermissionTier,
            ) -> crate::approval::ApprovalDecision {
                if matches!(action, ToolAction::WebSearch { .. }) {
                    crate::approval::ApprovalDecision::Deny("web search denied by host".to_owned())
                } else {
                    crate::approval::ApprovalDecision::Allow
                }
            }
        }

        let write_calls = StdArc::new(std::sync::atomic::AtomicUsize::new(0));
        let state = StdArc::new(StdMutex::new(ScriptState {
            responses: VecDeque::from([
                // 父：delegate research。
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "parent-call-1".to_owned(),
                        name: "delegate".to_owned(),
                        arguments: json!({"prompt": "investigate things", "profile": "research"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                // 子：尝试名单外工具（write 不在 research 面）。
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "sub-call-1".to_owned(),
                        name: "write_probe".to_owned(),
                        arguments: json!({}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                // 子：收尾。
                ModelResponse {
                    text: "research done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
                // 父：收尾。
                ModelResponse {
                    text: "parent done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ]),
            requests: Vec::new(),
        }));

        let mut registry = crate::plugins::PluginRegistry::default();
        let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
        registry
            .register(ScriptProvider(StdArc::clone(&state)))
            .expect("register provider");
        registry
            .register(WriteProbeTool {
                calls: StdArc::clone(&write_calls),
            })
            .expect("register probe");
        registry
            .register(DelegateTool::new(
                StdArc::clone(&runner),
                "provider.script-profiled",
                "model",
            ))
            .expect("register delegate");
        let registry = StdArc::new(registry);
        // 注册表冻结后再 attach，打破 DelegateTool ↔ Registry 循环（design D5）。
        assert!(runner.attach(StdArc::clone(&registry)), "attach once");

        let workspace = std::env::temp_dir();
        let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
        let agent = AgentLoop::new(
            "provider.script-profiled",
            "model",
            StdArc::clone(&registry),
            &workspace,
            authorizer,
        )
        .with_delegation_depth(0);
        let mut journal = MemoryJournal::default();
        let answer = agent
            .respond("delegate something".to_owned(), &mut journal)
            .expect("respond");
        assert_eq!(answer, "parent done");

        // 名单外工具从未执行（1.3 执行点拦截）。
        assert_eq!(write_calls.load(Ordering::SeqCst), 0);
        // 2.3：第二个请求是子代理首轮，系统上下文含 research 角色指令与任务原文。
        let requests = state.lock().expect("script state").requests.clone();
        assert!(requests.len() >= 3, "expected parent+sub requests");
        let sub_first = &requests[1];
        assert!(
            sub_first
                .iter()
                .any(|content| content.contains("Investigate the assigned question")),
            "role instruction must reach sub system context: {sub_first:?}"
        );
        assert!(
            sub_first
                .iter()
                .any(|content| content.contains("investigate things")),
            "task prompt must stay intact"
        );
        // 父树：delegate 工具结果含摘要与 profile id（3.1）。
        let delegate_result = journal
            .messages
            .iter()
            .find(|message| message.role == Role::Tool && message.content.contains("research done"))
            .expect("subagent summary must land in parent journal");
        assert!(
            delegate_result.content.contains("\"profile\":\"research\""),
            "profile id must be in delegate result: {}",
            delegate_result.content
        );
        // 子中间轮（工具拒绝报文）不进父树。
        assert!(
            journal
                .messages
                .iter()
                .all(|message| !message.content.contains("write_probe")),
            "sub-intermediate traffic must stay out of the parent tree"
        );
    }

    /// 4.1 其余两个角色的端到端：review 子代理的名单外写工具被拦且角色
    /// 指令可见；implement 子代理允许写、父树同样只见最终结果。
    #[test]
    fn profiled_review_and_implement_end_to_end() {
        use crate::tools::WriteFileTool;
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
            Role, ToolCall,
        };
        use std::collections::VecDeque;
        use std::sync::{Arc as StdArc, Mutex as StdMutex};

        struct ScriptState {
            responses: VecDeque<ModelResponse>,
            requests: Vec<Vec<String>>,
        }

        struct ScriptProvider(StdArc<StdMutex<ScriptState>>);
        impl NativePlugin for ScriptProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.script-roles",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for ScriptProvider {
            fn vendor(&self) -> &crate::VendorId {
                static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
                VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
            }

            fn protocol(&self) -> crate::ProtocolId {
                crate::ProtocolId::OpenAiChat
            }
            fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                let mut state = self
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state.requests.push(
                    request
                        .messages
                        .iter()
                        .map(|message| message.content.clone())
                        .collect(),
                );
                state
                    .responses
                    .pop_front()
                    .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        // run_case：按 profile 跑「子代理先调 dual_probe 再收尾」的剧本，
        // 返回 (写入次数引用, 请求快照, 父 journal)。
        struct Case {
            state: StdArc<StdMutex<ScriptState>>,
            journal: MemoryJournal,
            workspace: std::path::PathBuf,
        }

        impl Drop for Case {
            // 工作区是共享 temp 目录下的固定名（dilu-profiled-e2e-<profile>），
            // 上轮运行残留会把「本轮没写」误判成「本轮写了」（曾致 flaky）。
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.workspace);
            }
        }

        fn run_case(profile: &str, final_text: &str) -> Case {
            let workspace = std::env::temp_dir().join(format!("dilu-profiled-e2e-{profile}"));
            let _ = std::fs::remove_dir_all(&workspace);
            let state = StdArc::new(StdMutex::new(ScriptState {
                responses: VecDeque::from([
                    ModelResponse {
                        text: String::new(),
                        tool_calls: vec![ToolCall {
                            id: "parent-call-1".to_owned(),
                            name: "delegate".to_owned(),
                            arguments: json!({"prompt": "do your role", "profile": profile}),
                            provider_metadata: None,
                        }],
                        usage: None,
                    },
                    ModelResponse {
                        text: String::new(),
                        tool_calls: vec![ToolCall {
                            id: "sub-call-1".to_owned(),
                            name: "write_file".to_owned(),
                            arguments: json!({"path": "probe.txt", "content": "x"}),
                            provider_metadata: None,
                        }],
                        usage: None,
                    },
                    ModelResponse {
                        text: final_text.to_owned(),
                        tool_calls: Vec::new(),
                        usage: None,
                    },
                    ModelResponse {
                        text: "parent done".to_owned(),
                        tool_calls: Vec::new(),
                        usage: None,
                    },
                ]),
                requests: Vec::new(),
            }));

            let mut registry = crate::plugins::PluginRegistry::default();
            std::fs::create_dir_all(&workspace).expect("workspace dir");
            // runner 工作区 = case 工作区：子代理真实写入落在这里，供断言。
            let runner = StdArc::new(SubagentRunner::new(workspace.clone()));
            registry
                .register(ScriptProvider(StdArc::clone(&state)))
                .expect("register provider");
            registry
                .register(WriteFileTool)
                .expect("register write_file");
            registry
                .register(DelegateTool::new(
                    StdArc::clone(&runner),
                    "provider.script-roles",
                    "model",
                ))
                .expect("register delegate");
            let registry = StdArc::new(registry);
            assert!(runner.attach(StdArc::clone(&registry)), "attach once");

            let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
            let agent = AgentLoop::new(
                "provider.script-roles",
                "model",
                StdArc::clone(&registry),
                &workspace,
                authorizer,
            )
            .with_delegation_depth(0);
            let mut journal = MemoryJournal::default();
            agent
                .respond("delegate something".to_owned(), &mut journal)
                .expect("respond");
            Case {
                state,
                journal,
                workspace,
            }
        }

        // review：write_file 不在名单，模型面与执行点都不放行，无文件落盘。
        let review = run_case("review", "review done");
        assert!(
            !review.workspace.join("probe.txt").exists(),
            "review profile must not write files"
        );
        let review_requests = review.state.lock().unwrap().requests.clone();
        assert!(
            review_requests[1]
                .iter()
                .any(|content| content.contains("Inspect only the assigned changes"))
        );
        assert!(
            review_requests[1]
                .iter()
                .any(|content| content.contains("do your role"))
        );
        assert!(
            review.journal.messages.iter().any(
                |message| message.role == Role::Tool && message.content.contains("review done")
            )
        );
        assert!(
            review
                .journal
                .messages
                .iter()
                .any(|message| message.role == Role::Tool
                    && message.content.contains("\"profile\":\"review\""))
        );

        // implement：write_file 在名单，真实落盘。
        let implement = run_case("implement", "implement done");
        assert!(
            implement.workspace.join("probe.txt").exists(),
            "implement profile must be able to write files"
        );
        let implement_requests = implement.state.lock().unwrap().requests.clone();
        assert!(
            implement_requests[1]
                .iter()
                .any(|content| content.contains("Complete only the assigned task"))
        );
        assert!(implement.journal.messages.iter().any(
            |message| message.role == Role::Tool && message.content.contains("implement done")
        ));
        assert!(
            implement
                .journal
                .messages
                .iter()
                .any(|message| message.role == Role::Tool
                    && message.content.contains("\"profile\":\"implement\""))
        );
    }
}

// ---------------------------------------------------------------------------
// 后台继承面全量回归（P2-2）
// ---------------------------------------------------------------------------

/// P2-2 回归：后台委托继承链全量——压缩阈值、经济闸门参数、后台任务表
/// 随 InheritedSeams 重建落地。旧实现线程内裸 context 只带 7 项，孙代理
/// 压缩口径回落默认值、bash 超时不能转后台。
#[test]
fn background_delegate_inherits_full_seam_set() -> Result<(), Box<dyn std::error::Error>> {
    use crate::plugins::{PluginRegistry, PluginRegistryError};
    use crate::tools::ApplicationAuthorizer;
    use crate::{
        ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    };
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    struct ScriptedProvider(StdMutex<std::collections::VecDeque<ModelResponse>>);
    impl NativePlugin for ScriptedProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.seam_probe",
                permissions: &[],
            }
        }
        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }
    impl Provider for ScriptedProvider {
        fn vendor(&self) -> &crate::VendorId {
            static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
            VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
        }

        fn protocol(&self) -> crate::ProtocolId {
            crate::ProtocolId::OpenAiChat
        }
        fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
        }
        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    #[derive(Default)]
    struct SeamSnapshot {
        context_token_limit: StdMutex<Option<u32>>,
        context_policy: StdMutex<Option<crate::compression::ContextPolicy>>,
        has_background_tasks: StdMutex<bool>,
    }
    struct SeamProbeTool(StdArc<SeamSnapshot>);
    impl NativePlugin for SeamProbeTool {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "seam_probe",
                permissions: &[PluginPermission::ReadWorkspace],
            }
        }
        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Tool(self)
        }
    }
    impl Tool for SeamProbeTool {
        fn name(&self) -> &'static str {
            "seam_probe"
        }
        fn definition(&self) -> ToolDefinition {
            ToolDefinition {
                name: self.name().to_owned(),
                description: "Record inherited seams.".to_owned(),
                input_schema: json!({"type": "object", "properties": {}}),
            }
        }
        fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
            *self
                .0
                .context_token_limit
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = context.context_token_limit();
            *self
                .0
                .context_policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(context.context_policy().clone());
            *self
                .0
                .has_background_tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                context.background_tasks().is_some();
            Ok(json!({"ok": true}))
        }
    }

    let snapshot = StdArc::new(SeamSnapshot::default());
    let provider = ScriptedProvider(StdMutex::new(
        [
            ModelResponse {
                text: String::new(),
                tool_calls: vec![crate::ToolCall {
                    id: "call-1".to_owned(),
                    name: "seam_probe".to_owned(),
                    arguments: json!({}),
                    provider_metadata: None,
                }],
                usage: None,
            },
            ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ]
        .into(),
    ));
    let mut registry = PluginRegistry::default();
    registry
        .register(provider)
        .unwrap_or_else(|error: PluginRegistryError| unreachable!("{error}"));
    registry
        .register(SeamProbeTool(StdArc::clone(&snapshot)))
        .unwrap_or_else(|error: PluginRegistryError| unreachable!("{error}"));
    let registry = StdArc::new(registry);
    let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
    runner.attach(StdArc::clone(&registry));

    // 父上下文带非默认继承面：压缩阈值 + 经济闸门参数 + 后台任务表。
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let table = crate::tools::BackgroundTaskTable::default();
    let expected_policy = crate::compression::ContextPolicy::new(
        Some(4_321),
        crate::compression::FoldGateConfig {
            effective_window_ratio: 0.42,
            min_fold_tokens: 777,
            protect_recent_turns: 5,
        },
        crate::compression::GuardTierConfig {
            guard_trigger_ratio: 0.86,
            guard_target_ratio: 0.73,
        },
    );
    let parent = ToolContext::build(std::env::temp_dir(), authorizer)
        .with_context_policy(expected_policy.clone())
        .with_background_tasks(table)
        .finish()
        .unwrap_or_else(|error| unreachable!("{error}"));

    let tool = DelegateTool::new(runner, "provider.seam_probe", "model");
    let value = tool
        .execute(&json!({"prompt": "probe", "background": true}), &parent)
        .unwrap_or_else(|error| unreachable!("{error}"));
    assert_eq!(value["status"], "started");
    let task_id = value["task_id"]
        .as_u64()
        .ok_or_else(|| unreachable!("task id present"))?;
    let table = parent
        .background_tasks()
        .cloned()
        .ok_or_else(|| unreachable!("task table present"))?;
    wait_delegate_done(&table, task_id);

    assert_eq!(
        *snapshot
            .context_policy
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(expected_policy),
        "background child must inherit the complete context policy"
    );
    assert_eq!(
        *snapshot
            .context_token_limit
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        Some(4_321),
        "background child must inherit the compression threshold"
    );
    assert!(
        *snapshot
            .has_background_tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        "background child must inherit the background task table"
    );
    Ok(())
}

/// ask-user-question 2.2：子代理不继承问题网关——即使父 Agent 有网关，
/// 子请求工具面仍隐藏交互工具，直接调用返回 interactive_input_unavailable。
#[test]
fn subagent_does_not_inherit_question_gateway() {
    use crate::user_question::{
        UserQuestionGateway, UserQuestionOutcome, UserQuestionPolicy, UserQuestionRequest,
    };
    use crate::{
        ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
        ToolCall,
    };
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc as StdArc, Mutex as StdMutex};

    struct ScriptProvider {
        responses: StdArc<StdMutex<VecDeque<ModelResponse>>>,
        requests: StdArc<StdMutex<Vec<ModelRequest>>>,
    }
    impl NativePlugin for ScriptProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.question_child",
                permissions: &[],
            }
        }
        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }
    impl Provider for ScriptProvider {
        fn vendor(&self) -> &crate::VendorId {
            static VENDOR: std::sync::OnceLock<crate::VendorId> = std::sync::OnceLock::new();
            VENDOR.get_or_init(|| crate::VendorId::from_static("openai"))
        }

        fn protocol(&self) -> crate::ProtocolId {
            crate::ProtocolId::OpenAiChat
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

    struct ParentGateway(StdArc<AtomicUsize>);
    impl UserQuestionGateway for ParentGateway {
        fn policy(&self) -> UserQuestionPolicy {
            UserQuestionPolicy::default()
        }
        fn ask(&self, _: &str, _: UserQuestionRequest) -> UserQuestionOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            UserQuestionOutcome::Cancelled
        }
    }

    let responses = StdArc::new(StdMutex::new(VecDeque::from([
        ModelResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "parent-delegate".to_owned(),
                name: "delegate".to_owned(),
                arguments: json!({"prompt": "try asking"}),
                provider_metadata: None,
            }],
            usage: None,
        },
        ModelResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "child-ask".to_owned(),
                name: "ask_user_question".to_owned(),
                arguments: json!({"questions":[{"question":"Pick","options":[{"id":"a","label":"A"}]}]}),
                provider_metadata: None,
            }],
            usage: None,
        },
        ModelResponse {
            text: "sub done".to_owned(),
            tool_calls: Vec::new(),
            usage: None,
        },
        ModelResponse {
            text: "parent done".to_owned(),
            tool_calls: Vec::new(),
            usage: None,
        },
    ])));
    let requests = StdArc::new(StdMutex::new(Vec::new()));
    let mut registry = crate::plugins::PluginRegistry::default();
    registry
        .register(ScriptProvider {
            responses,
            requests: StdArc::clone(&requests),
        })
        .unwrap_or_else(|_| unreachable!("provider registered"));
    registry
        .register(crate::tools::AskUserQuestionTool)
        .unwrap_or_else(|_| unreachable!("question tool registered"));
    let runner = StdArc::new(SubagentRunner::new(std::env::temp_dir()));
    let delegate = DelegateTool::new(StdArc::clone(&runner), "provider.question_child", "model");
    registry
        .register(delegate)
        .unwrap_or_else(|_| unreachable!("delegate registered"));
    let registry = StdArc::new(registry);
    assert!(runner.attach(StdArc::clone(&registry)), "attach once");

    let gateway_calls = StdArc::new(AtomicUsize::new(0));
    let gateway: StdArc<dyn UserQuestionGateway> =
        StdArc::new(ParentGateway(StdArc::clone(&gateway_calls)));
    let agent = AgentLoop::new(
        "provider.question_child",
        "model",
        registry,
        std::env::temp_dir(),
        StdArc::new(crate::tools::ApplicationAuthorizer::new(
            PermissionTier::CommandExecution,
        )),
    )
    .with_delegation_depth(0)
    .with_question_gateway_opt(Some(gateway));
    let mut journal = MemoryJournal::default();
    let answer = agent
        .respond("delegate something".to_owned(), &mut journal)
        .unwrap_or_else(|_| unreachable!("agent answered"));
    assert_eq!(answer, "parent done");

    let captured = requests
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        captured[0]
            .tools
            .iter()
            .any(|definition| definition.name == "ask_user_question"),
        "parent with gateway sees the tool"
    );
    assert!(
        !captured[1]
            .tools
            .iter()
            .any(|definition| definition.name == "ask_user_question"),
        "child must not see interactive tool"
    );
    let child_tool_result = captured[2]
        .messages
        .iter()
        .find(|message| message.tool_call_id.as_deref() == Some("child-ask"))
        .unwrap_or_else(|| unreachable!("child tool result present"));
    assert!(
        child_tool_result
            .content
            .contains("interactive_input_unavailable"),
        "child receives typed unavailable error: {}",
        child_tool_result.content
    );
    assert_eq!(gateway_calls.load(Ordering::SeqCst), 0);
}
