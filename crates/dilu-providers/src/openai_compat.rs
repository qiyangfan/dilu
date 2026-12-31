//! OpenAI chat-completions 线协议共享实现。
//!
//! 走同一 wire 协议的 provider（OpenAI、DeepSeek、本地兼容端点）共用这里的
//! 请求序列化与响应解析；provider 间的真实差异（max-token 参数名、usage
//! 缓存兜底、凭据可否缺省）以配置表达，新增 provider 沿现有字段接入，
//! 不再复制解析代码。

use dilu_core::{
    ModelRequest, ModelResponse, ProviderError, Role, TokenUsage, ToolCall, base64_encode_image,
};
use serde_json::{Value, json};

use std::collections::BTreeMap;

use crate::auth::{ProviderAuth, post_json_authenticated};
use crate::http::ProviderHttpClient;
use crate::util::{
    invalid_response, is_empty_assistant, nested_optional_u64, optional_reported_cost_microusd,
    optional_u64, required_string, required_u64, validate_usage,
};

/// provider 间的线协议差异配置。
pub(crate) struct OpenAiCompatConfig {
    /// max 输出 token 的请求字段名（OpenAI 新口径与部分网关的旧口径不同）。
    pub max_tokens_field: &'static str,
    /// usage 缺 `prompt_tokens` 时是否回退 `prompt_cache_hit/miss_tokens` 之和（DeepSeek 行为）。
    pub usage_cache_fallback: bool,
}

impl OpenAiCompatConfig {
    pub const OPENAI: Self = Self {
        max_tokens_field: "max_completion_tokens",
        usage_cache_fallback: false,
    };

    pub const DEEPSEEK: Self = Self {
        max_tokens_field: "max_tokens",
        usage_cache_fallback: true,
    };

    /// 本地/第三方网关旧口径（vLLM/ollama/llama.cpp 等不认 OpenAI 新口径
    /// 字段）：max-token 走 "max_tokens"，usage 缓存拆分兜底同 DeepSeek。
    pub const COMPAT: Self = Self {
        max_tokens_field: "max_tokens",
        usage_cache_fallback: true,
    };
}

pub(crate) struct OpenAiCompatClient {
    client: ProviderHttpClient,
    endpoint: String,
    auth: ProviderAuth,
    headers: BTreeMap<String, String>,
    max_tokens_field: &'static str,
    usage_cache_fallback: bool,
}

impl OpenAiCompatClient {
    pub(crate) fn new(
        endpoint: String,
        api_key: Option<String>,
        config: OpenAiCompatConfig,
    ) -> Result<Self, ProviderError> {
        let auth = api_key.map_or(ProviderAuth::None, ProviderAuth::bearer);
        Self::new_configured(endpoint, auth, BTreeMap::new(), config)
    }

    pub(crate) fn new_configured(
        endpoint: String,
        auth: ProviderAuth,
        headers: BTreeMap<String, String>,
        config: OpenAiCompatConfig,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            client: ProviderHttpClient::new()?,
            endpoint,
            auth,
            headers,
            max_tokens_field: config.max_tokens_field,
            usage_cache_fallback: config.usage_cache_fallback,
        })
    }

    pub(crate) fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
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
            body[self.max_tokens_field] = json!(max_output_tokens);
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
        parse_chat_response(response, self.usage_cache_fallback)
    }
}

fn serialize_messages(request: &ModelRequest) -> Result<Vec<Value>, ProviderError> {
    request
        .messages
        .iter()
        .map(|message| {
            // 边界归一化（P2 契约）：空且无工具调用的 assistant 不发；
            // Tool 消息缺 tool_call_id 属会话记录损坏，本地快速失败不
            // 静默透传服务端（与另三家同口径）。
            if is_empty_assistant(message) {
                return Ok(None);
            }
            if message.role == Role::Tool && message.tool_call_id.is_none() {
                return Err(invalid_response());
            }
            let role = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            let content = if message.role == Role::User && !message.attachments.is_empty() {
                let mut blocks = Vec::new();
                if !message.content.is_empty() {
                    blocks.push(json!({"type": "text", "text": message.content}));
                }
                for attachment in &message.attachments {
                    blocks.push(json!({
                        "type": "image_url",
                        "image_url": {
                            "url": format!(
                                "data:{};base64,{}",
                                attachment.media_type,
                                base64_encode_image(&attachment.data)
                            ),
                        },
                    }));
                }
                Value::Array(blocks)
            } else {
                Value::String(message.content.clone())
            };
            let mut value = json!({"role": role, "content": content});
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
            Ok(Some(value))
        })
        .collect::<Result<Vec<Option<Value>>, ProviderError>>()
        .map(|values| values.into_iter().flatten().collect())
}

fn parse_chat_response(
    response: Value,
    usage_cache_fallback: bool,
) -> Result<ModelResponse, ProviderError> {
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
    let usage = response
        .get("usage")
        .map(|value| parse_usage(value, usage_cache_fallback))
        .transpose()?;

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

fn parse_usage(value: &Value, cache_fallback: bool) -> Result<TokenUsage, ProviderError> {
    let prompt_tokens = match value.get("prompt_tokens") {
        Some(raw) => Some(raw.as_u64().ok_or_else(invalid_response)?),
        None => None,
    };
    let hit = optional_u64(value, "prompt_cache_hit_tokens")?;
    let miss = optional_u64(value, "prompt_cache_miss_tokens")?;
    let input_tokens = match prompt_tokens {
        Some(tokens) => tokens,
        None if cache_fallback => {
            // DeepSeek 会把缓存命中拆到 prompt_cache_hit_tokens / prompt_cache_miss_tokens，
            // 两者之和等于真实输入量；标准 prompt_tokens 缺失时用这个和兜底。
            if hit.is_none() && miss.is_none() {
                return Err(invalid_response());
            }
            hit.unwrap_or(0)
                .checked_add(miss.unwrap_or(0))
                .ok_or_else(invalid_response)?
        }
        None => return Err(invalid_response()),
    };
    // ADR-0004 计量归一化：prompt_tokens 已含缓存命中，input_tokens 保持
    // 全量口径；缓存读 = details.cached_tokens（OpenAI 系）或
    // prompt_cache_hit_tokens（DeepSeek 系）。显式零保留 Some(0)，缺字段才 None。
    let cache_read = match nested_optional_u64(value, "prompt_tokens_details", "cached_tokens")? {
        Some(cached) => Some(cached),
        None => hit,
    };
    let cache_write = nested_optional_u64(value, "prompt_tokens_details", "cache_write_tokens")?;
    let reasoning =
        match nested_optional_u64(value, "completion_tokens_details", "reasoning_tokens")? {
            Some(reasoning) => Some(reasoning),
            None => optional_u64(value, "reasoning_tokens")?,
        };
    validate_usage(TokenUsage {
        input_tokens,
        output_tokens: required_u64(value, "completion_tokens")?,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_write,
        cache_write_1h_tokens: None,
        reasoning_tokens: reasoning,
        reported_cost_microusd: optional_reported_cost_microusd(value, "cost"),
    })
}
