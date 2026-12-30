mod support;

use dilu_core::{
    ImageAttachment, Message, ModelRequest, Provider, ProviderErrorKind, Role, TokenUsage,
    ToolDefinition,
};
use serde_json::{Value, json};

use dilu_providers::AnthropicProvider;

#[test]
fn sends_anthropic_messages_and_preserves_text_tools_and_usage()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"content":[{"type":"text","text":"done"},{"type":"tool_use","id":"call-1","name":"read_file","input":{"path":"README.md"}}],"usage":{"input_tokens":11,"output_tokens":7}}"#,
    )?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: vec![
            Message {
                role: Role::System,
                content: "Be concise".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            },
            Message {
                role: Role::User,
                content: "Read the README".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            },
        ],
        tools: vec![ToolDefinition {
            name: "read_file".to_owned(),
            description: "Read a workspace file".to_owned(),
            input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }],
        max_output_tokens: Some(512),
        temperature: None,
    };

    let response = provider.complete(&request)?;
    assert_eq!(response.text, "done");
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].id, "call-1");
    assert_eq!(response.tool_calls[0].name, "read_file");
    assert_eq!(
        response.tool_calls[0].arguments,
        json!({"path":"README.md"})
    );
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 11,
            output_tokens: 7,
            ..Default::default()
        })
    );

    let raw_request = worker.join().map_err(|_| "mock server panicked")??;
    assert!(raw_request.contains("x-api-key: test-key"));
    assert!(raw_request.contains("anthropic-version: 2023-06-01"));
    let body = raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?;
    let body: Value = serde_json::from_str(body)?;
    assert_eq!(body["system"], "Be concise");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["max_tokens"], 512);
    assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
    Ok(())
}

/// ADR-0004 计量归一化：Anthropic 的 base input_tokens 不含缓存，
/// 归一后 input_tokens = base + 缓存读 + 缓存写（与 OpenAI/Gemini 的
/// prompt 全量语义对齐），缓存维度单独可查不丢失。
#[test]
fn anthropic_usage_normalizes_cache_dimensions() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":11,"output_tokens":7,"cache_read_input_tokens":100,"cache_creation_input_tokens":20}}"#,
    )?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 131,
            output_tokens: 7,
            cache_read_tokens: Some(100),
            cache_creation_tokens: Some(20),
            ..TokenUsage::default()
        })
    );
    Ok(())
}

#[test]
fn anthropic_http_error_keeps_status_without_response_or_key()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once("401 Unauthorized", "test-key")?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };

    let error = match provider.complete(&request) {
        Err(error) => error,
        Ok(_) => return Err("expected provider HTTP error".into()),
    };
    assert_eq!(error.kind, ProviderErrorKind::HttpStatus);
    assert_eq!(error.status, Some(401));
    assert!(!error.to_string().contains("test-key"));
    worker.join().map_err(|_| "mock server panicked")??;
    Ok(())
}

#[test]
fn missing_anthropic_key_is_rejected() {
    let result = AnthropicProvider::with_endpoint("http://127.0.0.1:1/", "");
    assert!(matches!(
        result,
        Err(error) if error.kind == ProviderErrorKind::MissingCredential
    ));
}
/// 缺省输出上限显式化：Anthropic API 必填 max_tokens，缺省 1024 是
/// 防超长输出的既定决策（其余三家缺省不发字段交服务端默认）。
#[test]
fn anthropic_default_max_tokens_is_explicit() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":1,"output_tokens":1}}"#,
    )?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    provider.complete(&request)?;
    let raw_request = worker.join().map_err(|_| "mock server panicked")??;
    let body: Value =
        serde_json::from_str(raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?)?;
    assert_eq!(body["max_tokens"], 1024);
    Ok(())
}

/// 边界归一化契约（P2）：空且无工具调用的 assistant 不进请求体
/// （openai_responses 既定口径，四协议统一；Anthropic 对空 content 数组
/// 会 400）。
#[test]
fn anthropic_skips_empty_assistant_messages() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":1,"output_tokens":1}}"#,
    )?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: vec![
            Message {
                role: Role::User,
                content: "first".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            },
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            },
            Message {
                role: Role::User,
                content: "second".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            },
        ],
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    provider.complete(&request)?;
    let raw_request = worker.join().map_err(|_| "mock server panicked")??;
    let body: Value =
        serde_json::from_str(raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?)?;
    let messages = body["messages"].as_array().ok_or("messages array")?;
    assert_eq!(messages.len(), 2, "empty assistant must be skipped: {body}");
    Ok(())
}

#[test]
fn anthropic_usage_preserves_1h_write_thinking_and_rejects_bad_subsets()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":0,"output_tokens":12,"cache_read_input_tokens":90,"cache_creation_input_tokens":20,"cache_creation":{"ephemeral_1h_input_tokens":5},"output_tokens_details":{"thinking_tokens":4}}}"#,
    )?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 110,
            output_tokens: 12,
            cache_read_tokens: Some(90),
            cache_creation_tokens: Some(20),
            cache_write_1h_tokens: Some(5),
            reasoning_tokens: Some(4),
            reported_cost_microusd: None,
        })
    );

    for usage in [
        r#"{"input_tokens":10,"output_tokens":2,"cache_creation_input_tokens":5,"cache_creation":{"ephemeral_1h_input_tokens":6}}"#,
        r#"{"input_tokens":10,"output_tokens":2,"output_tokens_details":{"thinking_tokens":3}}"#,
        r#"{"input_tokens":-1,"output_tokens":2}"#,
    ] {
        let body = format!(r#"{{"content":[{{"type":"text","text":"bad"}}],"usage":{usage}}}"#);
        let (endpoint, _worker) = support::serve_once("200 OK", &body)?;
        let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
        let Err(error) = provider.complete(&request) else {
            return Err("invalid usage must fail".into());
        };
        assert_eq!(error.kind, ProviderErrorKind::InvalidResponse);
    }
    Ok(())
}

#[test]
fn anthropic_serializes_text_then_images_and_keeps_text_only_shape()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) =
        support::serve_once("200 OK", r#"{"content":[{"type":"text","text":"ok"}]}"#)?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "claude-test".to_owned(),
        messages: vec![Message {
            role: Role::User,
            content: "look".to_owned(),
            attachments: vec![
                ImageAttachment::from_bytes(
                    "image/png",
                    None,
                    vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3],
                ),
                ImageAttachment::from_bytes("image/jpeg", None, vec![0xff, 0xd8, 0xff, 1]),
            ],
            tool_calls: Vec::new(),
            tool_call_id: None,
        }],
        tools: Vec::new(),
        max_output_tokens: Some(64),
        temperature: None,
    };
    provider.complete(&request)?;
    let raw = worker.join().map_err(|_| "mock server panicked")??;
    let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).ok_or("missing body")?)?;
    assert_eq!(
        body["messages"][0]["content"][0],
        json!({"type":"text","text":"look"})
    );
    assert_eq!(body["messages"][0]["content"][1]["type"], "image");
    assert_eq!(
        body["messages"][0]["content"][1]["source"]["media_type"],
        "image/png"
    );
    assert_eq!(
        body["messages"][0]["content"][1]["source"]["data"],
        "iVBORw0KGgoBAgM="
    );
    assert_eq!(
        body["messages"][0]["content"][2]["source"]["media_type"],
        "image/jpeg"
    );
    assert_eq!(
        body["messages"][0]["content"][2]["source"]["data"],
        "/9j/AQ=="
    );

    let (endpoint, worker) =
        support::serve_once("200 OK", r#"{"content":[{"type":"text","text":"ok"}]}"#)?;
    let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key")?;
    let mut plain = request.clone();
    plain.messages[0].attachments.clear();
    provider.complete(&plain)?;
    let raw = worker.join().map_err(|_| "mock server panicked")??;
    let body: Value = serde_json::from_str(raw.split("\r\n\r\n").nth(1).ok_or("missing body")?)?;
    assert_eq!(body["messages"][0]["content"], "look");
    Ok(())
}
