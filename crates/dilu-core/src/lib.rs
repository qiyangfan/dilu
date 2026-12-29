pub mod agent;
pub mod approval;
pub mod audit;
pub mod compression;
pub mod docs_gen;
pub mod events;
pub mod fsutil;
pub mod hooks;
pub mod instructions;
pub mod memory;
pub mod plugins;
pub mod sink;
pub mod skills;
pub mod symbol;
pub mod syntax;
pub mod task_budget;
pub mod tools;
pub mod trace;
pub mod trust;
pub mod usage;
pub mod user_question;
pub(crate) mod virtual_tools;

use std::collections::{BTreeMap, BTreeSet};

use crate::plugins::NativePlugin;
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
    /// 提供方私有元数据（如 Gemini 的 thoughtSignature），多轮回传时原样透传，
    /// 其他提供方忽略。不参与 PartialEq 语义比较的除外——这里参与，签名为空时 None。
    pub provider_metadata: Option<Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
}

/// 归一化用量（ADR-0004：计量归一化，四协议原文口径不外泄）：
/// `input_tokens` 是全部输入 token（含缓存命中/写入，与 OpenAI/Gemini 的
/// prompt 语义对齐）；Anthropic 的 base `input_tokens` 不含缓存，直连层
/// 加总缓存读/写后归一。所有明细字段都是上述总数的子集，不重复计费；
/// 厂商响应缺字段时保持 None（不猜），显式零保留 Some(0)。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub cache_write_1h_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    /// provider 直接回报的官方费用（微美元）；多数厂商不提供，保持 None。
    pub reported_cost_microusd: Option<u64>,
}

impl TokenUsage {
    /// 校验子集不变量与溢出。异常响应必须转成协议错误，不截断或饱和。
    pub fn validate(&self) -> Result<(), UsageValidationError> {
        if let (Some(read), Some(write)) = (self.cache_read_tokens, self.cache_creation_tokens) {
            let cached = read
                .checked_add(write)
                .ok_or(UsageValidationError::Overflow)?;
            if cached > self.input_tokens {
                return Err(UsageValidationError::CacheExceedsInput);
            }
        } else if let Some(read) = self.cache_read_tokens
            && read > self.input_tokens
        {
            return Err(UsageValidationError::CacheExceedsInput);
        } else if let Some(write) = self.cache_creation_tokens
            && write > self.input_tokens
        {
            return Err(UsageValidationError::CacheExceedsInput);
        }
        if let Some(write_1h) = self.cache_write_1h_tokens {
            let write = self
                .cache_creation_tokens
                .ok_or(UsageValidationError::OneHourWriteWithoutWrite)?;
            if write_1h > write {
                return Err(UsageValidationError::OneHourWriteExceedsWrite);
            }
        }
        if let Some(reasoning) = self.reasoning_tokens
            && reasoning > self.output_tokens
        {
            return Err(UsageValidationError::ReasoningExceedsOutput);
        }
        self.input_tokens
            .checked_add(self.output_tokens)
            .ok_or(UsageValidationError::Overflow)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageValidationError {
    Overflow,
    CacheExceedsInput,
    OneHourWriteWithoutWrite,
    OneHourWriteExceedsWrite,
    ReasoningExceedsOutput,
}

impl std::fmt::Display for UsageValidationError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Overflow => "usage token total overflowed",
            Self::CacheExceedsInput => "cache tokens exceed input tokens",
            Self::OneHourWriteWithoutWrite => {
                "one-hour cache write reported without total cache write"
            }
            Self::OneHourWriteExceedsWrite => "one-hour cache write exceeds total cache write",
            Self::ReasoningExceedsOutput => "reasoning tokens exceed output tokens",
        })
    }
}

impl std::error::Error for UsageValidationError {}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Option<TokenUsage>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ProviderId {
    Anthropic,
    OpenAiChat,
    OpenAiResponses,
    Gemini,
    OpenAiCompatible,
    DeepSeek,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ModelCapability {
    ToolCalls,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelMetadata {
    pub capabilities: Option<BTreeSet<ModelCapability>>,
    pub context_window: Option<u32>,
    /// 厂商窗口口径；未说明时使用 `Unspecified`，不能冒充仅输入口径。
    pub context_window_scope: Option<crate::usage::ContextWindowScope>,
    /// 厂商模型资料出处与核验日期（随窗口一并展示可信度）。
    pub context_window_source: Option<&'static str>,
    pub context_window_verified_at: Option<&'static str>,
    pub input_price_microusd_per_million: Option<u64>,
    pub output_price_microusd_per_million: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ModelRegistry {
    models: BTreeMap<(ProviderId, String), ModelMetadata>,
}

impl ModelRegistry {
    pub fn register(
        &mut self,
        provider: ProviderId,
        model: impl Into<String>,
        metadata: ModelMetadata,
    ) -> Option<ModelMetadata> {
        self.models.insert((provider, model.into()), metadata)
    }

    pub fn get(&self, provider: ProviderId, model: &str) -> Option<&ModelMetadata> {
        self.models.get(&(provider, model.to_owned()))
    }

    pub fn validate_request(
        &self,
        provider: ProviderId,
        request: &ModelRequest,
    ) -> Result<(), ProviderError> {
        let Some(metadata) = self.get(provider, &request.model) else {
            return Ok(());
        };
        let Some(capabilities) = &metadata.capabilities else {
            return Ok(());
        };

        if !request.tools.is_empty() && !capabilities.contains(&ModelCapability::ToolCalls) {
            return Err(ProviderError::new(
                ProviderErrorKind::UnsupportedCapability,
                None,
            ));
        }

        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderErrorKind {
    HttpStatus,
    Transport,
    /// 整体/分相位超时（P2 细分）：与 DNS/TLS 等传输失败分开，上层按类
    /// 分流（重试策略只重试超时类；超时通常值得重试，连接被拒不值得）。
    Timeout,
    InvalidResponse,
    UnsupportedCapability,
    MissingCredential,
    InvalidEndpoint,
    ResponseTooLarge,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub status: Option<u16>,
}

impl ProviderError {
    #[must_use]
    pub const fn new(kind: ProviderErrorKind, status: Option<u16>) -> Self {
        Self { kind, status }
    }
}

impl std::fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.kind, self.status) {
            (ProviderErrorKind::HttpStatus, Some(status)) => {
                write!(formatter, "provider returned HTTP status {status}")
            }
            (ProviderErrorKind::HttpStatus, None) => {
                formatter.write_str("provider returned an HTTP error")
            }
            (ProviderErrorKind::Transport, _) => formatter.write_str("provider transport failed"),
            (ProviderErrorKind::Timeout, _) => formatter.write_str("provider request timed out"),
            (ProviderErrorKind::InvalidResponse, _) => {
                formatter.write_str("provider response was invalid")
            }
            (ProviderErrorKind::UnsupportedCapability, _) => {
                formatter.write_str("provider does not support the requested capability")
            }
            (ProviderErrorKind::MissingCredential, _) => {
                formatter.write_str("provider credential is missing")
            }
            (ProviderErrorKind::InvalidEndpoint, _) => {
                formatter.write_str("provider endpoint is not permitted")
            }
            (ProviderErrorKind::ResponseTooLarge, _) => {
                formatter.write_str("provider response exceeded the size limit")
            }
        }
    }
}

impl std::error::Error for ProviderError {}

/// 零工具单发调用（收敛J/P3）：三处手工组装（btw 视图、AI 代审、摘要）
/// 共一形状，不再各自拼 `ModelRequest`。messages 由调用方组装（btw 是
/// 多消息视图，其余为单条 prompt）。
pub fn complete_oneshot(
    provider: &dyn Provider,
    model: &str,
    messages: Vec<Message>,
    max_output_tokens: Option<u32>,
) -> Result<String, ProviderError> {
    provider
        .complete(&ModelRequest {
            model: model.to_owned(),
            messages,
            tools: Vec::new(),
            max_output_tokens,
            temperature: None,
        })
        .map(|response| response.text)
}

pub trait Provider: NativePlugin + Send + Sync {
    fn id(&self) -> ProviderId;
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError>;
    fn metadata(&self, model: &str) -> ModelMetadata;

    /// 基于请求实际计费条件与 provider usage 返回费用；默认未知。
    fn cost_summary(
        &self,
        _model: &str,
        _usage: Option<&usage::UsageRecord>,
        _conditions: &usage::BillingConditions,
    ) -> Option<usage::CostSummary> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_metadata_defaults_to_unknown() {
        let metadata = ModelMetadata::default();

        assert!(metadata.capabilities.is_none());
        assert!(metadata.context_window.is_none());
        assert!(metadata.input_price_microusd_per_million.is_none());
        assert!(metadata.output_price_microusd_per_million.is_none());
    }

    fn request_with_tool() -> ModelRequest {
        ModelRequest {
            model: "model-x".to_owned(),
            messages: Vec::new(),
            tools: vec![ToolDefinition {
                name: "read_file".to_owned(),
                description: "Read a file".to_owned(),
                input_schema: json!({"type": "object"}),
            }],
            max_output_tokens: None,
            temperature: None,
        }
    }

    #[test]
    fn model_registry_keeps_registered_metadata() {
        let metadata = ModelMetadata::default();
        let mut registry = ModelRegistry::default();
        registry.register(ProviderId::Anthropic, "model-x", metadata.clone());

        assert_eq!(
            registry.get(ProviderId::Anthropic, "model-x"),
            Some(&metadata)
        );
    }

    #[test]
    fn model_registry_rejects_known_unsupported_tool_calls() {
        let metadata = ModelMetadata {
            capabilities: Some(BTreeSet::new()),
            ..ModelMetadata::default()
        };
        let mut registry = ModelRegistry::default();
        registry.register(ProviderId::Anthropic, "model-x", metadata);

        let result = registry.validate_request(ProviderId::Anthropic, &request_with_tool());

        assert!(matches!(
            result,
            Err(error) if error.kind == ProviderErrorKind::UnsupportedCapability
        ));
    }

    #[test]
    fn unknown_capabilities_are_not_reported_as_unsupported() {
        let mut registry = ModelRegistry::default();
        registry.register(ProviderId::Anthropic, "model-x", ModelMetadata::default());

        assert!(
            registry
                .validate_request(ProviderId::Anthropic, &request_with_tool())
                .is_ok()
        );
    }

    #[test]
    fn provider_error_exposes_only_category_and_status() {
        let error = ProviderError::new(ProviderErrorKind::HttpStatus, Some(401));

        assert_eq!(error.kind, ProviderErrorKind::HttpStatus);
        assert_eq!(error.status, Some(401));
        assert_eq!(error.to_string(), "provider returned HTTP status 401");
    }

    #[test]
    fn model_response_preserves_tool_call_arguments() {
        let response = ModelResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: "call-1".to_owned(),
                name: "edit_file".to_owned(),
                arguments: json!({"path": "src/main.rs", "line": 8}),
                provider_metadata: None,
            }],
            usage: None,
        };

        assert_eq!(
            response.tool_calls[0].arguments,
            json!({"path": "src/main.rs", "line": 8})
        );
    }
}
