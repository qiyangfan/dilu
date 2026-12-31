//! AWS Bedrock Converse 协议适配器。
//!
//! 线协议：POST `/model/{modelId}/converse`，请求/响应结构与 Anthropic、OpenAI
//! 都不同（system 顶层、content block、toolUse/toolResult、inferenceConfig、
//! toolConfig.toolSpec.inputSchema.json）。认证由统一 HTTP 层注入（SigV4 或
//! Bedrock bearer token），本适配器只负责序列化与响应归一化。

use std::collections::BTreeMap;

use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, ProtocolId, Provider, ProviderError,
    ProviderErrorKind, Role, TokenUsage, ToolCall, VendorId, base64_encode_image,
};
use serde_json::{Value, json};

use crate::auth::{ProviderAuth, post_json_authenticated};
use crate::http::ProviderHttpClient;
use crate::util::{
    invalid_response, is_empty_assistant, optional_u64, required_string, required_u64,
    validate_usage,
};

pub struct BedrockConverseProvider {
    client: ProviderHttpClient,
    endpoint: String,
    auth: ProviderAuth,
    headers: BTreeMap<String, String>,
    vendor: VendorId,
}

impl BedrockConverseProvider {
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

impl NativePlugin for BedrockConverseProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.aws_bedrock",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for BedrockConverseProvider {
    fn vendor(&self) -> &VendorId {
        &self.vendor
    }

    fn protocol(&self) -> ProtocolId {
        ProtocolId::BedrockConverse
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        let body = serialize_request(request)?;
        let endpoint = if self.endpoint.contains("{model}") {
            self.endpoint
                .replace("{model}", &percent_encode_segment(&request.model))
        } else {
            self.endpoint.clone()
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

fn serialize_request(request: &ModelRequest) -> Result<Value, ProviderError> {
    let mut system = Vec::new();
    // Bedrock Converse 要求 role 在 user/assistant 间交替；连续同角色块先合并。
    let mut messages: Vec<(String, Vec<Value>)> = Vec::new();
    for message in &request.messages {
        if is_empty_assistant(message) {
            continue;
        }
        match message.role {
            Role::System => system.push(json!({"text": message.content})),
            Role::User => {
                let mut blocks = Vec::new();
                if !message.content.is_empty() || message.attachments.is_empty() {
                    blocks.push(json!({"text": message.content}));
                }
                for attachment in &message.attachments {
                    let format = image_format(&attachment.media_type)?;
                    blocks.push(json!({
                        "image": {
                            "format": format,
                            "source": {"bytes": base64_encode_image(&attachment.data)},
                        },
                    }));
                }
                push_message(&mut messages, "user", blocks);
            }
            Role::Assistant => {
                let mut blocks = Vec::new();
                if !message.content.is_empty() {
                    blocks.push(json!({"text": message.content}));
                }
                for tool_call in &message.tool_calls {
                    blocks.push(json!({
                        "toolUse": {
                            "toolUseId": tool_call.id,
                            "name": tool_call.name,
                            "input": tool_call.arguments,
                        },
                    }));
                }
                push_message(&mut messages, "assistant", blocks);
            }
            Role::Tool => {
                let tool_use_id = message
                    .tool_call_id
                    .as_deref()
                    .ok_or_else(invalid_response)?;
                push_message(
                    &mut messages,
                    "user",
                    vec![json!({
                        "toolResult": {
                            "toolUseId": tool_use_id,
                            "content": [{"text": message.content}],
                        },
                    })],
                );
            }
        }
    }

    let mut body = json!({
        "messages": messages
            .into_iter()
            .map(|(role, content)| json!({"role": role, "content": content}))
            .collect::<Vec<_>>(),
    });
    if !system.is_empty() {
        body["system"] = Value::Array(system);
    }
    if !request.tools.is_empty() {
        body["toolConfig"] = json!({
            "tools": request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "toolSpec": {
                            "name": tool.name,
                            "description": tool.description,
                            "inputSchema": {"json": tool.input_schema},
                        },
                    })
                })
                .collect::<Vec<_>>(),
        });
    }
    let mut inference_config = serde_json::Map::new();
    if let Some(max_output_tokens) = request.max_output_tokens {
        inference_config.insert("maxTokens".to_owned(), json!(max_output_tokens));
    }
    if let Some(temperature) = request.temperature {
        inference_config.insert("temperature".to_owned(), json!(temperature));
    }
    if !inference_config.is_empty() {
        body["inferenceConfig"] = Value::Object(inference_config);
    }
    Ok(body)
}

fn push_message(messages: &mut Vec<(String, Vec<Value>)>, role: &str, blocks: Vec<Value>) {
    if blocks.is_empty() {
        return;
    }
    if let Some((last_role, last_blocks)) = messages.last_mut()
        && last_role == role
    {
        last_blocks.extend(blocks);
    } else {
        messages.push((role.to_owned(), blocks));
    }
}

fn image_format(media_type: &str) -> Result<&'static str, ProviderError> {
    match media_type {
        "image/png" => Ok("png"),
        "image/jpeg" => Ok("jpeg"),
        "image/webp" => Ok("webp"),
        "image/gif" => Ok("gif"),
        _ => Err(ProviderError::new(ProviderErrorKind::InvalidResponse, None)),
    }
}

fn parse_response(response: Value) -> Result<ModelResponse, ProviderError> {
    let content = response
        .get("output")
        .and_then(|output| output.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .ok_or_else(invalid_response)?;
    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for block in content {
        if let Some(part) = block.get("text").and_then(Value::as_str) {
            text.push_str(part);
        }
        if let Some(tool_use) = block.get("toolUse") {
            tool_calls.push(ToolCall {
                id: required_string(tool_use, "toolUseId")?,
                name: required_string(tool_use, "name")?,
                arguments: tool_use
                    .get("input")
                    .cloned()
                    .ok_or_else(invalid_response)?,
                provider_metadata: None,
            });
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
    let base_input = required_u64(value, "inputTokens")?;
    let output_tokens = required_u64(value, "outputTokens")?;
    let cache_read = optional_u64(value, "cacheReadInputTokens")?;
    let cache_write = optional_u64(value, "cacheWriteInputTokens")?;
    // 与 Anthropic 同口径：inputTokens 为未缓存基准，缓存读/写另列，归一后
    // input_tokens 表示全部输入；缓存维度同时透出给费用计算。
    let input_tokens = base_input
        .checked_add(cache_read.unwrap_or(0))
        .and_then(|value| value.checked_add(cache_write.unwrap_or(0)))
        .ok_or_else(invalid_response)?;
    validate_usage(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens: cache_read,
        cache_creation_tokens: cache_write,
        ..TokenUsage::default()
    })
}

fn percent_encode_segment(input: &str) -> String {
    let mut output = String::new();
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            output.push(char::from(byte));
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;
    use dilu_core::ImageAttachment;

    fn message(
        role: Role,
        content: &str,
        attachments: Vec<ImageAttachment>,
        tool_calls: Vec<ToolCall>,
        tool_call_id: Option<&str>,
    ) -> dilu_core::Message {
        dilu_core::Message {
            role,
            content: content.to_owned(),
            attachments,
            tool_calls,
            tool_call_id: tool_call_id.map(str::to_owned),
        }
    }

    fn request(model: &str, messages: Vec<dilu_core::Message>) -> ModelRequest {
        ModelRequest {
            model: model.to_owned(),
            messages,
            tools: Vec::new(),
            max_output_tokens: None,
            temperature: None,
        }
    }

    fn user_message(text: &str) -> dilu_core::Message {
        message(Role::User, text, Vec::new(), Vec::new(), None)
    }

    #[test]
    fn serializes_system_tools_images_and_inference() {
        let mut req = request(
            "anthropic.claude-sonnet-4-5-20250929-v1:0",
            vec![
                message(Role::System, "be helpful", Vec::new(), Vec::new(), None),
                message(
                    Role::User,
                    "look",
                    vec![ImageAttachment::from_bytes(
                        "image/png",
                        None,
                        vec![1_u8, 2, 3],
                    )],
                    Vec::new(),
                    None,
                ),
            ],
        );
        req.max_output_tokens = Some(256);
        req.temperature = Some(0.2);
        req.tools = vec![dilu_core::ToolDefinition {
            name: "read".to_owned(),
            description: "read file".to_owned(),
            input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        }];
        let body = serialize_request(&req).unwrap();
        assert_eq!(body["system"][0]["text"], "be helpful");
        assert_eq!(body["inferenceConfig"]["maxTokens"], 256);
        assert!((body["inferenceConfig"]["temperature"].as_f64().unwrap() - 0.2).abs() < 1e-6);
        assert_eq!(body["messages"][0]["content"][1]["image"]["format"], "png");
        assert_eq!(
            body["toolConfig"]["tools"][0]["toolSpec"]["inputSchema"]["json"]["type"],
            "object"
        );
    }

    #[test]
    fn merges_consecutive_tool_results_into_one_user_turn() {
        let req = request(
            "m",
            vec![
                user_message("go"),
                message(
                    Role::Assistant,
                    "",
                    Vec::new(),
                    vec![
                        ToolCall {
                            id: "a".to_owned(),
                            name: "read".to_owned(),
                            arguments: json!({"path": "a"}),
                            provider_metadata: None,
                        },
                        ToolCall {
                            id: "b".to_owned(),
                            name: "read".to_owned(),
                            arguments: json!({"path": "b"}),
                            provider_metadata: None,
                        },
                    ],
                    None,
                ),
                message(Role::Tool, "one", Vec::new(), Vec::new(), Some("a")),
                message(Role::Tool, "two", Vec::new(), Vec::new(), Some("b")),
            ],
        );
        let body = serialize_request(&req).unwrap();
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[2]["role"], "user");
        assert_eq!(messages[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(messages[2]["content"][0]["toolResult"]["toolUseId"], "a");
        assert_eq!(messages[1]["content"][0]["toolUse"]["toolUseId"], "a");
    }

    #[test]
    fn parses_text_tools_and_usage_with_cache_split() {
        let response = json!({
            "output": {"message": {"role": "assistant", "content": [
                {"text": "hello"},
                {"toolUse": {"toolUseId": "call-1", "name": "read", "input": {"path": "x"}}}
            ]}},
            "usage": {
                "inputTokens": 10,
                "outputTokens": 5,
                "cacheReadInputTokens": 3,
                "cacheWriteInputTokens": 2
            }
        });
        let parsed = parse_response(response).unwrap();
        assert_eq!(parsed.text, "hello");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id, "call-1");
        assert_eq!(parsed.tool_calls[0].arguments, json!({"path": "x"}));
        let usage = parsed.usage.unwrap();
        assert_eq!(usage.input_tokens, 15);
        assert_eq!(usage.output_tokens, 5);
        assert_eq!(usage.cache_read_tokens, Some(3));
        assert_eq!(usage.cache_creation_tokens, Some(2));
    }

    #[test]
    fn rejects_malformed_response_and_unknown_image_type() {
        assert!(parse_response(json!({"output": {}})).is_err());
        assert!(image_format("image/bmp").is_err());
        let req = request(
            "m",
            vec![message(Role::Tool, "x", Vec::new(), Vec::new(), None)],
        );
        assert!(serialize_request(&req).is_err());
    }
}
