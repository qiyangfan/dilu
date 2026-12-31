use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, ProtocolId, Provider, ProviderError,
    ProviderErrorKind, Role, TokenUsage, ToolCall, VendorId, base64_encode_image,
};
use serde_json::{Value, json};

use std::collections::BTreeMap;

use crate::auth::{ProviderAuth, post_json_authenticated};
use crate::http::{ProviderHttpClient, validate_provider_endpoint};
use crate::util::{
    invalid_response, is_empty_assistant, nested_optional_u64, optional_u64, require_api_key,
    required_string, required_u64, validate_usage,
};

pub struct AnthropicProvider {
    client: ProviderHttpClient,
    endpoint: String,
    auth: ProviderAuth,
    headers: BTreeMap<String, String>,
    vendor: VendorId,
}

/// Anthropic API 的 max_tokens 必填；缺省 1024 是防超长输出计费的既定
/// 下限（其余三家缺省不发字段交服务端默认），显式化为常量锁定跨厂商差异。
const ANTHROPIC_DEFAULT_MAX_OUTPUT_TOKENS: u32 = 1024;

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build(
            "https://api.anthropic.com/v1/messages".to_owned(),
            api_key.into(),
        )
    }

    pub fn with_endpoint(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let endpoint = endpoint.into();
        validate_provider_endpoint(&endpoint)?;
        Self::build(endpoint, api_key.into())
    }

    fn build(endpoint: String, api_key: String) -> Result<Self, ProviderError> {
        let api_key = require_api_key(api_key)?;
        Self::build_configured(
            endpoint,
            ProviderAuth::x_api_key(api_key),
            BTreeMap::new(),
            VendorId::from_static("anthropic"),
        )
    }

    pub(crate) fn build_configured(
        endpoint: String,
        auth: ProviderAuth,
        headers: BTreeMap<String, String>,
        vendor: VendorId,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            client: ProviderHttpClient::new()?,
            endpoint,
            auth,
            headers,
            vendor,
        })
    }
}

impl NativePlugin for AnthropicProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.anthropic",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for AnthropicProvider {
    fn vendor(&self) -> &VendorId {
        &self.vendor
    }

    fn protocol(&self) -> ProtocolId {
        ProtocolId::Anthropic
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let mut system = Vec::new();
        let mut messages = Vec::new();
        for message in &request.messages {
            // 边界归一化（P2 契约）：空且无工具调用的 assistant 不发。
            if is_empty_assistant(message) {
                continue;
            }
            match message.role {
                Role::System => system.push(message.content.clone()),
                Role::User => {
                    let content = if message.attachments.is_empty() {
                        Value::String(message.content.clone())
                    } else {
                        let mut blocks = Vec::new();
                        if !message.content.is_empty() {
                            blocks.push(json!({"type": "text", "text": message.content}));
                        }
                        for attachment in &message.attachments {
                            blocks.push(json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": attachment.media_type,
                                    "data": base64_encode_image(&attachment.data),
                                },
                            }));
                        }
                        Value::Array(blocks)
                    };
                    messages.push(json!({"role": "user", "content": content}));
                }
                Role::Assistant => {
                    let mut content = Vec::new();
                    if !message.content.is_empty() {
                        content.push(json!({"type": "text", "text": message.content}));
                    }
                    for tool_call in &message.tool_calls {
                        content.push(json!({
                            "type": "tool_use",
                            "id": tool_call.id,
                            "name": tool_call.name,
                            "input": tool_call.arguments,
                        }));
                    }
                    messages.push(json!({"role": "assistant", "content": content}));
                }
                Role::Tool => {
                    let tool_call_id = message.tool_call_id.as_deref().ok_or_else(|| {
                        ProviderError::new(ProviderErrorKind::InvalidResponse, None)
                    })?;
                    messages.push(json!({
                        "role": "user",
                        "content": [{
                            "type": "tool_result",
                            "tool_use_id": tool_call_id,
                            "content": message.content,
                        }],
                    }));
                }
            }
        }

        let mut body = json!({
            "model": request.model,
            "max_tokens": request
                .max_output_tokens
                .unwrap_or(ANTHROPIC_DEFAULT_MAX_OUTPUT_TOKENS),
            "messages": messages,
        });
        if !system.is_empty() {
            body["system"] = Value::String(system.join("\n"));
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "name": tool.name,
                            "description": tool.description,
                            "input_schema": tool.input_schema,
                        })
                    })
                    .collect(),
            );
        }

        let mut headers = self.headers.clone();
        if !headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("anthropic-version"))
        {
            headers.insert("anthropic-version".to_owned(), "2023-06-01".to_owned());
        }
        let response =
            post_json_authenticated(&self.client, &self.endpoint, &self.auth, &headers, &body)?;
        parse_response(response)
    }

    fn metadata(&self, model: &str) -> ModelMetadata {
        crate::catalog::metadata(self.vendor(), model)
    }

    fn cost_summary(
        &self,
        model: &str,
        usage: Option<&dilu_core::usage::UsageRecord>,
        conditions: &dilu_core::usage::BillingConditions,
    ) -> Option<dilu_core::usage::CostSummary> {
        crate::pricing::estimate_cost(self.vendor(), model, usage, conditions)
    }
}

fn parse_response(response: Value) -> Result<ModelResponse, ProviderError> {
    let blocks = response
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(invalid_response)?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(value) = block.get("text").and_then(Value::as_str) {
                    text.push_str(value);
                }
            }
            Some("tool_use") => tool_calls.push(ToolCall {
                id: required_string(block, "id")?,
                name: required_string(block, "name")?,
                arguments: block.get("input").cloned().ok_or_else(invalid_response)?,
                provider_metadata: None,
            }),
            _ => {}
        }
    }
    let usage = response.get("usage").map(parse_usage).transpose()?;

    Ok(ModelResponse {
        text,
        tool_calls,
        usage,
    })
}

fn parse_usage(value: &Value) -> Result<TokenUsage, ProviderError> {
    // ADR-0004 计量归一化：Anthropic 的 base input_tokens 不含缓存，
    // 加总缓存读/写归一为「全部输入」口径（对齐 OpenAI/Gemini 的 prompt
    // 语义）；缓存维度随分解字段透出，缺字段保持 None 不猜。
    let base_input = required_u64(value, "input_tokens")?;
    let output_tokens = required_u64(value, "output_tokens")?;
    let cache_read = optional_u64(value, "cache_read_input_tokens")?;
    let cache_creation = optional_u64(value, "cache_creation_input_tokens")?;
    let cache_write_1h = nested_optional_u64(value, "cache_creation", "ephemeral_1h_input_tokens")?;
    let reasoning = nested_optional_u64(value, "output_tokens_details", "thinking_tokens")?;
    let input_tokens = base_input
        .checked_add(cache_read.unwrap_or(0))
        .and_then(|total| total.checked_add(cache_creation.unwrap_or(0)))
        .ok_or_else(invalid_response)?;
    validate_usage(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_creation,
        cache_write_1h_tokens: cache_write_1h,
        reasoning_tokens: reasoning,
        reported_cost_microusd: None,
    })
}
