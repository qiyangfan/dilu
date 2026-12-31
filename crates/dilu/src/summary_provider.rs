//! 模型摘要执行器（summary-executor-pluggable）：复用主 provider 通道生成
//! 语义摘要；模型调用失败时回退本地抽取式执行器（design D1——兜底内嵌，
//! SummaryFallback 三次熔断语义不变，最坏退化为纯本地摘要）。

use std::sync::{Arc, Mutex};

use dilu_core::compression::{LocalSummaryExecutor, SummaryError, SummaryExecutor, SummaryInput};
use dilu_core::events::{EventBus, LifecycleEvent};
use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor};
use dilu_core::usage::{BillingConditions, CacheMode, ServiceTier, UsageRecord, UsageSummary};
use dilu_core::{Message, ModelRequest, Provider, Role};

use crate::session_journal::role_to_str;

const SUMMARY_PROMPT_CHARS: usize = 24_000;
const SUMMARY_INSTRUCTION: &str = "Summarize the following conversation excerpt for context continuation. Keep decisions, file paths, open tasks and unresolved errors verbatim. Output plain text only.";
/// 提示词要求回答带本地来源标注的头，回退文本与契约场景对齐。
const FALLBACK_MARKER: &str = "[local fallback] provider call failed; extractive summary follows";

#[derive(Clone)]
pub struct ProviderSummaryExecutor {
    provider: Arc<dyn Provider>,
    model: String,
    local: LocalSummaryExecutor,
    /// 运行期回合总线槽：摘要调用与主循环/子代理共用同一总线（审计、trace、JSONL、TUI）。
    event_bus: Option<Arc<Mutex<Option<Arc<EventBus>>>>>,
}

fn append_limited(output: &mut String, remaining: &mut usize, source: &str) {
    for character in source.chars().take(*remaining) {
        output.push(character);
        *remaining -= 1;
    }
}

impl ProviderSummaryExecutor {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            local: LocalSummaryExecutor,
            event_bus: None,
        }
    }

    pub fn with_event_bus_slot(mut self, slot: Arc<Mutex<Option<Arc<EventBus>>>>) -> Self {
        self.event_bus = Some(slot);
        self
    }

    /// 摘要请求：压缩提示词 + 被压缩原文（截断到字符边界）。
    fn summary_request(&self, input: &SummaryInput) -> ModelRequest {
        // 保留原结构（Executor::summarize 消费 ModelRequest 全量字段），
        // 组装不更换（complete_oneshot 只服务单发取文本场景）。
        let mut source = String::new();
        let mut remaining = SUMMARY_PROMPT_CHARS;
        for message in &input.messages {
            if remaining == 0 {
                break;
            }
            let label = role_to_str(&message.role);
            append_limited(&mut source, &mut remaining, label);
            append_limited(&mut source, &mut remaining, ": ");
            append_limited(&mut source, &mut remaining, &message.content);
            append_limited(&mut source, &mut remaining, "\n");
        }
        ModelRequest {
            model: self.model.clone(),
            messages: vec![Message {
                role: Role::User,
                content: format!("{SUMMARY_INSTRUCTION}\n\n{source}"),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            }],
            tools: Vec::new(),
            max_output_tokens: Some(2_048),
            temperature: None,
        }
    }
}

impl NativePlugin for ProviderSummaryExecutor {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "summary.provider",
            permissions: &[],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::SummaryExecutor(self)
    }
}

impl SummaryExecutor for ProviderSummaryExecutor {
    fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
        Arc::new(self.clone())
    }

    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
        let request = self.summary_request(input);
        let request_start_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|duration| duration.as_secs());
        let started = std::time::Instant::now();
        let result = self.provider.complete(&request);
        if let Ok(response) = &result {
            let duration_ms = started.elapsed().as_millis() as u64;
            let usage_summary = response.usage.as_ref().and_then(|usage| {
                let metadata = self.provider.metadata(&self.model);
                let evaluation_unix = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|duration| duration.as_secs());
                let conditions = BillingConditions {
                    service_tier: Some(ServiceTier::Standard),
                    cache_mode: Some(CacheMode::Implicit),
                    request_start_unix_seconds: request_start_unix,
                    evaluation_unix_seconds: evaluation_unix,
                    ..BillingConditions::default()
                };
                let record = UsageRecord::from_token_usage(usage);
                let cost = self
                    .provider
                    .cost_summary(&self.model, Some(&record), &conditions);
                UsageSummary::from_token_usage(usage, &metadata, duration_ms)
                    .map(|summary| summary.with_cost(cost))
            });
            if let Some(slot) = self.event_bus.as_ref()
                && let Ok(guard) = slot.lock()
                && let Some(bus) = guard.as_ref()
            {
                bus.emit(&LifecycleEvent::provider_completed_with_protocol(
                    self.provider.vendor().as_str(),
                    Some(self.provider.protocol().as_str()),
                    &self.model,
                    duration_ms,
                    usage_summary,
                ));
            }
        }
        match result {
            Ok(response) if !response.text.trim().is_empty() => Ok(response.text),
            // 空回复视同失败（与 SummaryFallback 空摘要口径一致）：回退本地。
            Ok(_) | Err(_) => {
                let local = self.local.summarize(input)?;
                Ok(format!("{FALLBACK_MARKER}\n{local}"))
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use super::*;
    use dilu_core::{
        ModelMetadata, ModelResponse, ProtocolId, ProviderError, ProviderErrorKind, TokenUsage,
        VendorId,
    };
    use std::sync::LazyLock;

    static TEST_CUSTOM_VENDOR: LazyLock<VendorId> =
        LazyLock::new(|| VendorId::from_static("custom"));

    struct MockProvider {
        fail: bool,
    }

    impl NativePlugin for MockProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            // 测试桩不暴露真实 capability；执行器只依赖 complete()。
            PluginCapability::SummaryExecutor(&LocalSummaryExecutor)
        }
    }

    impl Provider for MockProvider {
        fn vendor(&self) -> &VendorId {
            &TEST_CUSTOM_VENDOR
        }

        fn protocol(&self) -> ProtocolId {
            ProtocolId::OpenAiChat
        }

        fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.fail {
                return Err(ProviderError::new(ProviderErrorKind::Transport, None));
            }
            Ok(ModelResponse {
                text: "model summary of the exchange".to_owned(),
                tool_calls: Vec::new(),
                usage: Some(TokenUsage {
                    input_tokens: 4,
                    output_tokens: 2,
                    ..Default::default()
                }),
            })
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    fn sample_input() -> SummaryInput {
        SummaryInput {
            source_start_id: "m1".to_owned(),
            source_end_id: "m2".to_owned(),
            prior_overlays: Vec::new(),
            messages: vec![Message {
                role: Role::User,
                content: "hello".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            }],
            restoration: dilu_core::compression::ContextRestoration {
                recent_files: Vec::new(),
                active_skills: Vec::new(),
                tool_definitions: Vec::new(),
            },
        }
    }

    #[test]
    fn summary_prompt_build_stops_at_character_limit_without_splitting_utf8() {
        let mut output = String::new();
        let mut remaining = 101;
        append_limited(&mut output, &mut remaining, &"界".repeat(1_000_000));
        assert_eq!(output.chars().count(), 101);
        assert_eq!(output.len(), 303);
        assert_eq!(remaining, 0);
    }

    #[test]
    fn provider_summary_uses_model_text_on_success() {
        let executor =
            ProviderSummaryExecutor::new(Arc::new(MockProvider { fail: false }), "test-model");
        let summary = executor.summarize(&sample_input()).expect("succeeds");
        assert_eq!(summary, "model summary of the exchange");
    }

    #[test]
    fn provider_summary_falls_back_to_local_on_failure() {
        let executor =
            ProviderSummaryExecutor::new(Arc::new(MockProvider { fail: true }), "test-model");
        let summary = executor.summarize(&sample_input()).expect("local fallback");
        assert!(summary.contains(FALLBACK_MARKER), "{summary}");
        assert!(summary.contains("user: hello"), "{summary}");
    }

    #[test]
    fn provider_summary_falls_back_on_empty_text() {
        struct EmptyProvider;
        impl NativePlugin for EmptyProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.empty",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::SummaryExecutor(&LocalSummaryExecutor)
            }
        }
        impl Provider for EmptyProvider {
            fn vendor(&self) -> &VendorId {
                &TEST_CUSTOM_VENDOR
            }

            fn protocol(&self) -> ProtocolId {
                ProtocolId::OpenAiChat
            }
            fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                Ok(ModelResponse {
                    text: "  ".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                })
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }
        let executor = ProviderSummaryExecutor::new(Arc::new(EmptyProvider), "test-model");
        let summary = executor.summarize(&sample_input()).expect("local fallback");
        assert!(summary.contains(FALLBACK_MARKER), "{summary}");
    }

    #[test]
    fn provider_summary_emits_one_usage_summary_only_on_success() {
        struct Capture(Arc<Mutex<Vec<serde_json::Value>>>);
        impl dilu_core::events::EventSubscriber for Capture {
            fn on_event(&self, event: &dilu_core::events::LifecycleEvent) {
                if let Ok(mut rows) = self.0.lock() {
                    rows.push(event.to_json());
                }
            }
        }
        let observed = Arc::new(Mutex::new(Vec::new()));
        let mut bus = EventBus::new();
        bus.subscribe(Box::new(Capture(observed.clone())));
        let slot = Arc::new(Mutex::new(Some(Arc::new(bus))));

        let success =
            ProviderSummaryExecutor::new(Arc::new(MockProvider { fail: false }), "test-model")
                .with_event_bus_slot(slot.clone());
        success.summarize(&sample_input()).expect("summary ok");
        let rows = observed.lock().expect("capture lock");
        let completed: Vec<_> = rows
            .iter()
            .filter(|row| row["event"] == "provider_completed")
            .collect();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0]["provider_id"], "custom");
        assert_eq!(completed[0]["model"], "test-model");
        assert_eq!(completed[0]["usage_summary"]["total_tokens"], 6);
        drop(rows);

        let failure =
            ProviderSummaryExecutor::new(Arc::new(MockProvider { fail: true }), "test-model")
                .with_event_bus_slot(slot);
        failure.summarize(&sample_input()).expect("fallback");
        let rows = observed.lock().expect("capture lock");
        assert_eq!(
            rows.iter()
                .filter(|row| row["event"] == "provider_completed")
                .count(),
            1
        );
    }
}
