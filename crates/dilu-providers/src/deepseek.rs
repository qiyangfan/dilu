use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    ProviderId, Role, TokenUsage, ToolCall,
};
use serde_json::{Value, json};

use crate::http::{ProviderHttpClient, validate_loopback_endpoint};

const OFFICIAL_ENDPOINT: &str = "https://api.deepseek.com/v1/chat/completions";

pub struct DeepSeekProvider(DeepSeekClient);

struct DeepSeekClient {
    client: ProviderHttpClient,
    endpoint: String,
    api_key: String,
}

impl DeepSeekProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build(OFFICIAL_ENDPOINT, api_key.into())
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
        Ok(Self(DeepSeekClient {
            client: ProviderHttpClient::new()?,
            endpoint: endpoint.to_owned(),
            api_key,
        }))
    }
}

impl NativePlugin for DeepSeekProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.deepseek",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for DeepSeekProvider {
    fn id(&self) -> ProviderId {
        ProviderId::DeepSeek
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.0.complete(request)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
    }
}

impl DeepSeekClient {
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
            body["max_tokens"] = json!(max_output_tokens);
        }
        if let Some(temperature) = request.temperature {
            body["temperature"] = json!(temperature);
        }

        let headers = [("Authorization", format!("Bearer {}", self.api_key))];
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
    // DeepSeek 会把缓存命中拆到 prompt_cache_hit_tokens / prompt_cache_miss_tokens，
    // 两者之和等于真实输入量；标准 prompt_tokens 缺失时用这个和兜底。
    let input_tokens = match value.get("prompt_tokens").and_then(Value::as_u64) {
        Some(tokens) => tokens,
        None => {
            let hit = value
                .get("prompt_cache_hit_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let miss = value
                .get("prompt_cache_miss_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            hit + miss
        }
    };
    Ok(TokenUsage {
        input_tokens,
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
