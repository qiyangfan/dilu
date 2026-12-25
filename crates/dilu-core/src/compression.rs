use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cap_std::fs::OpenOptions;
use serde_json::{Value, json};

use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor};
use crate::tools::{ToolAction, ToolContext, ToolError, ToolErrorKind};
use crate::{Message, Role, ToolDefinition};

const TOOL_RESULT_LIMIT_CHARS: usize = 50_000;
const TOOL_RESULT_PREVIEW_BYTES: usize = 2_048;
static NEXT_RESULT_ID: AtomicU64 = AtomicU64::new(0);

pub const SUMMARY_OVERLAY_VERSION: u32 = 1;
const SUMMARY_FAILURE_LIMIT: u8 = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SummaryError {
    ExecutionFailed,
    InvalidOverlay,
    UnsupportedOverlayVersion(u32),
}

impl std::fmt::Display for SummaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExecutionFailed => formatter.write_str("summary execution failed"),
            Self::InvalidOverlay => formatter.write_str("summary overlay is invalid"),
            Self::UnsupportedOverlayVersion(version) => {
                write!(formatter, "unsupported summary overlay version {version}")
            }
        }
    }
}

impl std::error::Error for SummaryError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SummaryOverlay {
    pub overlay_version: u32,
    pub source_start_id: String,
    pub source_end_id: String,
    pub summary: String,
}

impl SummaryOverlay {
    pub fn new(
        source_start_id: impl Into<String>,
        source_end_id: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<Self, SummaryError> {
        let overlay = Self {
            overlay_version: SUMMARY_OVERLAY_VERSION,
            source_start_id: source_start_id.into(),
            source_end_id: source_end_id.into(),
            summary: summary.into(),
        };
        if overlay.source_start_id.is_empty()
            || overlay.source_end_id.is_empty()
            || overlay.summary.trim().is_empty()
        {
            return Err(SummaryError::InvalidOverlay);
        }
        Ok(overlay)
    }

    pub fn to_payload(&self) -> Value {
        json!({
            "overlay_version": self.overlay_version,
            "source_start_id": self.source_start_id,
            "source_end_id": self.source_end_id,
            "summary": self.summary
        })
    }

    pub fn from_payload(payload: &Value) -> Result<Self, SummaryError> {
        let version = payload
            .get("overlay_version")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(SummaryError::InvalidOverlay)?;
        if version != SUMMARY_OVERLAY_VERSION {
            return Err(SummaryError::UnsupportedOverlayVersion(version));
        }
        let source_start_id = payload
            .get("source_start_id")
            .and_then(Value::as_str)
            .ok_or(SummaryError::InvalidOverlay)?;
        let source_end_id = payload
            .get("source_end_id")
            .and_then(Value::as_str)
            .ok_or(SummaryError::InvalidOverlay)?;
        let summary = payload
            .get("summary")
            .and_then(Value::as_str)
            .ok_or(SummaryError::InvalidOverlay)?;
        Self::new(source_start_id, source_end_id, summary)
    }

    pub fn validate_source_range(&self, ordered_source_ids: &[&str]) -> Result<(), SummaryError> {
        let start = ordered_source_ids
            .iter()
            .position(|id| *id == self.source_start_id)
            .ok_or(SummaryError::InvalidOverlay)?;
        let end = ordered_source_ids
            .iter()
            .position(|id| *id == self.source_end_id)
            .ok_or(SummaryError::InvalidOverlay)?;
        if start > end {
            return Err(SummaryError::InvalidOverlay);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextSnapshot {
    pub message_ids: Vec<String>,
    pub messages: Vec<Message>,
    pub overlays: Vec<SummaryOverlay>,
}

pub fn apply_summary_overlays(
    message_ids: &[String],
    messages: &[Message],
    overlays: &[SummaryOverlay],
) -> Result<Vec<Message>, SummaryError> {
    if message_ids.len() != messages.len()
        || message_ids.iter().collect::<HashSet<_>>().len() != message_ids.len()
    {
        return Err(SummaryError::InvalidOverlay);
    }

    let mut active = Vec::<(usize, usize, &SummaryOverlay)>::new();
    for overlay in overlays {
        overlay
            .validate_source_range(&message_ids.iter().map(String::as_str).collect::<Vec<_>>())?;
        let start = message_ids
            .iter()
            .position(|id| id == &overlay.source_start_id)
            .ok_or(SummaryError::InvalidOverlay)?;
        let end = message_ids
            .iter()
            .position(|id| id == &overlay.source_end_id)
            .ok_or(SummaryError::InvalidOverlay)?;
        for (previous_start, previous_end, _) in &active {
            let overlaps = start <= *previous_end && *previous_start <= end;
            let contains_previous = start <= *previous_start && end >= *previous_end;
            if overlaps && !contains_previous {
                return Err(SummaryError::InvalidOverlay);
            }
        }
        active.retain(|(previous_start, previous_end, _)| {
            !(start <= *previous_start && end >= *previous_end)
        });
        active.push((start, end, overlay));
    }
    active.sort_by_key(|(start, _, _)| *start);

    let mut view = Vec::with_capacity(messages.len());
    let mut index = 0;
    while index < messages.len() {
        if let Some((_, end, overlay)) = active.iter().find(|(start, _, _)| *start == index) {
            view.push(Message {
                role: Role::System,
                content: format!(
                    "Summary of conversation records {}..{}:\n{}",
                    overlay.source_start_id, overlay.source_end_id, overlay.summary
                ),
                tool_calls: Vec::new(),
                tool_call_id: None,
            });
            index = end + 1;
        } else if active
            .iter()
            .any(|(start, end, _)| *start <= index && index <= *end)
        {
            index += 1;
        } else {
            view.push(messages[index].clone());
            index += 1;
        }
    }
    Ok(view)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextRestoration {
    pub recent_files: Vec<String>,
    pub active_skills: Vec<String>,
    pub tool_definitions: Vec<ToolDefinition>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SummaryInput {
    pub source_start_id: String,
    pub source_end_id: String,
    pub messages: Vec<Message>,
    pub restoration: ContextRestoration,
}

pub trait SummaryExecutor: NativePlugin {
    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError>;

    /// 克隆出一个可在任意作用域持有的执行器句柄。
    /// 放在 trait 上而非单独的 blanket impl：注册表里插件以引用形态存在，
    /// SummaryFallback 需要 'static 句柄，只有执行器自己知道怎么复制自身。
    fn shared_handle(&self) -> Arc<dyn SummaryExecutor>;
}

impl SummaryExecutor for Arc<dyn SummaryExecutor> {
    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
        self.as_ref().summarize(input)
    }

    fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
        Arc::new(self.as_ref().shared_handle())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FallbackView {
    pub messages: Vec<Message>,
    pub tool_definitions: Vec<ToolDefinition>,
    pub overlay: Option<SummaryOverlay>,
    pub consecutive_failures: u8,
    pub circuit_open: bool,
}

pub struct SummaryFallback {
    executor: Arc<dyn SummaryExecutor>,
    consecutive_failures: u8,
    circuit_open: bool,
}

impl SummaryFallback {
    pub fn new(executor: Arc<dyn SummaryExecutor>) -> Self {
        Self {
            executor,
            consecutive_failures: 0,
            circuit_open: false,
        }
    }

    pub fn summarize(&mut self, input: SummaryInput) -> FallbackView {
        if self.circuit_open {
            return original_view(input, self.consecutive_failures, true);
        }
        let summary = match self.executor.summarize(&input) {
            Ok(summary) if !summary.trim().is_empty() => summary,
            _ => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.circuit_open = self.consecutive_failures >= SUMMARY_FAILURE_LIMIT;
                return original_view(input, self.consecutive_failures, self.circuit_open);
            }
        };
        let Ok(overlay) = SummaryOverlay::new(
            input.source_start_id.clone(),
            input.source_end_id.clone(),
            summary.clone(),
        ) else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            self.circuit_open = self.consecutive_failures >= SUMMARY_FAILURE_LIMIT;
            return original_view(input, self.consecutive_failures, self.circuit_open);
        };
        self.consecutive_failures = 0;
        let mut content = format!("Context summary:\n{summary}");
        append_context_list(
            &mut content,
            "Recent files",
            &input.restoration.recent_files[..input.restoration.recent_files.len().min(5)],
        );
        append_context_list(
            &mut content,
            "Active skills",
            &input.restoration.active_skills,
        );
        FallbackView {
            messages: vec![Message {
                role: Role::System,
                content,
                tool_calls: Vec::new(),
                tool_call_id: None,
            }],
            tool_definitions: input.restoration.tool_definitions,
            overlay: Some(overlay),
            consecutive_failures: 0,
            circuit_open: false,
        }
    }
}

fn append_context_list(content: &mut String, heading: &str, entries: &[String]) {
    if entries.is_empty() {
        return;
    }
    content.push_str("\n\n");
    content.push_str(heading);
    content.push(':');
    for entry in entries {
        content.push_str("\n- ");
        content.push_str(entry);
    }
}

fn original_view(
    input: SummaryInput,
    consecutive_failures: u8,
    circuit_open: bool,
) -> FallbackView {
    FallbackView {
        messages: input.messages,
        tool_definitions: input.restoration.tool_definitions,
        overlay: None,
        consecutive_failures,
        circuit_open,
    }
}

pub trait TokenCounter {
    fn count_message(&self, message: &Message) -> u32;

    fn count_tool_definition(&self, definition: &ToolDefinition) -> u32 {
        let bytes = definition
            .name
            .len()
            .saturating_add(definition.description.len())
            .saturating_add(definition.input_schema.to_string().len())
            .saturating_add(64);
        u32::try_from(bytes).unwrap_or(u32::MAX)
    }
}

/// 以 UTF-8 字节数保守估算 token 上限，避免依赖厂商 tokenizer。
#[derive(Clone, Copy, Debug, Default)]
pub struct Utf8ByteTokenUpperBound;

impl TokenCounter for Utf8ByteTokenUpperBound {
    fn count_message(&self, message: &Message) -> u32 {
        let tool_call_bytes = message
            .tool_calls
            .iter()
            .map(|call| {
                call.id
                    .len()
                    .saturating_add(call.name.len())
                    .saturating_add(call.arguments.to_string().len())
                    .saturating_add(32)
            })
            .fold(0_usize, usize::saturating_add);
        let bytes = message
            .content
            .len()
            .saturating_add(message.tool_call_id.as_ref().map_or(0, String::len))
            .saturating_add(tool_call_bytes)
            .saturating_add(32);
        u32::try_from(bytes).unwrap_or(u32::MAX)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextItem {
    message: Message,
    scaffold_key: Option<String>,
}

impl ContextItem {
    pub fn message(message: Message) -> Self {
        Self {
            message,
            scaffold_key: None,
        }
    }

    pub fn scaffold(message: Message, key: impl Into<String>) -> Self {
        Self {
            message,
            scaffold_key: Some(key.into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextView {
    pub messages: Vec<Message>,
    pub estimated_tokens: u32,
    pub removed_scaffold_tokens: u32,
}

pub fn prepare_context(items: &[ContextItem], token_counter: &dyn TokenCounter) -> ContextView {
    let mut seen = HashMap::<(&str, u64), Vec<&Message>>::new();
    let mut view = ContextView::default();

    for item in items {
        if let Some(key) = item.scaffold_key.as_deref() {
            let fingerprint = message_fingerprint(&item.message);
            let previous = seen.entry((key, fingerprint)).or_default();
            if previous.contains(&&item.message) {
                view.removed_scaffold_tokens = view
                    .removed_scaffold_tokens
                    .saturating_add(token_counter.count_message(&item.message));
                continue;
            }
            previous.push(&item.message);
        }
        view.estimated_tokens = view
            .estimated_tokens
            .saturating_add(token_counter.count_message(&item.message));
        view.messages.push(item.message.clone());
    }

    view
}

fn message_fingerprint(message: &Message) -> u64 {
    let mut hasher = DefaultHasher::new();
    format!("{message:?}").hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ToolResultOffloader;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolResultView {
    pub content: String,
    pub artifact_path: Option<String>,
}

impl ToolResultView {
    pub fn into_message(self, tool_call_id: impl Into<String>) -> Message {
        let content = match self.artifact_path {
            Some(path) => format!("{}\n\nFull output is saved at: {path}", self.content),
            None => self.content,
        };
        Message {
            role: Role::Tool,
            content,
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

impl ToolResultOffloader {
    pub fn offload(
        &self,
        output: &str,
        context: &ToolContext,
    ) -> Result<ToolResultView, ToolError> {
        if output.chars().count() <= TOOL_RESULT_LIMIT_CHARS {
            return Ok(ToolResultView {
                content: output.to_owned(),
                artifact_path: None,
            });
        }

        for _ in 0..16 {
            let result_id = NEXT_RESULT_ID.fetch_add(1, Ordering::Relaxed);
            let file_stem = format!(".dilu-tool-result-{}-{result_id}", std::process::id());
            if write_staged_result(context, output, &file_stem)? {
                return Ok(ToolResultView {
                    content: utf8_preview(output, TOOL_RESULT_PREVIEW_BYTES).to_owned(),
                    artifact_path: Some(format!("{file_stem}.txt")),
                });
            }
        }

        Err(ToolError::new(ToolErrorKind::Io))
    }
}

fn write_staged_result(
    context: &ToolContext,
    output: &str,
    file_stem: &str,
) -> Result<bool, ToolError> {
    let temporary_path = format!("{file_stem}.partial");
    let artifact_path = format!("{file_stem}.txt");
    let action = ToolAction::WriteFile {
        path: PathBuf::from(&artifact_path),
    };
    context.run_authorized(&action, || {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = match context.workspace().open_with(&temporary_path, &options) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
        };
        if file
            .write_all(output.as_bytes())
            .and_then(|()| file.sync_all())
            .is_err()
        {
            drop(file);
            let _ = context.workspace().remove_file(&temporary_path);
            return Err(ToolError::new(ToolErrorKind::Io));
        }
        drop(file);
        if context
            .workspace()
            .rename(&temporary_path, context.workspace(), &artifact_path)
            .is_err()
        {
            let _ = context.workspace().remove_file(&temporary_path);
            return Err(ToolError::new(ToolErrorKind::Io));
        }
        Ok(true)
    })
}

fn utf8_preview(content: &str, max_bytes: usize) -> &str {
    let mut end = content.len().min(max_bytes);
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    &content[..end]
}

/// 本地抽取式摘要执行器（summary-executor-pluggable D2）：确定性抽取，
/// 无网络无凭据，永不失败——provider 执行器不可用时压缩链路的闭底。
#[derive(Clone, Default)]
pub struct LocalSummaryExecutor;

impl NativePlugin for LocalSummaryExecutor {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "summary.local",
            permissions: &[],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::SummaryExecutor(self)
    }
}

impl SummaryExecutor for LocalSummaryExecutor {
    fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
        Arc::new(self.clone())
    }

    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
        const USER_ASSISTANT_CHARS: usize = 200;
        const TOOL_CHARS: usize = 120;
        let mut sections = Vec::with_capacity(input.messages.len() + 1);
        sections.push(format!(
            "[local summary] {} messages from {} to {}",
            input.messages.len(),
            input.source_start_id,
            input.source_end_id
        ));
        for message in &input.messages {
            let limit = match message.role {
                Role::Tool => TOOL_CHARS,
                _ => USER_ASSISTANT_CHARS,
            };
            let body = utf8_preview(&message.content, limit);
            let marker = if message.content.len() > body.len() {
                " [truncated]"
            } else {
                ""
            };
            let label = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            sections.push(format!("- {label}: {body}{marker}"));
        }
        Ok(sections.join("\n"))
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use crate::compression::{
        ContextItem, ContextRestoration, LocalSummaryExecutor, SummaryError, SummaryExecutor,
        SummaryFallback, SummaryInput, SummaryOverlay, TokenCounter, ToolResultOffloader,
        prepare_context,
    };
    use crate::plugins::{
        NativePlugin, PluginCapability, PluginDescriptor, PluginRegistry, PluginRegistryError,
    };
    use crate::tools::{
        AuthorizationDecision, ReadFileTool, Tool, ToolAction, ToolAuthorizer, ToolContext,
        ToolError, ToolErrorKind,
    };
    use crate::{Message, Role, ToolDefinition};

    struct ContentLength;

    impl TokenCounter for ContentLength {
        fn count_message(&self, message: &Message) -> u32 {
            u32::try_from(message.content.len()).unwrap_or(u32::MAX)
        }
    }

    fn message(content: &str) -> Message {
        Message {
            role: Role::System,
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    #[test]
    fn removes_only_identical_marked_scaffolds_and_accounts_the_removed_tokens() {
        let header = message("header");
        let items = vec![
            ContextItem::scaffold(header.clone(), "shared-header"),
            ContextItem::message(header.clone()),
            ContextItem::scaffold(header.clone(), "shared-header"),
            ContextItem::scaffold(message("footer"), "shared-header"),
        ];

        let view = prepare_context(&items, &ContentLength);

        assert_eq!(
            view.messages,
            vec![header.clone(), header.clone(), message("footer")]
        );
        assert_eq!(view.removed_scaffold_tokens, 6);
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn keeps_results_at_the_character_limit_inline() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = AllowAll;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "x".repeat(50_000);

        let view = ToolResultOffloader.offload(&output, &context)?;

        assert_eq!(view.content, output);
        assert!(view.artifact_path.is_none());
        assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn saves_oversized_results_and_returns_a_utf8_safe_preview()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = AllowAll;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "é".repeat(50_001);

        let view = ToolResultOffloader.offload(&output, &context)?;

        assert!(view.content.len() <= 2_048);
        assert!(view.content.is_char_boundary(view.content.len()));
        let path = view
            .artifact_path
            .as_deref()
            .ok_or_else(|| io::Error::other("missing artifact path"))?;
        assert!(path.starts_with(".dilu-tool-result-"));
        let model_message = view.clone().into_message("call-1");
        assert!(model_message.content.starts_with(&view.content));
        assert!(model_message.content.contains(path));
        assert_eq!(std::fs::read_dir(workspace.path())?.count(), 1);
        let recovered = ReadFileTool.execute(&json!({"path": path}), &context)?;
        assert_eq!(recovered["content"].as_str(), Some(output.as_str()));
        Ok(())
    }

    #[test]
    fn failed_staged_result_commit_does_not_leave_a_readable_partial_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = AllowAll;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "x".repeat(50_001);
        let stem = ".dilu-tool-result-test";
        let final_path = workspace.path().join(format!("{stem}.txt"));
        std::fs::create_dir(&final_path)?;

        assert!(super::write_staged_result(&context, &output, stem).is_err());
        assert!(final_path.is_dir());
        assert!(!workspace.path().join(format!("{stem}.partial")).exists());
        Ok(())
    }

    #[test]
    fn denied_offload_does_not_create_an_artifact() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = DenyWrites;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "x".repeat(50_001);

        let result = ToolResultOffloader.offload(&output, &context);

        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationDenied,
                detail: None,
            })
        ));
        assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn summary_overlay_round_trips_and_validates_source_order() -> Result<(), SummaryError> {
        let overlay = SummaryOverlay::new("root", "child", "summary text")?;
        let payload = overlay.to_payload();

        assert_eq!(SummaryOverlay::from_payload(&payload)?, overlay);
        assert!(
            overlay
                .validate_source_range(&["root", "middle", "child"])
                .is_ok()
        );
        assert!(overlay.validate_source_range(&["child", "root"]).is_err());
        assert!(overlay.validate_source_range(&["other", "child"]).is_err());
        Ok(())
    }

    #[test]
    fn summary_overlay_rejects_unknown_versions() {
        let payload = json!({
            "overlay_version": 2,
            "source_start_id": "root",
            "source_end_id": "child",
            "summary": "summary text"
        });

        assert!(matches!(
            SummaryOverlay::from_payload(&payload),
            Err(SummaryError::UnsupportedOverlayVersion(2))
        ));
    }

    #[test]
    fn summary_overlays_replace_only_their_ranges_and_newer_wider_ranges_supersede()
    -> Result<(), SummaryError> {
        let messages = vec![
            message("system"),
            message("first"),
            message("second"),
            message("latest"),
        ];
        let ids = vec![
            "m0".to_owned(),
            "m1".to_owned(),
            "m2".to_owned(),
            "m3".to_owned(),
        ];
        let first = SummaryOverlay::new("m1", "m2", "first summary")?;
        let wider = SummaryOverlay::new("m1", "m3", "latest summary")?;

        let view = super::apply_summary_overlays(&ids, &messages, &[first, wider])?;

        assert_eq!(
            view,
            vec![
                message("system"),
                message("Summary of conversation records m1..m3:\nlatest summary")
            ]
        );
        assert_eq!(messages[1].content, "first");
        Ok(())
    }

    #[test]
    fn summary_overlays_reject_partial_overlap() -> Result<(), SummaryError> {
        let first = SummaryOverlay::new("m1", "m2", "first summary")?;
        let second = SummaryOverlay::new("m2", "m3", "second summary")?;
        let ids = vec![
            "m0".to_owned(),
            "m1".to_owned(),
            "m2".to_owned(),
            "m3".to_owned(),
        ];
        let messages = vec![
            message("system"),
            message("first"),
            message("second"),
            message("latest"),
        ];

        assert!(super::apply_summary_overlays(&ids, &messages, &[first, second]).is_err());
        Ok(())
    }

    #[test]
    fn fallback_restores_context_and_stops_after_three_failures() -> Result<(), PluginRegistryError>
    {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let executor = std::sync::Arc::new(FailingSummaryExecutor::new(calls.clone()));
        let mut registry = PluginRegistry::default();
        registry.register(executor.clone())?;
        let registry_executor = registry
            .summary_executor("summary.failing")
            .ok_or(PluginRegistryError::EmptyId)?;
        assert_eq!(registry_executor.descriptor().id, "summary.failing");
        let mut fallback = SummaryFallback::new(executor);
        let input = summary_input();

        let first = fallback.summarize(input.clone());
        let second = fallback.summarize(input.clone());
        let third = fallback.summarize(input.clone());
        let after_circuit = fallback.summarize(input.clone());

        assert_eq!(first.messages, input.messages);
        assert_eq!(second.messages, input.messages);
        assert_eq!(third.messages, input.messages);
        assert_eq!(third.consecutive_failures, 3);
        assert!(third.circuit_open);
        assert_eq!(after_circuit.messages, input.messages);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 3);
        Ok(())
    }

    #[test]
    fn successful_fallback_restores_recent_files_skills_and_registered_tools()
    -> Result<(), SummaryError> {
        let executor = std::sync::Arc::new(SuccessfulSummaryExecutor);
        let mut fallback = SummaryFallback::new(executor);
        let mut input = summary_input();
        input.restoration.recent_files = vec![
            "src/newest.rs".to_owned(),
            "src/second.rs".to_owned(),
            "src/third.rs".to_owned(),
            "src/fourth.rs".to_owned(),
            "src/fifth.rs".to_owned(),
            "src/oldest.rs".to_owned(),
        ];

        let view = fallback.summarize(input);

        assert_eq!(view.messages.len(), 1);
        assert!(view.messages[0].content.contains("condensed context"));
        assert!(view.messages[0].content.contains("src/newest.rs"));
        assert!(!view.messages[0].content.contains("src/oldest.rs"));
        assert!(view.messages[0].content.contains("safe-code-change"));
        assert_eq!(view.tool_definitions[0].name, "read_file");
        let overlay = view.overlay.ok_or(SummaryError::InvalidOverlay)?;
        assert_eq!(overlay.source_start_id, "root");
        assert_eq!(overlay.source_end_id, "child");
        Ok(())
    }

    #[derive(Clone)]
    struct FailingSummaryExecutor {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FailingSummaryExecutor {
        fn new(calls: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
            Self { calls }
        }
    }

    impl NativePlugin for FailingSummaryExecutor {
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

    impl SummaryExecutor for FailingSummaryExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err(SummaryError::ExecutionFailed)
        }
    }

    #[derive(Clone)]
    struct SuccessfulSummaryExecutor;

    impl NativePlugin for SuccessfulSummaryExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.success",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for SuccessfulSummaryExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            Ok("condensed context".to_owned())
        }
    }

    fn summary_input() -> SummaryInput {
        SummaryInput {
            source_start_id: "root".to_owned(),
            source_end_id: "child".to_owned(),
            messages: vec![message("raw context")],
            restoration: ContextRestoration {
                recent_files: vec!["src/main.rs".to_owned()],
                active_skills: vec!["safe-code-change".to_owned()],
                tool_definitions: vec![ToolDefinition {
                    name: "read_file".to_owned(),
                    description: "Read file".to_owned(),
                    input_schema: json!({"type": "object"}),
                }],
            },
        }
    }

    struct TempWorkspace(PathBuf);

    impl TempWorkspace {
        fn new() -> io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-compression-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct AllowAll;

    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    #[derive(Clone)]
    struct DenyWrites;

    impl ToolAuthorizer for DenyWrites {
        fn authorize(&self, action: &ToolAction) -> AuthorizationDecision {
            if matches!(action, ToolAction::WriteFile { .. }) {
                AuthorizationDecision::Denied
            } else {
                AuthorizationDecision::Allowed
            }
        }
    }

    /// 本地抽取式执行器（summary-executor-pluggable）：确定性，同输入同输出。
    fn sample_input() -> SummaryInput {
        SummaryInput {
            source_start_id: "m1".to_owned(),
            source_end_id: "m3".to_owned(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "please look at the failing build".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Assistant,
                    content: "I inspected logs and found a missing import".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: "error[E0432]: unresolved import".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some("call_1".to_owned()),
                },
                Message {
                    role: Role::User,
                    content: "long".repeat(120),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                },
            ],
            restoration: ContextRestoration {
                recent_files: Vec::new(),
                active_skills: Vec::new(),
                tool_definitions: Vec::new(),
            },
        }
    }

    #[test]
    fn local_summary_is_deterministic_and_marks_truncation() {
        let input = sample_input();
        let first = LocalSummaryExecutor
            .summarize(&input)
            .expect("local summary succeeds");
        let second = LocalSummaryExecutor
            .summarize(&input)
            .expect("local summary succeeds");
        assert_eq!(first, second, "same input must give identical output");
        assert!(
            first.contains("4 messages"),
            "message count header: {first}"
        );
        assert!(first.contains("[truncated]"), "truncation marker: {first}");
        // 空输入也给出可用的头部而不是空串（SummaryOverlay 校验拒绝空摘要）。
        let empty = SummaryInput {
            messages: Vec::new(),
            ..sample_input()
        };
        let summary = LocalSummaryExecutor
            .summarize(&empty)
            .expect("empty input still yields header");
        assert!(summary.contains("0 messages"), "{summary}");
    }
}
