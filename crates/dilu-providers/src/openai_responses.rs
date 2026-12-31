use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, ProtocolId, Provider, ProviderError, Role,
    TokenUsage, ToolCall, VendorId, base64_encode_image,
};
use serde_json::{Value, json};

use std::collections::BTreeMap;

use crate::auth::{ProviderAuth, post_json_authenticated};
use crate::http::{ProviderHttpClient, validate_provider_endpoint};
use crate::util::{
    invalid_response, nested_optional_u64, optional_reported_cost_microusd, parse_named_usage,
    require_api_key, required_string, validate_usage,
};

pub struct OpenAiResponsesProvider {
    client: ProviderHttpClient,
    endpoint: String,
    auth: ProviderAuth,
    headers: BTreeMap<String, String>,
    vendor: VendorId,
}

impl OpenAiResponsesProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build(
            "https://api.openai.com/v1/responses".to_owned(),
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
            ProviderAuth::bearer(api_key),
            BTreeMap::new(),
            VendorId::from_static("openai"),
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

impl NativePlugin for OpenAiResponsesProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.openai_responses",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for OpenAiResponsesProvider {
    fn vendor(&self) -> &VendorId {
        &self.vendor
    }

    fn protocol(&self) -> ProtocolId {
        ProtocolId::OpenAiResponses
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let mut instructions = Vec::new();
        let mut input = Vec::new();
        for message in &request.messages {
            match message.role {
                Role::System => instructions.push(message.content.clone()),
                Role::User => {
                    let content = if message.attachments.is_empty() {
                        Value::String(message.content.clone())
                    } else {
                        let mut blocks = Vec::new();
                        if !message.content.is_empty() {
                            blocks.push(json!({"type": "input_text", "text": message.content}));
                        }
                        for attachment in &message.attachments {
                            blocks.push(json!({
                                "type": "input_image",
                                "image_url": format!(
                                    "data:{};base64,{}",
                                    attachment.media_type,
                                    base64_encode_image(&attachment.data)
                                ),
                            }));
                        }
                        Value::Array(blocks)
                    };
                    input.push(json!({"role": "user", "content": content}));
                }
                Role::Assistant => {
                    if !message.content.is_empty() {
                        input.push(json!({
                            "role": "assistant",
                            "content": message.content,
                        }));
                    }
                    for tool_call in &message.tool_calls {
                        input.push(json!({
                            "type": "function_call",
                            "call_id": tool_call.id,
                            "name": tool_call.name,
                            "arguments": serde_json::to_string(&tool_call.arguments)
                                .map_err(|_| invalid_response())?,
                        }));
                    }
                }
                Role::Tool => {
                    let call_id = message
                        .tool_call_id
                        .as_deref()
                        .ok_or_else(invalid_response)?;
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": message.content,
                    }));
                }
            }
        }

        let mut body = json!({"model": request.model, "input": input});
        if !instructions.is_empty() {
            body["instructions"] = Value::String(instructions.join("\n"));
        }
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema,
                        })
                    })
                    .collect(),
            );
        }
        if let Some(max_output_tokens) = request.max_output_tokens {
            body["max_output_tokens"] = json!(max_output_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }

        let response = post_json_authenticated(
            &self.client,
            &self.endpoint,
            &self.auth,
            &self.headers,
            &body,
        )?;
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
    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(invalid_response)?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for item in output {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if let Some(content) = item.get("content").and_then(Value::as_array) {
                    for part in content {
                        if part.get("type").and_then(Value::as_str) == Some("output_text")
                            && let Some(part_text) = part.get("text").and_then(Value::as_str)
                        {
                            text.push_str(part_text);
                        }
                    }
                }
            }
            Some("function_call") => {
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid_response)?;
                tool_calls.push(ToolCall {
                    id: required_string(item, "call_id")?,
                    name: required_string(item, "name")?,
                    arguments: serde_json::from_str(arguments).map_err(|_| invalid_response())?,
                    provider_metadata: None,
                });
            }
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
    let mut usage = parse_named_usage(value, "input_tokens", "output_tokens")?;
    // ADR-0004 计量归一化：input_tokens 已含缓存命中，分解维度随
    // input_tokens_details.cached_tokens / cache_write_tokens 透出。
    usage.cache_read_tokens = nested_optional_u64(value, "input_tokens_details", "cached_tokens")?;
    usage.cache_creation_tokens =
        nested_optional_u64(value, "input_tokens_details", "cache_write_tokens")?;
    usage.reasoning_tokens =
        nested_optional_u64(value, "output_tokens_details", "reasoning_tokens")?;
    usage.reported_cost_microusd = optional_reported_cost_microusd(value, "cost");
    validate_usage(usage)
}
