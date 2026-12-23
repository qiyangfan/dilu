//! 模型自管理上下文四工具：compress / decompress / search / status（ADR-0007 第 8 条）。
//! 工具操作 `ContextControl` 内存态；overlay 差量由 AgentLoop 对账写回 journal。
//! 崩溃时最多丢一次压缩，原文永不丢（宪法 Article 4 的失败方向）。

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::Message;
use crate::compression::{
    ContextRestoration, SummaryError, SummaryExecutor, SummaryInput, SummaryOverlay,
};
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolContext, ToolError, ToolErrorKind};

const SEARCH_MATCH_LIMIT: usize = 20;
#[allow(dead_code)]
const NO_CONTROL_MESSAGE: &str = "Context control is not available in this session.";
#[allow(dead_code)]
const NO_EXECUTOR_MESSAGE: &str = "No summary executor is registered.";
#[allow(dead_code)]
const RANGE_NOT_FOUND_MESSAGE: &str = "The requested message range does not exist.";
#[allow(dead_code)]
const OVERLAY_NOT_FOUND_MESSAGE: &str = "The requested overlay does not exist.";
#[allow(dead_code)]
const SEARCH_EMPTY_QUERY_MESSAGE: &str = "The query must be a non-empty string.";

/// 对账写回指令：AgentLoop 按顺序重放到 journal。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OverlayUpdate {
    Append(SummaryOverlay),
    Remove(usize),
}

/// 上下文控制句柄：一轮 respond 的会话快照 + 可选摘要执行器。
/// journal 是唯一事实源；这里只是工具可操作的工作副本。
pub struct ContextControl {
    state: Mutex<ContextControlState>,
}

struct ContextControlState {
    message_ids: Vec<String>,
    messages: Vec<Message>,
    overlays: Vec<SummaryOverlay>,
    executor: Option<Arc<dyn SummaryExecutor>>,
    pending_updates: Vec<OverlayUpdate>,
}

impl ContextControl {
    pub fn new(
        message_ids: Vec<String>,
        messages: Vec<Message>,
        overlays: Vec<SummaryOverlay>,
        executor: Option<Arc<dyn SummaryExecutor>>,
    ) -> Self {
        Self {
            state: Mutex::new(ContextControlState {
                message_ids,
                messages,
                overlays,
                executor,
                pending_updates: Vec::new(),
            }),
        }
    }

    /// 把 overlay 差量交给调用方（AgentLoop 对账写回 journal 后丢弃）。
    pub fn take_overlay_updates(&self) -> Vec<OverlayUpdate> {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return Vec::new(),
        };
        std::mem::take(&mut state.pending_updates)
    }

    /// 把 journal 最新快照重新灌入控制态（每轮工具循环前调用）。
    /// journal 是唯一事实源；工具只改工作副本，重建保证消息 ID 与真实记录对齐。
    pub fn reload(
        &self,
        message_ids: Vec<String>,
        messages: Vec<Message>,
        overlays: Vec<SummaryOverlay>,
    ) {
        if let Ok(mut state) = self.state.lock() {
            state.message_ids = message_ids;
            state.messages = messages;
            state.overlays = overlays;
        }
    }

    /// 供 AgentLoop 在 respond 结束后清空快照（防跨回合泄漏）。
    pub fn reset(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.message_ids.clear();
            state.messages.clear();
            state.overlays.clear();
        }
    }
}

/// `context_compress`：源区间交给摘要执行器，overlay 追加进对账队列。
pub struct ContextCompressTool;

/// `context_decompress`：按 0 基索引移除 overlay，恢复视图。
pub struct ContextDecompressTool;

/// `context_search`：全部原始消息（含被覆盖的）大小写不敏感子串检索。
pub struct ContextSearchTool;

/// `context_status`：总消息数 / 视图消息数 / overlay 数 / 视图 token 估算。
pub struct ContextStatusTool;

fn with_state<T>(
    context: &ToolContext<'_>,
    operation: impl FnOnce(&mut ContextControlState) -> Result<T, ToolError>,
) -> Result<T, ToolError> {
    let control = context
        .context_control()
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    context.read_authorized(&crate::tools::ToolAction::ReadContextControl)?;
    let mut state = control
        .state
        .lock()
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    operation(&mut state)
}

/// 视图计算：被任一 overlay 覆盖的消息从视图消失。
/// 区间按 id 定位；多 overlay 叠加由 apply_summary_overlays 语义保证（源区间不嵌套）。
fn hidden_indexes(state: &ContextControlState) -> Vec<bool> {
    let mut hidden = vec![false; state.messages.len()];
    for overlay in &state.overlays {
        let start = state
            .message_ids
            .iter()
            .position(|id| *id == overlay.source_start_id);
        let end = state
            .message_ids
            .iter()
            .position(|id| *id == overlay.source_end_id);
        if let (Some(start), Some(end)) = (start, end) {
            for hidden_flag in &mut hidden[start..=end] {
                *hidden_flag = true;
            }
        }
    }
    hidden
}

impl NativePlugin for ContextCompressTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_compress",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl NativePlugin for ContextDecompressTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_decompress",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl NativePlugin for ContextSearchTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_search",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl NativePlugin for ContextStatusTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_status",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for ContextCompressTool {
    fn name(&self) -> &'static str {
        "context_compress"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Summarize a message range to free context space. Originals stay searchable."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "source_start_id": {"type": "string"},
                    "source_end_id": {"type": "string"}
                },
                "required": ["source_start_id", "source_end_id"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let start_id = input
            .get("source_start_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let end_id = input
            .get("source_end_id")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        with_state(context, |state| {
            let start = state
                .message_ids
                .iter()
                .position(|id| id == start_id)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let end = state
                .message_ids
                .iter()
                .position(|id| id == end_id)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            if end < start {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            let executor = state
                .executor
                .clone()
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let summary = executor
                .summarize(&SummaryInput {
                    source_start_id: start_id.to_owned(),
                    source_end_id: end_id.to_owned(),
                    messages: state.messages[start..=end].to_vec(),
                    restoration: ContextRestoration {
                        recent_files: Vec::new(),
                        active_skills: Vec::new(),
                        tool_definitions: Vec::new(),
                    },
                })
                .map_err(|_: SummaryError| ToolError::new(ToolErrorKind::Io))?;
            let overlay = SummaryOverlay::new(start_id.to_owned(), end_id.to_owned(), summary)
                .map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
            state.overlays.push(overlay.clone());
            state.pending_updates.push(OverlayUpdate::Append(overlay));
            let hidden = hidden_indexes(state);
            let view_messages = hidden.iter().filter(|flag| !**flag).count();
            Ok(json!({
                "overlay_index": state.overlays.len() - 1,
                "covered_messages": end - start + 1,
                "view_messages": view_messages,
            }))
        })
    }
}

impl Tool for ContextDecompressTool {
    fn name(&self) -> &'static str {
        "context_decompress"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description: "Remove one summary overlay by index, restoring the covered messages."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"overlay_index": {"type": "integer", "minimum": 0}},
                "required": ["overlay_index"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let index = input
            .get("overlay_index")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        with_state(context, |state| {
            let index =
                usize::try_from(index).map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
            if index >= state.overlays.len() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            let removed = state.overlays.remove(index);
            state.pending_updates.push(OverlayUpdate::Remove(index));
            let hidden = hidden_indexes(state);
            let view_messages = hidden.iter().filter(|flag| !**flag).count();
            Ok(json!({
                "removed_overlay": {
                    "source_start_id": removed.source_start_id,
                    "source_end_id": removed.source_end_id,
                },
                "view_messages": view_messages,
                "overlay_count": state.overlays.len(),
            }))
        })
    }
}

impl Tool for ContextSearchTool {
    fn name(&self) -> &'static str {
        "context_search"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description: "Search all original messages (including compressed ones) by substring."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "minLength": 1}},
                "required": ["query"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.trim().is_empty())
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        let needle = query.to_lowercase();
        with_state(context, |state| {
            let mut matches = Vec::new();
            for (index, message) in state.messages.iter().enumerate() {
                let position = message.content.to_lowercase().find(&needle);
                let Some(position) = position else {
                    continue;
                };
                let snippet_start = position.saturating_sub(20);
                let snippet_end = (position + needle.len() + 20).min(message.content.len());
                matches.push(json!({
                    "message_id": state.message_ids[index],
                    "role": format!("{:?}", message.role),
                    "snippet": message.content[snippet_start..snippet_end].to_owned(),
                    "compressed": true,
                }));
                if matches.len() >= SEARCH_MATCH_LIMIT {
                    break;
                }
            }
            // 标注命中是否当前在视图里（按消息序号对齐）
            let hidden = hidden_indexes(state);
            let mut matched_index = 0;
            for (index, message) in state.messages.iter().enumerate() {
                if !message.content.to_lowercase().contains(&needle) {
                    continue;
                }
                if let Some(entry) = matches.get_mut(matched_index) {
                    entry["compressed"] = json!(hidden[index]);
                }
                matched_index += 1;
            }
            Ok(json!({"matches": matches}))
        })
    }
}

impl Tool for ContextStatusTool {
    fn name(&self) -> &'static str {
        "context_status"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description: "Report message counts, overlay count, and estimated view tokens."
                .to_owned(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    fn execute(&self, _: &Value, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        with_state(context, |state| {
            let hidden = hidden_indexes(state);
            let view: Vec<&Message> = state
                .messages
                .iter()
                .enumerate()
                .filter(|(index, _)| !hidden[*index])
                .map(|(_, message)| message)
                .collect();
            let counter = crate::compression::Utf8ByteTokenUpperBound;
            use crate::compression::TokenCounter;
            let estimated_tokens: u32 = view
                .iter()
                .map(|message| counter.count_message(message))
                .fold(0_u32, u32::saturating_add);
            Ok(json!({
                "total_messages": state.messages.len(),
                "view_messages": view.len(),
                "overlay_count": state.overlays.len(),
                "estimated_tokens": estimated_tokens,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{
        ContextCompressTool, ContextControl, ContextDecompressTool, ContextSearchTool,
        ContextStatusTool, OverlayUpdate,
    };
    use crate::compression::{SummaryError, SummaryExecutor, SummaryInput};
    use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor};
    use crate::tools::{Tool, ToolContext, ToolError, ToolErrorKind};
    use crate::{Message, Role};

    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    struct AllowAll;

    impl crate::tools::ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &crate::tools::ToolAction) -> crate::tools::AuthorizationDecision {
            crate::tools::AuthorizationDecision::Allowed
        }
    }

    struct TempWorkspace(std::path::PathBuf);

    impl TempWorkspace {
        fn new() -> Result<Self, std::io::Error> {
            // 纳秒时间戳在并行测试下可能撞名，叠加计数器保证唯一
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "dilu-context-test-{}-{}",
                std::process::id(),
                id,
            ));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct StubExecutor;

    impl NativePlugin for StubExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.stub",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for StubExecutor {
        fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
            Ok(format!("summary of {} messages", input.messages.len()))
        }

        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(StubExecutor)
        }
    }

    struct FailingExecutor;

    impl NativePlugin for FailingExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.failing",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for FailingExecutor {
        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            Err(SummaryError::ExecutionFailed)
        }

        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(FailingExecutor)
        }
    }

    fn message(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    fn control_with_messages(executor: Option<Arc<dyn SummaryExecutor>>) -> ContextControl {
        ContextControl::new(
            vec![
                "message-0".to_owned(),
                "message-1".to_owned(),
                "message-2".to_owned(),
                "message-3".to_owned(),
            ],
            vec![
                message(Role::System, "system prompt"),
                message(Role::User, "first question about alpha"),
                message(Role::Assistant, "alpha answer with beta detail"),
                message(Role::User, "latest question"),
            ],
            Vec::new(),
            executor,
        )
    }

    fn context_with(
        control: &Arc<ContextControl>,
    ) -> Result<(TempWorkspace, ToolContext<'static>), ToolError> {
        // ToolContext 借用 authorizer；测试里用泄漏 authorizer 换 'static 生命周期。
        let authorizer: &'static dyn crate::tools::ToolAuthorizer = Box::leak(Box::new(AllowAll));
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let context =
            ToolContext::with_context_control(&workspace.0, authorizer, Arc::clone(control))?;
        Ok((workspace, context))
    }

    #[test]
    fn compress_appends_overlay_and_originals_stay_searchable() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let result = ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
            &context,
        )?;

        assert_eq!(result["overlay_index"], json!(0));
        assert_eq!(result["covered_messages"], json!(2));
        let updates = control.take_overlay_updates();
        assert_eq!(updates.len(), 1);
        assert!(matches!(updates[0], OverlayUpdate::Append(_)));
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["total_messages"], json!(4));
        assert_eq!(status["view_messages"], json!(2));
        assert_eq!(status["overlay_count"], json!(1));
        let search = ContextSearchTool.execute(&json!({"query": "alpha"}), &context)?;
        let matches = search["matches"].as_array().expect("matches array");
        assert_eq!(matches.len(), 2);
        assert!(
            matches
                .iter()
                .all(|entry| entry["compressed"] == json!(true))
        );
        Ok(())
    }

    #[test]
    fn compress_without_executor_returns_typed_error_and_appends_nothing() -> Result<(), ToolError>
    {
        let control = Arc::new(control_with_messages(None));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
                &context,
            )
            .expect_err("compress without executor must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert!(control.take_overlay_updates().is_empty());
        Ok(())
    }

    #[test]
    fn compress_with_failing_executor_returns_typed_error_and_appends_nothing()
    -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(FailingExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
                &context,
            )
            .expect_err("failing executor must surface a typed error");

        assert_eq!(error.kind, ToolErrorKind::Io);
        assert!(control.take_overlay_updates().is_empty());
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["overlay_count"], json!(0));
        assert_eq!(status["view_messages"], json!(4));
        Ok(())
    }

    #[test]
    fn compress_with_unknown_range_returns_typed_error() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "missing", "source_end_id": "message-2"}),
                &context,
            )
            .expect_err("unknown range must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn decompress_restores_view_and_reports_the_removed_overlay() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;
        ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
            &context,
        )?;
        control.take_overlay_updates();

        let result = ContextDecompressTool.execute(&json!({"overlay_index": 0}), &context)?;

        assert_eq!(result["overlay_count"], json!(0));
        let updates = control.take_overlay_updates();
        assert_eq!(updates, vec![OverlayUpdate::Remove(0)]);
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["view_messages"], json!(4));
        Ok(())
    }

    #[test]
    fn decompress_with_unknown_index_returns_typed_error() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextDecompressTool
            .execute(&json!({"overlay_index": 5}), &context)
            .expect_err("unknown overlay index must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn search_without_query_returns_typed_error() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextSearchTool
            .execute(&json!({"query": "  "}), &context)
            .expect_err("empty query must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn search_is_case_insensitive_and_reports_view_visibility() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;
        ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
            &context,
        )?;
        control.take_overlay_updates();

        let search = ContextSearchTool.execute(&json!({"query": "ALPHA"}), &context)?;
        let matches = search["matches"].as_array().expect("matches array");
        assert_eq!(matches.len(), 2);
        assert!(
            matches
                .iter()
                .all(|entry| entry["compressed"] == json!(true))
        );

        // 解压后同查询命中回到视图内
        ContextDecompressTool.execute(&json!({"overlay_index": 0}), &context)?;
        let search = ContextSearchTool.execute(&json!({"query": "alpha"}), &context)?;
        let matches = search["matches"].as_array().expect("matches array");
        assert!(
            matches
                .iter()
                .all(|entry| entry["compressed"] == json!(false))
        );
        Ok(())
    }

    #[test]
    fn status_reports_scale_with_estimated_tokens() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let status = ContextStatusTool.execute(&json!({}), &context)?;

        assert_eq!(status["total_messages"], json!(4));
        assert_eq!(status["view_messages"], json!(4));
        assert_eq!(status["overlay_count"], json!(0));
        assert!(status["estimated_tokens"].as_u64().expect("tokens") > 0);
        Ok(())
    }

    #[test]
    fn tools_without_control_handle_return_typed_errors() -> Result<(), ToolError> {
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let authorizer: &'static dyn crate::tools::ToolAuthorizer = Box::leak(Box::new(AllowAll));
        let context = ToolContext::new(&workspace.0, authorizer)?;

        for error in [
            ContextCompressTool
                .execute(
                    &json!({"source_start_id": "a", "source_end_id": "b"}),
                    &context,
                )
                .expect_err("compress without handle must fail"),
            ContextDecompressTool
                .execute(&json!({"overlay_index": 0}), &context)
                .expect_err("decompress without handle must fail"),
            ContextSearchTool
                .execute(&json!({"query": "x"}), &context)
                .expect_err("search without handle must fail"),
            ContextStatusTool
                .execute(&json!({}), &context)
                .expect_err("status without handle must fail"),
        ] {
            assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        }
        Ok(())
    }
}
