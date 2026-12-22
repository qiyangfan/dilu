use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    ProviderId, Role, TokenUsage, ToolCall,
};
use serde_json::{Value, json};

use crate::http::{ProviderHttpClient, validate_loopback_endpoint};

pub struct OpenAiChatProvider(OpenAiChatClient);

pub struct OpenAiCompatibleProvider(OpenAiChatClient);

struct OpenAiChatClient {
    client: ProviderHttpClient,
    endpoint: String,
    api_key: Option<String>,
}

impl OpenAiChatProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build("https://api.openai.com/v1/chat/completions", api_key.into())
    }

    pub fn with_endpoint(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let endpoint = endpoint.into();
        validate_loopback_endpoint(&endpoint)?;
        Self::build(&endpoint, api_key.into())
    }

    fn build(endpoint: &str, api_key: String) -> Result<Self, ProviderError> {
        if api_key.trim().is_empty() {
            return Err(ProviderError::new(
                ProviderErrorKind::MissingCredential,
                None,
            ));
        }
        Ok(Self(OpenAiChatClient {
            client: ProviderHttpClient::new()?,
            endpoint: endpoint.to_owned(),
            api_key: Some(api_key),
        }))
    }
}

impl OpenAiCompatibleProvider {
    pub fn new(base_url: impl AsRef<str>, api_key: Option<&str>) -> Result<Self, ProviderError> {
        let base_url = base_url.as_ref().trim_end_matches('/');
        validate_loopback_endpoint(base_url)?;
        let api_key = api_key
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        Ok(Self(OpenAiChatClient {
            client: ProviderHttpClient::new()?,
            endpoint: format!("{base_url}/chat/completions"),
            api_key,
        }))
    }
}

impl NativePlugin for OpenAiChatProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.openai_chat",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl NativePlugin for OpenAiCompatibleProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.openai_compatible",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for OpenAiChatProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAiChat
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.0.complete(request)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
    }
}

impl Provider for OpenAiCompatibleProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAiCompatible
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.0.complete(request)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
    }
}

impl OpenAiChatClient {
    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let mut body = json!({
            "model": request.model,
            "messages": serialize_messages(request)?,
        });
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": tool.name,
                                "description": tool.description,
                                "parameters": tool.input_schema,
                            },
                        })
                    })
                    .collect(),
            );
        }
        if let Some(max_output_tokens) = request.max_output_tokens {
            body["max_completion_tokens"] = json!(max_output_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }

        let headers = self
            .api_key
            .as_deref()
            .map(|key| vec![("Authorization", format!("Bearer {key}"))])
            .unwrap_or_default();
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let response = self.client.post_json(&self.endpoint, &headers, &body)?;
        parse_chat_response(response)
    }
}

fn serialize_messages(request: &ModelRequest) -> Result<Vec<Value>, ProviderError> {
    request
        .messages
        .iter()
        .map(|message| {
            let role = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            let mut value = json!({"role": role, "content": message.content});
            if let Some(tool_call_id) = &message.tool_call_id {
                value["tool_call_id"] = Value::String(tool_call_id.clone());
            }
            if !message.tool_calls.is_empty() {
                value["tool_calls"] = Value::Array(
                    message
                        .tool_calls
                        .iter()
                        .map(|tool_call| {
                            Ok(json!({
                                "id": tool_call.id,
                                "type": "function",
                                "function": {
                                    "name": tool_call.name,
                                    "arguments": serde_json::to_string(&tool_call.arguments)
                                        .map_err(|_| invalid_response())?,
                                },
                            }))
                        })
                        .collect::<Result<Vec<_>, ProviderError>>()?,
                );
            }
            Ok(value)
        })
        .collect()
}

fn parse_chat_response(response: Value) -> Result<ModelResponse, ProviderError> {
    let message = response
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
        .and_then(|choice| choice.get("message"))
        .ok_or_else(invalid_response)?;
    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tool_calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|calls| calls.iter().map(parse_tool_call).collect())
        .transpose()?
        .unwrap_or_default();
    let usage = response.get("usage").map(parse_usage).transpose()?;

    Ok(ModelResponse {
        text,
        tool_calls,
        usage,
    })
}

fn parse_tool_call(call: &Value) -> Result<ToolCall, ProviderError> {
    let function = call.get("function").ok_or_else(invalid_response)?;
    let arguments = function
        .get("arguments")
        .and_then(Value::as_str)
        .ok_or_else(invalid_response)?;
    Ok(ToolCall {
        id: required_string(call, "id")?,
        name: required_string(function, "name")?,
        arguments: serde_json::from_str(arguments).map_err(|_| invalid_response())?,
        provider_metadata: None,
    })
}

fn parse_usage(value: &Value) -> Result<TokenUsage, ProviderError> {
    Ok(TokenUsage {
        input_tokens: required_u64(value, "prompt_tokens")?,
        output_tokens: required_u64(value, "completion_tokens")?,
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
