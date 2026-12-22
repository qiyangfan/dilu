use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    ProviderId, Role, TokenUsage, ToolCall,
};
use serde_json::{Value, json};

use crate::http::{ProviderHttpClient, validate_loopback_endpoint};

pub struct OpenAiResponsesProvider {
    client: ProviderHttpClient,
    endpoint: String,
    api_key: String,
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
    fn id(&self) -> ProviderId {
        ProviderId::OpenAiResponses
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let mut instructions = Vec::new();
        let mut input = Vec::new();
        for message in &request.messages {
            match message.role {
                Role::System => instructions.push(message.content.clone()),
                Role::User => input.push(json!({
                    "role": "user",
                    "content": message.content,
                })),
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

        let response = self.client.post_json(
            &self.endpoint,
            &[("Authorization", &format!("Bearer {}", self.api_key))],
            &body,
        )?;
        parse_response(response)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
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
