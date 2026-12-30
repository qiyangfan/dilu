mod support;

use dilu_core::{
    ImageAttachment, Message, ModelRequest, Provider, Role, TokenUsage, ToolCall, ToolDefinition,
};
use serde_json::{Value, json};

use dilu_providers::OpenAiResponsesProvider;

#[test]
fn responses_preserves_text_tools_usage_and_function_history()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]},{"type":"function_call","call_id":"call-current","name":"read_file","arguments":"{\"path\":\"Cargo.toml\"}"}],"usage":{"input_tokens":13,"output_tokens":5}}"#,
    )?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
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
                content: "Read the Cargo file".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            },
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-old".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: json!({"path":"Cargo.toml"}),
                    provider_metadata: None,
                }],
                tool_call_id: None,
                attachments: Vec::new(),
            },
            Message {
                role: Role::Tool,
                content: "[package]".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: Some("call-old".to_owned()),
                attachments: Vec::new(),
            },
        ],
        tools: vec![ToolDefinition {
            name: "read_file".to_owned(),
            description: "Read a workspace file".to_owned(),
            input_schema: json!({"type":"object"}),
        }],
        max_output_tokens: Some(256),
        temperature: None,
    };

    let response = provider.complete(&request)?;
    assert_eq!(response.text, "done");
    assert_eq!(response.tool_calls.len(), 1);
    assert_eq!(response.tool_calls[0].id, "call-current");
    assert_eq!(
        response.tool_calls[0].arguments,
        json!({"path":"Cargo.toml"})
    );
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 13,
            output_tokens: 5,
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
    assert_eq!(body["instructions"], "Be concise");
    assert_eq!(body["input"][1]["type"], "function_call");
    assert_eq!(body["input"][2]["type"], "function_call_output");
    assert_eq!(body["tools"][0]["name"], "read_file");
    assert_eq!(body["max_output_tokens"], 256);
    Ok(())
}

/// ADR-0004 计量归一化：Responses 的 input_tokens 已含缓存命中，
/// input_tokens_details.cached_tokens 映射为缓存读分解维度。
#[test]
fn responses_usage_normalizes_cached_tokens_dimension() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],"usage":{"input_tokens":13,"output_tokens":5,"input_tokens_details":{"cached_tokens":8}}}"#,
    )?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 13,
            output_tokens: 5,
            cache_read_tokens: Some(8),
            cache_creation_tokens: None,
            ..TokenUsage::default()
        })
    );
    Ok(())
}

#[test]
fn responses_http_error_keeps_status_without_response_or_key()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once("401 Unauthorized", "test-key")?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };

    let error = match provider.complete(&request) {
        Err(error) => error,
        Ok(_) => return Err("expected provider HTTP error".into()),
    };
    assert_eq!(error.kind, dilu_core::ProviderErrorKind::HttpStatus);
    assert_eq!(error.status, Some(401));
    assert!(!error.to_string().contains("test-key"));
    worker.join().map_err(|_| "mock server panicked")??;
    Ok(())
}

#[test]
fn missing_openai_responses_key_is_rejected() {
    let result = OpenAiResponsesProvider::with_endpoint("http://127.0.0.1:1/", "");
    assert!(matches!(
        result,
        Err(error) if error.kind == dilu_core::ProviderErrorKind::MissingCredential
    ));
}

#[test]
fn responses_usage_reads_cache_write_and_reasoning_details()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],"usage":{"input_tokens":100,"output_tokens":40,"input_tokens_details":{"cached_tokens":60,"cache_write_tokens":10},"output_tokens_details":{"reasoning_tokens":12}}}"#,
    )?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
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
fn responses_usage_rejects_bad_subsets() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],"usage":{"input_tokens":10,"output_tokens":2,"input_tokens_details":{"cached_tokens":11}}}"#,
    )?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let Err(error) = provider.complete(&request) else {
        return Err("invalid usage must fail".into());
    };
    assert_eq!(error.kind, dilu_core::ProviderErrorKind::InvalidResponse);
    Ok(())
}

/// 归一化不使用 provider 原生 total；缺少缓存写拆分时保持未知而不是零。
#[test]
fn responses_usage_ignores_native_total_and_keeps_missing_cache_write_unknown()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"done"}]}],"usage":{"input_tokens":100,"output_tokens":40,"total_tokens":7,"input_tokens_details":{"cached_tokens":60},"output_tokens_details":{"reasoning_tokens":12}}}"#,
    )?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
    let usage = response.usage.ok_or("missing usage")?;
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.output_tokens, 40);
    assert_eq!(usage.cache_read_tokens, Some(60));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.reasoning_tokens, Some(12));
    assert_eq!(
        dilu_core::usage::UsageRecord::from_token_usage(&usage).total_tokens(),
        Some(140)
    );
    Ok(())
}

#[test]
fn responses_serializes_text_then_input_images() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"ok"}]}]}"#,
    )?;
    let provider = OpenAiResponsesProvider::with_endpoint(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gpt-test".to_owned(),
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
    let content = &body["input"][0]["content"];
    assert_eq!(content[0], json!({"type":"input_text","text":"look"}));
    assert_eq!(content[1]["type"], "input_image");
    assert_eq!(
        content[1]["image_url"],
        "data:image/png;base64,iVBORw0KGgoBAgM="
    );
    assert_eq!(content[2]["image_url"], "data:image/jpeg;base64,/9j/AQ==");
    Ok(())
}
