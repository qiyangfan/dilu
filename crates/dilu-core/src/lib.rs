pub mod agent;
pub mod approval;
pub mod audit;
pub mod compression;
pub mod docs_gen;
pub mod events;
pub mod hooks;
pub mod instructions;
pub mod memory;
pub mod plugins;
pub mod skills;
pub mod symbol;
pub mod syntax;
pub mod task_budget;
pub mod tools;
pub mod trace;
pub mod trust;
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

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

pub trait Provider: NativePlugin + Send + Sync {
    fn id(&self) -> ProviderId;
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError>;
    fn metadata(&self, model: &str) -> ModelMetadata;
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
