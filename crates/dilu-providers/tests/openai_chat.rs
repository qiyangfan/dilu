mod support;

use dilu_core::{Message, ModelRequest, Provider, ProviderId, Role, TokenUsage, ToolDefinition};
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
            output_tokens: 7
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
