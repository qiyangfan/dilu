mod support;

use dilu_core::{
    ImageAttachment, Message, ModelRequest, Provider, Role, TokenUsage, ToolDefinition,
};
use serde_json::{Value, json};

use dilu_providers::GeminiProvider;

#[test]
fn gemini_preserves_text_function_calls_and_usage() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"done"},{"functionCall":{"name":"read_file","args":{"path":"README.md"}}}]}}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":7}}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test+/key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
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
        temperature: Some(0.2),
    };

    let response = provider.complete(&request)?;
    assert_eq!(response.text, "done");
    assert_eq!(response.tool_calls.len(), 1);
    assert!(response.tool_calls[0].id.starts_with("gemini-call-"));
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
            .contains("x-goog-api-key: test+/key")
    );
    assert!(!raw_request.contains("?key="));
    let body = raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?;
    let body: Value = serde_json::from_str(body)?;
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Be concise");
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(
        body["tools"][0]["functionDeclarations"][0]["name"],
        "read_file"
    );
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 512);
    Ok(())
}

/// ADR-0004 计量归一化：promptTokenCount 已含缓存命中，input_tokens 保持
/// 全量口径，cachedContentTokenCount 映射为缓存读分解维度。
#[test]
fn gemini_usage_normalizes_cached_content_dimension() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"done"}]}}],"usageMetadata":{"promptTokenCount":50,"candidatesTokenCount":7,"cachedContentTokenCount":30}}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 50,
            output_tokens: 7,
            cache_read_tokens: Some(30),
            cache_creation_tokens: None,
            ..TokenUsage::default()
        })
    );
    Ok(())
}

#[test]
fn gemini_tool_call_ids_do_not_repeat_across_completions() -> Result<(), Box<dyn std::error::Error>>
{
    let response = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"read_file","args":{"path":"README.md"}}}]}}]}"#;
    let (first_endpoint, first_worker) = support::serve_once("200 OK", response)?;
    let first_provider = GeminiProvider::with_base_url(&first_endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let first = first_provider.complete(&request)?;
    first_worker
        .join()
        .map_err(|_| "first mock server panicked")??;

    let (second_endpoint, second_worker) = support::serve_once("200 OK", response)?;
    let second_provider = GeminiProvider::with_base_url(&second_endpoint, "test-key")?;
    let second = second_provider.complete(&request)?;

    assert_ne!(first.tool_calls[0].id, second.tool_calls[0].id);
    second_worker
        .join()
        .map_err(|_| "second mock server panicked")??;
    Ok(())
}

#[test]
fn gemini_http_error_keeps_status_without_response_or_key() -> Result<(), Box<dyn std::error::Error>>
{
    let (endpoint, worker) = support::serve_once("401 Unauthorized", "test-key")?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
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
fn missing_gemini_key_is_rejected() {
    let result = GeminiProvider::with_base_url("http://127.0.0.1:1", "");
    assert!(matches!(
        result,
        Err(error) if error.kind == dilu_core::ProviderErrorKind::MissingCredential
    ));
}

#[test]
#[ignore = "requires GEMINI_API_KEY and makes a real API request"]
fn live_gemini_smoke() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GEMINI_API_KEY")?;
    let provider = GeminiProvider::new(api_key)?;
    let request = ModelRequest {
        model: "gemini-3.5-flash-lite".to_owned(),
        messages: vec![Message {
            role: Role::User,
            content: "Reply with exactly OK".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }],
        tools: Vec::new(),
        max_output_tokens: Some(16),
        temperature: None,
    };
    let response = provider.complete(&request)?;
    assert!(!response.text.trim().is_empty());
    Ok(())
}

/// 边界归一化契约（P2）：空且无工具调用的 assistant 不进请求体（Gemini
/// 对空 parts 数组会 400）。
#[test]
fn gemini_skips_empty_assistant_messages() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"done"}]}}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1}}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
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
    let contents = body["contents"].as_array().ok_or("contents array")?;
    assert_eq!(contents.len(), 2, "empty assistant must be skipped: {body}");
    Ok(())
}

#[test]
fn gemini_usage_adds_thoughts_to_output_and_records_subset()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"done"}]}}],"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":7,"thoughtsTokenCount":5,"cachedContentTokenCount":0}}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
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
            output_tokens: 12,
            cache_read_tokens: Some(0),
            cache_creation_tokens: None,
            cache_write_1h_tokens: None,
            reasoning_tokens: Some(5),
            reported_cost_microusd: None,
        })
    );
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"done"}]}}],"usageMetadata":{"promptTokenCount":-1,"candidatesTokenCount":7}}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let Err(error) = provider.complete(&request) else {
        return Err("negative usage must fail".into());
    };
    assert_eq!(error.kind, dilu_core::ProviderErrorKind::InvalidResponse);
    Ok(())
}

/// 原生 totalTokenCount 与归一化 total 口径不同，忽略原生总数并保留缓存写未知。
#[test]
fn gemini_usage_ignores_native_total_and_keeps_missing_cache_write_unknown()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"done"}]}}],"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":7,"thoughtsTokenCount":5,"cachedContentTokenCount":20,"totalTokenCount":9}}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
        messages: Vec::new(),
        tools: Vec::new(),
        max_output_tokens: None,
        temperature: None,
    };
    let response = provider.complete(&request)?;
    let usage = response.usage.ok_or("missing usage")?;
    assert_eq!(usage.input_tokens, 100);
    assert_eq!(usage.output_tokens, 12);
    assert_eq!(usage.cache_read_tokens, Some(20));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.reasoning_tokens, Some(5));
    assert_eq!(
        dilu_core::usage::UsageRecord::from_token_usage(&usage).total_tokens(),
        Some(112)
    );
    Ok(())
}

#[test]
fn gemini_serializes_text_then_inline_images() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#,
    )?;
    let provider = GeminiProvider::with_base_url(&endpoint, "test-key")?;
    let request = ModelRequest {
        model: "gemini-test".to_owned(),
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
    let parts = &body["contents"][0]["parts"];
    assert_eq!(parts[0], json!({"text":"look"}));
    assert_eq!(parts[1]["inline_data"]["mime_type"], "image/png");
    assert_eq!(parts[1]["inline_data"]["data"], "iVBORw0KGgoBAgM=");
    assert_eq!(parts[2]["inline_data"]["mime_type"], "image/jpeg");
    assert_eq!(parts[2]["inline_data"]["data"], "/9j/AQ==");
    Ok(())
}
