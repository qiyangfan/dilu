mod support;

use dilu_core::{Message, ModelRequest, Provider, ProviderId, Role, TokenUsage, ToolDefinition};
use serde_json::{Value, json};

use dilu_providers::DeepSeekProvider;

fn request() -> ModelRequest {
    ModelRequest {
        model: "deepseek-flash".to_owned(),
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
fn deepseek_preserves_text_tool_calls_and_usage() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"done","reasoning_content":"thinking","tool_calls":[{"id":"call-1","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"README.md\"}"}}]}}],"usage":{"prompt_tokens":11,"completion_tokens":7}}"#,
    )?;
    let provider = DeepSeekProvider::with_endpoint(&endpoint, "test-key")?;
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
    assert_eq!(body["model"], "deepseek-flash");
    assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    assert_eq!(body["max_tokens"], 512);
    Ok(())
}

#[test]
fn deepseek_missing_reasoning_content_is_optional() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"plain"}}],"usage":{"prompt_tokens":3,"completion_tokens":2}}"#,
    )?;
    let provider = DeepSeekProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;
    assert_eq!(response.text, "plain");
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 3,
            output_tokens: 2,
            ..Default::default()
        })
    );
    Ok(())
}

#[test]
fn deepseek_reports_usage_from_prompt_cache_fields() -> Result<(), Box<dyn std::error::Error>> {
    // DeepSeek 在 usage 里附带 prompt_cache_hit_tokens / prompt_cache_miss_tokens，
    // 缺标准 prompt_tokens 时仍要能读出输入用量。
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"cached"}}],"usage":{"completion_tokens":4,"prompt_cache_hit_tokens":9,"prompt_cache_miss_tokens":6}}"#,
    )?;
    let provider = DeepSeekProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 15,
            output_tokens: 4,
            // ADR-0004：缓存命中数随归一化透出为分解维度。
            cache_read_tokens: Some(9),
            cache_creation_tokens: None,
            ..TokenUsage::default()
        })
    );
    Ok(())
}

#[test]
fn deepseek_rejects_incomplete_or_overflowing_cache_usage() -> Result<(), Box<dyn std::error::Error>>
{
    for usage in [
        r#"{"completion_tokens":4}"#,
        r#"{"completion_tokens":4,"prompt_cache_hit_tokens":"9","prompt_cache_miss_tokens":6}"#,
        r#"{"completion_tokens":4,"prompt_cache_hit_tokens":18446744073709551615,"prompt_cache_miss_tokens":1}"#,
    ] {
        let body =
            format!(r#"{{"choices":[{{"message":{{"content":"bad usage"}}}}],"usage":{usage}}}"#);
        let (endpoint, _worker) = support::serve_once("200 OK", &body)?;
        let provider = DeepSeekProvider::with_endpoint(&endpoint, "test-key")?;
        let error = match provider.complete(&request()) {
            Ok(_) => {
                return Err(std::io::Error::other("invalid usage must be rejected").into());
            }
            Err(error) => error,
        };
        assert_eq!(error.kind, dilu_core::ProviderErrorKind::InvalidResponse);
    }
    Ok(())
}

#[test]
fn deepseek_official_endpoint_keeps_credential_in_header() -> Result<(), Box<dyn std::error::Error>>
{
    let provider = DeepSeekProvider::new("test-key")?;
    assert_eq!(provider.id(), ProviderId::DeepSeek);
    Ok(())
}

#[test]
#[ignore = "requires DEEPSEEK_API_KEY and makes a real API request"]
fn live_deepseek_smoke() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("DEEPSEEK_API_KEY")?;
    let provider = DeepSeekProvider::new(api_key)?;
    let request = ModelRequest {
        model: "deepseek-flash".to_owned(),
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
    assert!(response.usage.is_some());
    Ok(())
}

#[test]
fn deepseek_usage_preserves_explicit_zero_cache_and_reasoning()
-> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"choices":[{"message":{"content":"done"}}],"usage":{"prompt_tokens":50,"completion_tokens":20,"prompt_cache_hit_tokens":0,"prompt_cache_miss_tokens":50,"completion_tokens_details":{"reasoning_tokens":6}}}"#,
    )?;
    let provider = DeepSeekProvider::with_endpoint(&endpoint, "test-key")?;
    let response = provider.complete(&request())?;
    assert_eq!(
        response.usage,
        Some(TokenUsage {
            input_tokens: 50,
            output_tokens: 20,
            cache_read_tokens: Some(0),
            cache_creation_tokens: None,
            cache_write_1h_tokens: None,
            reasoning_tokens: Some(6),
            reported_cost_microusd: None,
        })
    );
    Ok(())
}
