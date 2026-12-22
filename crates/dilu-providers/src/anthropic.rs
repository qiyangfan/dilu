use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    ProviderId, Role, TokenUsage, ToolCall,
};
use serde_json::{Value, json};

use crate::http::{ProviderHttpClient, validate_loopback_endpoint};

pub struct AnthropicProvider {
    client: ProviderHttpClient,
    endpoint: String,
    api_key: String,
}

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
        validate_loopback_endpoint(&endpoint)?;
        Self::build(endpoint, api_key.into())
    }

    fn build(endpoint: String, api_key: String) -> Result<Self, ProviderError> {
        if api_key.trim().is_empty() {
            return Err(ProviderError::new(
                ProviderErrorKind::MissingCredential,
                None,
            ));
        }

        Ok(Self {
            client: ProviderHttpClient::new()?,
            endpoint,
            api_key,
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
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let mut system = Vec::new();
        let mut messages = Vec::new();
        for message in &request.messages {
            match message.role {
                Role::System => system.push(message.content.clone()),
                Role::User => messages.push(json!({
                    "role": "user",
                    "content": message.content,
                })),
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
            "max_tokens": request.max_output_tokens.unwrap_or(1024),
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

        let response = self.client.post_json(
            &self.endpoint,
            &[
                ("x-api-key", &self.api_key),
                ("anthropic-version", "2023-06-01"),
            ],
            &body,
        )?;
        parse_response(response)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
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
    Ok(TokenUsage {
        input_tokens: required_u64(value, "input_tokens")?,
        output_tokens: required_u64(value, "output_tokens")?,
    })
}

fn required_string(value: &Value, key: &str) -> Result<String, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(invalid_response)
}

fn required_u64(value: &Value, key: &str) -> Result<u64, ProviderError> {
    value
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(invalid_response)
}

fn invalid_response() -> ProviderError {
    ProviderError::new(ProviderErrorKind::InvalidResponse, None)
}
