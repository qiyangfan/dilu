use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use std::collections::BTreeMap;

use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, ProtocolId, Provider, ProviderError, Role,
    TokenUsage, ToolCall, VendorId, base64_encode_image,
};
use serde_json::{Value, json};

use crate::auth::{ProviderAuth, post_json_authenticated};
use crate::http::{ProviderHttpClient, validate_provider_endpoint};
use crate::util::{
    invalid_response, is_empty_assistant, optional_u64, parse_named_usage, require_api_key,
    required_string, validate_usage,
};

static NEXT_GEMINI_CALL_ID: AtomicU64 = AtomicU64::new(0);

fn next_call_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = NEXT_GEMINI_CALL_ID.fetch_add(1, Ordering::Relaxed);
    format!("gemini-call-{}-{timestamp}-{sequence}", std::process::id())
}

pub struct GeminiProvider {
    client: ProviderHttpClient,
    base_url: String,
    auth: ProviderAuth,
    headers: BTreeMap<String, String>,
    vendor: VendorId,
}

impl GeminiProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build(
            "https://generativelanguage.googleapis.com/v1beta".to_owned(),
            api_key.into(),
        )
    }

    pub fn with_base_url(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        validate_provider_endpoint(&base_url)?;
        Self::build(base_url, api_key.into())
    }

    fn build(base_url: String, api_key: String) -> Result<Self, ProviderError> {
        let api_key = require_api_key(api_key)?;
        Self::build_configured(
            base_url,
            ProviderAuth::x_goog_api_key(api_key),
            BTreeMap::new(),
            VendorId::from_static("google"),
        )
    }

    pub(crate) fn build_configured(
        base_url: String,
        auth: ProviderAuth,
        headers: BTreeMap<String, String>,
        vendor: VendorId,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            client: ProviderHttpClient::new()?,
            base_url: base_url.trim_end_matches('/').to_owned(),
            auth,
            headers,
            vendor,
        })
    }
}

impl NativePlugin for GeminiProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.gemini",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for GeminiProvider {
    fn vendor(&self) -> &VendorId {
        &self.vendor
    }

    fn protocol(&self) -> ProtocolId {
        ProtocolId::Gemini
    }

    fn default_model(&self) -> Option<&'static str> {
        Some("gemini-3.5-flash-lite")
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let mut system = Vec::new();
        let mut contents = Vec::new();
        let mut tool_names = BTreeMap::new();
        for message in &request.messages {
            // 边界归一化（P2 契约）：空且无工具调用的 assistant 不发。
            if is_empty_assistant(message) {
                continue;
            }
            match message.role {
                Role::System => system.push(message.content.clone()),
                Role::User => {
                    let parts = if message.attachments.is_empty() {
                        vec![json!({"text": message.content})]
                    } else {
                        let mut parts = Vec::new();
                        if !message.content.is_empty() {
                            parts.push(json!({"text": message.content}));
                        }
                        for attachment in &message.attachments {
                            parts.push(json!({
                                "inline_data": {
                                    "mime_type": attachment.media_type,
                                    "data": base64_encode_image(&attachment.data),
                                },
                            }));
                        }
                        parts
                    };
                    contents.push(json!({"role": "user", "parts": parts}));
                }
                Role::Assistant => {
                    let mut parts = Vec::new();
                    if !message.content.is_empty() {
                        parts.push(json!({"text": message.content}));
                    }
                    for tool_call in &message.tool_calls {
                        tool_names.insert(tool_call.id.clone(), tool_call.name.clone());
                        // thoughtSignature 在 part 顶层（不在 functionCall 内），放 functionCall
                        // 里会报 Unknown name 400；首轮响应原样回传即可。
                        let mut part = json!({
                            "functionCall": {
                                "name": tool_call.name,
                                "args": tool_call.arguments,
                            },
                        });
                        if let Some(signature) = &tool_call.provider_metadata {
                            part["thoughtSignature"] = signature.clone();
                        }
                        parts.push(part);
                    }
                    contents.push(json!({"role": "model", "parts": parts}));
                }
                Role::Tool => {
                    let call_id = message
                        .tool_call_id
                        .as_deref()
                        .ok_or_else(invalid_response)?;
                    let name = tool_names.get(call_id).ok_or_else(invalid_response)?;
                    contents.push(json!({
                        "role": "user",
                        "parts": [{
                            "functionResponse": {
                                "name": name,
                                "response": {"result": message.content},
                            },
                        }],
                    }));
                }
            }
        }

        let mut body = json!({"contents": contents});
        if !system.is_empty() {
            body["systemInstruction"] = json!({"parts": [{"text": system.join("\n")}]});
        }
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(vec![json!({
                "functionDeclarations": request
                    .tools
                    .iter()
                    .map(|tool| json!({
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": strip_unsupported_schema_keys(tool.input_schema.clone()),
                    }))
                    .collect::<Vec<_>>(),
            })]);
        }
        let mut generation_config = serde_json::Map::new();
        if let Some(max_output_tokens) = request.max_output_tokens {
            generation_config.insert("maxOutputTokens".to_owned(), json!(max_output_tokens));
        }
        if let Some(temperature) = request.temperature {
            generation_config.insert("temperature".to_owned(), json!(temperature));
        }
        if !generation_config.is_empty() {
            body["generationConfig"] = Value::Object(generation_config);
        }

        let endpoint = if self.base_url.contains("{model}") {
            self.base_url
                .replace("{model}", &percent_encode(&request.model))
        } else {
            format!(
                "{}/models/{}:generateContent",
                self.base_url,
                percent_encode(&request.model),
            )
        };
        let response =
            post_json_authenticated(&self.client, &endpoint, &self.auth, &self.headers, &body)?;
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
    let parts = response
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(Value::as_array)
        .ok_or_else(invalid_response)?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for part in parts {
        if let Some(value) = part.get("text").and_then(Value::as_str) {
            text.push_str(value);
        }
        if let Some(function_call) = part.get("functionCall") {
            tool_calls.push(ToolCall {
                id: next_call_id(),
                name: required_string(function_call, "name")?,
                arguments: function_call
                    .get("args")
                    .cloned()
                    .ok_or_else(invalid_response)?,
                // Gemini 要求多轮回传历史 functionCall 时原样带回 thoughtSignature
                //（在 functionCall 所在 part 顶层，不在 functionCall 内），否则 400；
                // 存进 provider_metadata 由本适配器在下一轮请求时放回。
                provider_metadata: part.get("thoughtSignature").cloned(),
            });
        }
    }
    let usage = response.get("usageMetadata").map(parse_usage).transpose()?;

    Ok(ModelResponse {
        text,
        tool_calls,
        usage,
    })
}

fn parse_usage(value: &Value) -> Result<TokenUsage, ProviderError> {
    let mut usage = parse_named_usage(value, "promptTokenCount", "candidatesTokenCount")?;
    // ADR-0004 计量归一化：promptTokenCount 已含缓存命中，input_tokens 保持
    // 全量口径，cachedContentTokenCount 映射为缓存读分解维度。
    usage.cache_read_tokens = optional_u64(value, "cachedContentTokenCount")?;
    // Gemini candidatesTokenCount 不含思考 token；thoughtsTokenCount 并入
    // 计费输出并记为 reasoning 子集，总数只加归一化 output 一次。
    let thoughts = optional_u64(value, "thoughtsTokenCount")?;
    if let Some(thoughts) = thoughts {
        usage.output_tokens = usage
            .output_tokens
            .checked_add(thoughts)
            .ok_or_else(invalid_response)?;
        usage.reasoning_tokens = Some(thoughts);
    }
    validate_usage(usage)
}

/// Gemini 的 Schema 子集不认 `additionalProperties`、`minLength` 等 JSON Schema 通用
/// 关键字，带了就整请求 400；发出前递归剥掉，保留 type/properties/required/description/items。
fn strip_unsupported_schema_keys(value: Value) -> Value {
    const UNSUPPORTED: [&str; 7] = [
        "additionalProperties",
        "minLength",
        "maxLength",
        "minimum",
        "maximum",
        "pattern",
        "default",
    ];
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, _)| !UNSUPPORTED.contains(&key.as_str()))
                .map(|(key, child)| (key, strip_unsupported_schema_keys(child)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(strip_unsupported_schema_keys)
                .collect(),
        ),
        other => other,
    }
}

fn percent_encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(output, "%{byte:02X}");
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::strip_unsupported_schema_keys;
    use serde_json::json;

    #[test]
    fn strips_unsupported_schema_keys_recursively() {
        let schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "minLength": 1, "description": "file"},
                "nested": {"type": "object", "additionalProperties": false,
                    "items": {"type": "string", "pattern": "x"}}
            },
            "required": ["path"],
            "additionalProperties": false
        });
        assert_eq!(
            strip_unsupported_schema_keys(schema),
            json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "file"},
                    "nested": {"type": "object", "items": {"type": "string"}}
                },
                "required": ["path"]
            })
        );
    }
}
