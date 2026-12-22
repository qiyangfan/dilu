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
use crate::tools::{
    BackgroundTaskTable, ContextControl, OverlayUpdate, ToolAuthorizer, ToolContext,
};
use crate::{Message, ModelRequest, ProviderError, Role};

pub const MAX_TOOL_CALLS_PER_TURN: usize = 16;

const SYSTEM_PROMPT: &str = "You are a coding agent working in the selected workspace. Use the available tools to inspect and change files. Follow tool permissions. Do not claim an action succeeded unless its tool result confirms it.";
const BUDGET_EXHAUSTED_MESSAGE: &str =
    "The tool-call budget for this turn is exhausted. Continue with a new prompt.";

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

pub struct AgentLoop<'a> {
    provider_id: String,
    model: String,
    registry: &'a PluginRegistry,
    workspace: PathBuf,
    authorizer: &'a dyn ToolAuthorizer,
    unpersisted_response: Mutex<Option<String>>,
    context_token_limit: Option<u32>,
    background_tasks: Option<BackgroundTaskTable>,
    interrupt_flag: Option<InterruptFlag>,
    context_control: Option<Arc<ContextControl>>,
    syntax_validator: Option<Arc<crate::syntax::SyntaxValidator>>,
}

impl<'a> AgentLoop<'a> {
    pub fn new(
        provider_id: impl Into<String>,
        model: impl Into<String>,
        registry: &'a PluginRegistry,
        workspace: impl AsRef<Path>,
        authorizer: &'a dyn ToolAuthorizer,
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
        }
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

    pub fn respond(
        &self,
        prompt: String,
        journal: &mut dyn AgentJournal,
    ) -> Result<String, AgentError> {
        if let Ok(mut response) = self.unpersisted_response.lock() {
            *response = None;
        }
        if journal.load_messages()?.is_empty() {
            let system = Message {
                role: Role::System,
                content: SYSTEM_PROMPT.to_owned(),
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

        // 回合开始前已触发打断：直接收尾，不发起模型请求。
        if self.interrupted() {
            return self.finish_interrupted(Vec::new(), journal);
        }

        let mut tool_calls_used = 0;
        loop {
            // 模型请求前的自然边界：打断即收尾，不再发请求。
            if self.interrupted() {
                return self.finish_interrupted(Vec::new(), journal);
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
            let response = provider
                .complete(&ModelRequest {
                    model: self.model.clone(),
                    messages: view,
                    tools: self.registry.tool_definitions(),
                    max_output_tokens: None,
                    temperature: None,
                })
                .map_err(|_: ProviderError| AgentError::Provider)?;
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
                } else if tool_calls_used >= MAX_TOOL_CALLS_PER_TURN {
                    budget_exhausted = true;
                    Message {
                        role: Role::Tool,
                        content:
                            json!({"error": "Tool-call budget exhausted; this call was not run."})
                                .to_string(),
                        tool_calls: Vec::new(),
                        tool_call_id: Some(call.id),
                    }
                } else {
                    tool_calls_used += 1;
                    let message = self.execute_tool(&call.id, &call.name, &call.arguments);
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

            if budget_exhausted {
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
        let Some(tool) = self.registry.tool(name) else {
            return tool_error_message(call_id, "Tool is not registered.");
        };
        let builder = ToolContext::build(&self.workspace, self.authorizer);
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
        let context = match builder.finish() {
            Ok(context) => context,
            Err(_) => return tool_error_message(call_id, "The selected workspace is unavailable."),
        };
        match tool.execute(arguments, &context) {
            Ok(value) => match ToolResultOffloader.offload(&value.to_string(), &context) {
                Ok(view) => view.into_message(call_id),
                Err(error) => tool_error_message(call_id, &error.to_string()),
            },
            Err(error) => tool_error_message(call_id, &error.to_string()),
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

/// 用 UTF-8 字节上界估算视图 token，不依赖厂商 tokenizer。
fn estimate_view_tokens(view: &[Message]) -> u32 {
    let counter = Utf8ByteTokenUpperBound;
    view.iter()
        .map(|message| counter.count_message(message))
        .fold(0_u32, u32::saturating_add)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use super::InterruptFlag;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};

    use super::{AgentJournal, AgentLoop, MAX_TOOL_CALLS_PER_TURN};
    use crate::compression::{SummaryError, SummaryExecutor, SummaryInput};
    use crate::plugins::{
        NativePlugin, PluginCapability, PluginDescriptor, PluginPermission, PluginRegistry,
    };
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

        fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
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

        fn execute(&self, _: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let context = ToolContext::new(&workspace.0, &authorizer)?;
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
    ) -> Result<PluginRegistry, crate::plugins::PluginRegistryError> {
        let provider = MockProvider {
            responses: Mutex::new(responses.into()),
            requests,
        };
        let mut registry = PluginRegistry::default();
        registry.register(provider)?;
        registry.register(ProbeTool(tool_calls))?;
        Ok(registry)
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
        let mut registry = registry;
        registry.register(SummarizingExecutor)?;
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let mut registry = registry;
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let authorizer = DenyAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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

        fn execute(&self, _: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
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
        let authorizer = AllowAll;
        let interrupt = InterruptFlag::new();
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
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

    #[test]
    fn stops_after_sixteen_tool_calls_and_records_a_budget_answer()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let tool_calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let responses = (0..MAX_TOOL_CALLS_PER_TURN + 1)
            .map(|index| ModelResponse {
                text: String::new(),
                tool_calls: vec![tool_call(&format!("call-{index}"), "probe_tool")],
                usage: None,
            })
            .collect();
        let registry = registry_with(responses, tool_calls.clone(), requests.clone())?;
        let authorizer = AllowAll;
        let agent = AgentLoop::new(
            "provider.test",
            "test-model",
            &registry,
            &workspace.0,
            &authorizer,
        );
        let mut journal = MemoryJournal::default();

        let answer = agent.respond("keep working".to_owned(), &mut journal)?;

        assert_eq!(answer, super::BUDGET_EXHAUSTED_MESSAGE);
        assert_eq!(tool_calls.load(Ordering::SeqCst), MAX_TOOL_CALLS_PER_TURN);
        assert_eq!(
            requests.lock().map(|items| items.len()).unwrap_or_default(),
            MAX_TOOL_CALLS_PER_TURN + 1
        );
        assert_eq!(
            journal.messages.last().map(|message| message.role.clone()),
            Some(Role::Assistant)
        );
        Ok(())
    }
}
