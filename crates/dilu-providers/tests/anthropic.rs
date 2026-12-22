mod support;

use dilu_core::{
    Message, ModelRequest, Provider, ProviderErrorKind, Role, TokenUsage, ToolDefinition,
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
            },
            Message {
                role: Role::User,
                content: "Read the README".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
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
            output_tokens: 7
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
