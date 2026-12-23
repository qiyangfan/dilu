//! 子代理委托（ADR-0018 / subagent-delegate change）。
//!
//! 子代理 = 受限 `AgentLoop`：内存 journal（不落盘）、工具次数 8 次封顶、
//! 委托深度 +1、档位只能比父会话严（只减不增，宪法 Article 6）。
//! 同步路径返回最终摘要；后台路径线程执行、回执进事件槽（design D3/D4）。

use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::Message;
use crate::agent::{AgentError, AgentJournal, AgentLoop};
use crate::compression::SummaryOverlay;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{
    MAX_DELEGATION_DEPTH, PermissionTier, Tool, ToolAction, ToolContext, ToolDefinition, ToolError,
    ToolErrorKind,
};

/// 子代理每回合工具次数上限（比主会话的 16 更紧，design D4）。
pub const SUBAGENT_TOOL_CALL_LIMIT: usize = 8;

/// 内存 journal：子代理轨迹不落盘，只有最终摘要回父会话树（design D2）。
#[derive(Default)]
pub struct MemoryJournal {
    messages: Vec<Message>,
}

impl AgentJournal for MemoryJournal {
    fn load_messages(&self) -> Result<Vec<Message>, AgentError> {
        Ok(self.messages.clone())
    }

    fn append_message(&mut self, message: &Message) -> Result<(), AgentError> {
        self.messages.push(message.clone());
        Ok(())
    }

    fn append_summary_overlay(&mut self, _overlay: &SummaryOverlay) -> Result<(), AgentError> {
        // 子代理回合极短，不触发压缩。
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
            overlays: Vec::new(),
        })
    }
}

/// 子代理执行器：持注册表与工作区，按判定面结果组装受限 AgentLoop。
/// 注册表延迟填充（attach）：DelegateTool 与其目标注册表互为循环引用，
/// 注册完成后再冻结（design D5）。
pub struct SubagentRunner {
    registry: Arc<std::sync::OnceLock<Arc<crate::plugins::PluginRegistry>>>,
    workspace: std::path::PathBuf,
}

impl SubagentRunner {
    pub fn new(workspace: std::path::PathBuf) -> Self {
        Self {
            registry: Arc::new(std::sync::OnceLock::new()),
            workspace,
        }
    }

    /// 冻结注册表；重复 attach 返回 False（首次生效）。
    pub fn attach(&self, registry: Arc<crate::plugins::PluginRegistry>) -> bool {
        self.registry.set(registry).is_ok()
    }

    fn registry(&self) -> Option<&crate::plugins::PluginRegistry> {
        self.registry.get().map(|arc| arc.as_ref())
    }

    /// 同步执行一次子代理回合，返回最终摘要文本。
    /// `delegation_depth` 是父上下文的深度；本子代理深度为其 +1。
    /// 深度达 `MAX_DELEGATION_DEPTH` 即拒（不再执行），返回类型化错误。
    pub fn run(
        &self,
        provider_id: &str,
        model: &str,
        parent_tier: PermissionTier,
        parent_depth: usize,
        prompt: &str,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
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
        let authorizer: &'static dyn crate::tools::ToolAuthorizer = Box::leak(Box::new(
            crate::tools::ApplicationAuthorizer::new(parent_tier),
        ));
        let agent = AgentLoop::new(provider_id, model, registry, &self.workspace, authorizer)
            .with_tool_call_limit(SUBAGENT_TOOL_CALL_LIMIT)
            .with_delegation_depth(subagent_depth)
            .with_sandbox_opt(context.sandbox.clone())
            // 语义缝随链继承（父开 LSP，子代理同源，行为不随深度漂移）。
            .with_symbol_enhancer_opt(context.symbol_enhancer().cloned());
        // 审计随链继承（audit-event-stream）：子代理授权判定同一总线同一账本，
        // 否则子代理内部读写执行审计全盲（spec Req2 每个判定 SHALL 留痕）。
        let agent = match context.event_bus() {
            Some(bus) => agent.with_event_bus(bus),
            None => agent,
        };

        let mut journal = MemoryJournal::default();
        let answer = agent
            .respond(prompt.to_owned(), &mut journal)
            .map_err(|error| {
                context.push_delegation_note(format!("subagent failed: {error}"));
                ToolError::new(ToolErrorKind::Io)
            })?;

        // 中间消息不入父树（design D2）：只回摘要。
        Ok(json!({
            "summary": answer,
            "depth": subagent_depth,
            "tier": format!("{parent_tier:?}"),
        }))
    }
}

/// `delegate` 工具：把 `ToolAction::Delegate` 请求映射为 SubagentRunner 执行。
pub struct DelegateTool {
    runner: Arc<SubagentRunner>,
    provider_id: String,
    model: String,
    /// 后台回执通道；None 时后台请求降级为同步执行（M1 最小形态）。
    background_sender: Option<Sender<u64>>,
    completed_events: Arc<Mutex<Vec<Value>>>,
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
            background_sender: None,
            completed_events: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// 接入后台回执通道（design D3）：任务 id 发给宿主事件泵。
    pub fn with_background_sender(mut self, sender: Sender<u64>) -> Self {
        self.background_sender = Some(sender);
        self
    }

    /// 取走全部已完成的子代理事件（下轮 respond 头部注入用）。
    pub fn take_completed_events(&self) -> Vec<Value> {
        match self.completed_events.lock() {
            Ok(mut events) => std::mem::take(&mut *events),
            Err(_) => Vec::new(),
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
                          returns only the final summary."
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
                    "background": {"type": "boolean", "description": "Run in background and notify later"}
                },
                "required": ["prompt"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let prompt = input
            .get("prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?
            .to_owned();
        let requested_tier = match input.get("tier").and_then(Value::as_str) {
            Some("read_only") => Some(PermissionTier::ReadOnly),
            Some("workspace_write") => Some(PermissionTier::WorkspaceWrite),
            Some("command_execution") => Some(PermissionTier::CommandExecution),
            Some(_) => return Err(ToolError::new(ToolErrorKind::InvalidInput)),
            None => None,
        };
        let background = input
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);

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

        let action = ToolAction::Delegate {
            prompt: prompt.clone(),
            tier: requested_tier,
            background,
        };

        if background {
            // 后台路径（design D3）：线程执行，回执进事件槽；打断不波及。
            let provider_id = self.provider_id.clone();
            let model = self.model.clone();
            let events = Arc::clone(&self.completed_events);
            let prompt = prompt.clone();
            let sender = self.background_sender.clone();
            let inherited_tier = context.tier();
            let parent_depth = context.delegation_depth();
            let inherited_sandbox = context.sandbox.clone();
            let workspace = self.runner.workspace.clone();
            let runner = Arc::clone(&self.runner);

            // 线程内自建 ToolContext（跨线程借用父上下文不可行）；深度与档位显式传值。
            // 语义缝克隆进线程（Arc 克隆，不借用父 context 引用）；
            // 审计总线同链继承（子代理内部判定同一账本）。
            let inherited_enhancer = context.symbol_enhancer().cloned();
            let inherited_bus = context.event_bus();
            std::thread::spawn(move || {
                let authorizer: &'static dyn crate::tools::ToolAuthorizer = Box::leak(Box::new(
                    crate::tools::ApplicationAuthorizer::new(inherited_tier),
                ));
                let agent_context = ToolContext::build(workspace, authorizer)
                    .with_delegation_depth(parent_depth)
                    .with_sandbox_opt(inherited_sandbox)
                    .with_symbol_enhancer_opt(inherited_enhancer)
                    .with_event_bus_opt(inherited_bus)
                    .finish();
                let agent_context = match agent_context {
                    Ok(context) => context,
                    Err(_) => {
                        if let Ok(mut events) = events.lock() {
                            events.push(json!({"status": "failed", "error": "workspace"}));
                        }
                        return;
                    }
                };
                let result = runner.run(
                    &provider_id,
                    &model,
                    inherited_tier,
                    parent_depth,
                    &prompt,
                    &agent_context,
                );
                let (task_id, event) = match result {
                    Ok(value) => {
                        let id = rand_task_id();
                        (
                            id,
                            json!({"task_id": id, "status": "completed", "summary": value["summary"]}),
                        )
                    }
                    Err(_) => {
                        let id = rand_task_id();
                        (id, json!({"task_id": id, "status": "failed"}))
                    }
                };
                if let Ok(mut pending) = events.lock() {
                    pending.push(event);
                }
                if let Some(sender) = sender {
                    let _ = sender.send(task_id);
                }
            });

            return Ok(json!({
                "status": "started",
                "background": true,
            }));
        }

        let value = match context.run_authorized(&action, || {
            self.runner.run(
                &self.provider_id,
                &self.model,
                tier,
                context.delegation_depth(),
                &prompt,
                context,
            )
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

fn rand_task_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    // delegate 测试用 unwrap/expect 断言装配与剧本推进，非生产路径。
    #![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
    use super::*;
    use crate::tools::ApplicationAuthorizer;

    struct RecordingSandbox {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl crate::tools::SandboxSpawn for RecordingSandbox {
        fn spawn_sandboxed(
            &self,
            _program: &std::path::Path,
            _args: &[String],
            _cwd: &std::path::Path,
            _environment: &[(String, String)],
        ) -> Result<std::process::Child, String> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err("test sandbox call recorded".to_owned())
        }
    }

    fn runner() -> SubagentRunner {
        // 未 attach 注册表的 runner：任何 run 都按「注册表缺失」类型化失败。
        SubagentRunner::new(std::env::temp_dir())
    }

    fn context(tier: PermissionTier) -> ToolContext<'static> {
        let authorizer: &'static ApplicationAuthorizer =
            Box::leak(Box::new(ApplicationAuthorizer::new(tier)));
        let path: &'static std::path::Path = Box::leak(std::env::temp_dir().into_boxed_path());
        // 测试工作区固定为 temp_dir，打开失败属环境性故障，panic 是正确行为。
        match ToolContext::build(path, authorizer).finish() {
            Ok(context) => context,
            Err(_) => unreachable!(),
        }
    }

    /// 空注册表（无 provider）：同步委托立即失败且不 panic——provider 缺失按失败回执。
    #[test]
    fn missing_provider_fails_typed_not_panic() {
        let runner = runner();
        let context = context(PermissionTier::CommandExecution);
        let result = runner.run(
            "provider.none",
            "model",
            PermissionTier::CommandExecution,
            0,
            "hello",
            &context,
        );
        assert!(result.is_err());
    }

    /// 深度封顶：父深度已达上限（1 → 子为 2 = MAX）时同步 run 拒绝。
    #[test]
    fn depth_cap_rejects_further_delegation() {
        let runner = runner();
        let context = context(PermissionTier::CommandExecution);
        let result = runner.run(
            "provider.none",
            "model",
            PermissionTier::CommandExecution,
            MAX_DELEGATION_DEPTH,
            "hello",
            &context,
        );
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
        let authorizer: &'static ApplicationAuthorizer = Box::leak(Box::new(
            ApplicationAuthorizer::new(PermissionTier::CommandExecution),
        ));
        let path: &'static std::path::Path = Box::leak(std::env::temp_dir().into_boxed_path());
        let context = match ToolContext::build(path, authorizer)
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

    /// 后台启动即回 started，不打断、不阻塞；完成事件落事件槽（此处 provider 缺失，
    /// 事件应为 failed）。
    #[test]
    fn background_start_returns_immediately_and_records_event() {
        let (sender, _receiver) = std::sync::mpsc::channel();
        let tool = DelegateTool::new(Arc::new(runner()), "provider.none", "model")
            .with_background_sender(sender);
        let context = context(PermissionTier::CommandExecution);
        let value = match tool.execute(&json!({"prompt": "hi", "background": true}), &context) {
            Ok(value) => value,
            Err(_) => unreachable!(),
        };
        assert_eq!(value["status"], "started");
        // 轮询等线程落地，固定 sleep 在慢环境易偶发红（评审 P2）。
        let mut events = Vec::new();
        for _ in 0..50 {
            events = tool.take_completed_events();
            if events.iter().any(|event| event["status"] == "failed") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            events.iter().any(|event| event["status"] == "failed"),
            "provider-missing background task must record failed: {events:?}"
        );
    }

    #[test]
    fn background_delegate_propagates_sandbox_to_child_tool() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderId,
            ToolCall,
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
            fn id(&self) -> ProviderId {
                ProviderId::OpenAiChat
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
            fn execute(&self, _: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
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

        let authorizer: &'static ApplicationAuthorizer = Box::leak(Box::new(
            ApplicationAuthorizer::new(PermissionTier::CommandExecution),
        ));
        let workspace = std::env::temp_dir();
        let context = match ToolContext::build(&workspace, authorizer)
            .with_sandbox_opt(Some(sandbox))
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

        for _ in 0..100 {
            let events = match registry
                .tool("delegate")
                .and_then(|tool| tool.as_delegate_tool())
            {
                Some(tool) => tool.take_completed_events(),
                None => Vec::new(),
            };
            if events.iter().any(|event| event["status"] == "completed") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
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
            ProviderId, Role, ToolCall,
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
            fn id(&self) -> ProviderId {
                ProviderId::OpenAiChat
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
                usage: None,
            },
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "sub-call-1".to_owned(),
                    name: "probe_tool".to_owned(),
                    arguments: json!({"value": "from-sub"}),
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
            fn execute(
                &self,
                input: &Value,
                context: &ToolContext<'_>,
            ) -> Result<Value, ToolError> {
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
        let authorizer: &'static ApplicationAuthorizer = Box::leak(Box::new(
            ApplicationAuthorizer::new(PermissionTier::CommandExecution),
        ));
        let agent = AgentLoop::new(
            "provider.script",
            "model",
            &registry,
            &workspace,
            authorizer,
        )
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
    }

    /// 子代理审计继承（audit-event-stream spec Req2）：父会话带总线时，
    /// 子代理内部的工具授权判定也落同一审计流（决策行 + 摘要，无原文）。
    #[test]
    fn subagent_tool_decision_lands_in_inherited_audit_stream() {
        use crate::{
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
            ProviderId, ToolCall,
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
            fn id(&self) -> ProviderId {
                ProviderId::OpenAiChat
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
            fn execute(&self, _: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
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

        let authorizer: &'static ApplicationAuthorizer = Box::leak(Box::new(
            ApplicationAuthorizer::new(PermissionTier::CommandExecution),
        ));
        let agent = AgentLoop::new("provider.script-audit", "model", &registry, &ws, authorizer)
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
            ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderId, Role,
            ToolCall,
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
            fn id(&self) -> ProviderId {
                ProviderId::OpenAiChat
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
        let authorizer: &'static ApplicationAuthorizer = Box::leak(Box::new(
            ApplicationAuthorizer::new(PermissionTier::CommandExecution),
        ));
        let agent = AgentLoop::new("provider.depth", "model", &registry, &workspace, authorizer)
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
}
