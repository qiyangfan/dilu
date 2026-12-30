mod support;

use dilu_core::{
    ImageAttachment, Message, ModelRequest, Provider, ProviderId, Role, TokenUsage, ToolDefinition,
};
use serde_json::{Value, json};

use dilu_providers::{OpenAiChatProvider, OpenAiCompatibleProvider};

fn request() -> ModelRequest {
    ModelRequest {
        model: "gpt-test".to_owned(),
        messages: vec![Message {
            role: Role::User,
            content: "Read the README".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }],
        tools: vec![ToolDefinition {
            name: "read_file".to_owned(),
            description: "Read a workspace file".to_owned(),
            input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }],
        max_output_tokens: Some(512),
        temperature: Some(0.2),
    }
}

#[test]
fn chat_completions_preserves_text_tool_calls_and_usage() -> Result<(), Box<dyn std::error::Error>>
{
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"done","tool_calls":[{"id":"call-1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"README.md\"}"}}]}}],"usage":{"prompt_tokens":11,"completion_tokens":7}}"#,
    )?;
    let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;

    assert_eq!(response.text, "done");
    assert_eq!(response.tool_calls.len(), 1);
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
    assert!(
        raw_request
            .to_ascii_lowercase()
            .contains("authorization: bearer test-key")
    );
    let body = raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?;
    let body: Value = serde_json::from_str(body)?;
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    assert_eq!(body["max_completion_tokens"], 512);
    Ok(())
}

/// ADR-0004 计量归一化：chat-completions 的 prompt_tokens 已含缓存命中，
/// input_tokens 保持全量口径，缓存读作为分解维度单独透出。
#[test]
fn chat_usage_normalizes_cached_tokens_dimension() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens":50,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":32}}}"#,
    )?;
    let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 50,
            output_tokens: 7,
            cache_read_tokens: Some(32),
            cache_creation_tokens: None,
            ..TokenUsage::default()
        })
    );
    Ok(())
}

#[test]
fn local_compatible_endpoint_allows_missing_key_without_fallback()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) =
        support::serve_once("200 OK", r#"{"choices":[{"message":{"content":"local"}}]}"#)?;
    let provider = OpenAiCompatibleProvider::new(&endpoint, None)?;
    assert_eq!(provider.id(), ProviderId::OpenAiCompatible);
    assert_eq!(provider.complete(&request())?.text, "local");
    let raw_request = worker.join().map_err(|_| "mock server panicked")??;
    assert!(!raw_request.to_ascii_lowercase().contains("authorization:"));
    Ok(())
}

#[test]
fn local_unavailable_endpoint_returns_transport_error_without_fallback()
-> Result<(), Box<dyn std::error::Error>> {
    let provider = OpenAiCompatibleProvider::new("http://127.0.0.1:9", None)?;
    let result = provider.complete(&request());
    assert!(matches!(
        result,
        Err(error) if error.kind == dilu_core::ProviderErrorKind::Transport
    ));
    Ok(())
}
/// COMPAT 档位（P2）：OpenAiCompatibleProvider 面向本地/第三方网关，
/// max-token 字段走旧口径 "max_tokens"（vLLM/ollama 等不认新口径字段），
/// usage 缓存拆分兜底同样开启。
#[test]
fn local_compatible_endpoint_uses_legacy_max_tokens_field() -> Result<(), Box<dyn std::error::Error>>
{
    let (endpoint, worker) =
        support::serve_once("200 OK", r#"{"choices":[{"message":{"content":"local"}}]}"#)?;
    let provider = OpenAiCompatibleProvider::new(&endpoint, None)?;
    provider.complete(&request())?;
    let raw_request = worker.join().map_err(|_| "mock server panicked")??;
    let body: Value =
        serde_json::from_str(raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?)?;
    assert_eq!(body["max_tokens"], 512, "legacy field expected: {body}");
    assert!(
        body.get("max_completion_tokens").is_none(),
        "new-field name must not be sent to compatible endpoints"
    );
    Ok(())
}

/// 边界归一化契约（P2）：Tool 消息缺 tool_call_id 属会话记录损坏，本地
/// InvalidResponse 快速失败，不静默透传给服务端（与另三家同口径）。
#[test]
fn chat_tool_message_without_call_id_fails_locally() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) =
        support::serve_once("200 OK", r#"{"choices":[{"message":{"content":"done"}}]}"#)?;
    let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
        messages: vec![Message {
            role: Role::Tool,
            content: "orphan result".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }],
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let error = match provider.complete(&request) {
        Err(error) => error,
        Ok(_) => return Err("missing tool_call_id must fail locally".into()),
    };
    assert_eq!(error.kind, dilu_core::ProviderErrorKind::InvalidResponse);
    Ok(())
}

/// 边界归一化契约（P2）：空且无工具调用的 assistant 不进请求体。
#[test]
fn chat_skips_empty_assistant_messages() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) =
        support::serve_once("200 OK", r#"{"choices":[{"message":{"content":"done"}}]}"#)?;
    let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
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
    assert_eq!(messages.len(), 1, "empty assistant must be skipped: {body}");
    Ok(())
}

#[test]
fn chat_usage_reads_reasoning_and_cache_write() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens":100,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":60,"cache_write_tokens":10},"completion_tokens_details":{"reasoning_tokens":12}}}"#,
    )?;
    let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 100,
            output_tokens: 40,
            cache_read_tokens: Some(60),
            cache_creation_tokens: Some(10),
            cache_write_1h_tokens: None,
            reasoning_tokens: Some(12),
            reported_cost_microusd: None,
        })
    );
    Ok(())
}

#[test]
fn chat_usage_preserves_zero_cache_and_rejects_invalid_usage()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens":50,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":0}}}"#,
    )?;
    let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;
    assert_eq!(
        response.usage.ok_or("missing usage")?.cache_read_tokens,
        Some(0)
    );

    for usage in [
        r#"{"prompt_tokens":10,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":11}}"#,
        r#"{"prompt_tokens":10,"completion_tokens":2,"completion_tokens_details":{"reasoning_tokens":3}}"#,
        r#"{"prompt_tokens":10.5,"completion_tokens":2}"#,
        r#"{"prompt_tokens":10}"#,
    ] {
        let body = format!(r#"{{"choices":[{{"message":{{"content":"bad"}}}}],"usage":{usage}}}"#);
        let (endpoint, _worker) = support::serve_once("200 OK", &body)?;
        let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
        let Err(error) = provider.complete(&request()) else {
            return Err("invalid usage must fail".into());
        };
        assert_eq!(error.kind, dilu_core::ProviderErrorKind::InvalidResponse);
    }
    Ok(())
}

fn image_request() -> ModelRequest {
    let mut request = request();
    request.messages[0].content = "look".to_owned();
    request.messages[0].attachments = vec![
        ImageAttachment::from_bytes(
            "image/png",
            None,
            vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3],
        ),
        ImageAttachment::from_bytes("image/jpeg", None, vec![0xff, 0xd8, 0xff, 1]),
    ];
    request
}

#[test]
fn chat_serializes_text_then_image_urls_including_compatible_path()
-> Result<(), Box<dyn std::error::Error>> {
    for compatible in [false, true] {
        let (endpoint, worker) =
            support::serve_once("200 OK", r#"{"choices":[{"message":{"content":"ok"}}]}"#)?;
        if compatible {
            let provider = OpenAiCompatibleProvider::new(&endpoint, None)?;
            provider.complete(&image_request())?;
        } else {
            let provider = OpenAiChatProvider::with_endpoint(&endpoint, "test-key")?;
            provider.complete(&image_request())?;
        }
        let raw = worker.join().map_err(|_| "mock server panicked")??;
        let body: Value =
            serde_json::from_str(raw.split("\r\n\r\n").nth(1).ok_or("missing body")?)?;
        let content = &body["messages"][0]["content"];
        assert_eq!(content[0], json!({"type":"text","text":"look"}));
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/png;base64,iVBORw0KGgoBAgM="
        );
        assert_eq!(
            content[2]["image_url"]["url"],
            "data:image/jpeg;base64,/9j/AQ=="
        );
    }
    Ok(())
}
