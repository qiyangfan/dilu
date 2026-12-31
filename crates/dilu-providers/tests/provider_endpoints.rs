use dilu_core::plugins::{PluginPermission, PluginRegistry};
use dilu_core::{ProviderError, ProviderErrorKind};
use dilu_providers::{
    AnthropicProvider, DeepSeekProvider, GeminiProvider, GeminiWebSearchProvider,
    OpenAiChatProvider, OpenAiCompatibleProvider, OpenAiResponsesProvider,
};

fn is_invalid_endpoint<T>(result: Result<T, ProviderError>) -> bool {
    matches!(
        result,
        Err(error) if error.kind == ProviderErrorKind::InvalidEndpoint
    )
}

#[test]
fn all_model_adapters_register_with_the_shared_native_registry()
-> Result<(), Box<dyn std::error::Error>> {
    let mut registry = PluginRegistry::default();
    registry.register(AnthropicProvider::new("test-key")?)?;
    registry.register(OpenAiChatProvider::new("test-key")?)?;
    registry.register(OpenAiResponsesProvider::new("test-key")?)?;
    registry.register(GeminiProvider::new("test-key")?)?;
    registry.register(OpenAiCompatibleProvider::new(
        "http://127.0.0.1:1234/v1",
        None,
    )?)?;
    registry.register(DeepSeekProvider::new("test-key")?)?;
    registry.register(GeminiWebSearchProvider::new("test-key", "gemini-test")?)?;

    assert_eq!(
        registry
            .provider("provider.anthropic")
            .map(|provider| provider.vendor().as_str().to_owned()),
        Some("anthropic".to_owned())
    );
    assert_eq!(
        registry
            .provider("provider.openai_chat")
            .map(|provider| provider.vendor().as_str().to_owned()),
        Some("openai".to_owned())
    );
    assert_eq!(
        registry
            .provider("provider.openai_responses")
            .map(|provider| provider.vendor().as_str().to_owned()),
        Some("openai".to_owned())
    );
    assert_eq!(
        registry
            .provider("provider.gemini")
            .map(|provider| provider.vendor().as_str().to_owned()),
        Some("google".to_owned())
    );
    assert_eq!(
        registry
            .provider("provider.openai_compatible")
            .map(|provider| provider.vendor().as_str().to_owned()),
        Some("custom".to_owned())
    );
    assert_eq!(
        registry
            .provider("provider.deepseek")
            .map(|provider| provider.vendor().as_str().to_owned()),
        Some("deepseek".to_owned())
    );
    assert!(
        registry
            .web_search_provider("search.gemini_google")
            .is_some()
    );
    assert_eq!(
        registry
            .descriptor("search.gemini_google")
            .map(|descriptor| descriptor.permissions),
        Some(&[PluginPermission::NetworkAccess][..])
    );
    Ok(())
}

#[test]
fn custom_credentialed_endpoints_reject_remote_http_hosts() {
    let endpoint = "http://model-attacker.example/v1";
    assert!(is_invalid_endpoint(AnthropicProvider::with_endpoint(
        endpoint, "test-key"
    )));
    assert!(is_invalid_endpoint(OpenAiChatProvider::with_endpoint(
        endpoint, "test-key"
    )));
    assert!(is_invalid_endpoint(OpenAiCompatibleProvider::new(
        endpoint,
        Some("test-key")
    )));
    assert!(is_invalid_endpoint(OpenAiResponsesProvider::with_endpoint(
        endpoint, "test-key"
    )));
    assert!(is_invalid_endpoint(GeminiProvider::with_base_url(
        endpoint, "test-key"
    )));
    assert!(is_invalid_endpoint(GeminiWebSearchProvider::with_endpoint(
        endpoint,
        "test-key",
        "gemini-test"
    )));
}

#[test]
fn explicit_https_remote_endpoints_are_accepted() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = "https://gateway.example.com/v1";
    AnthropicProvider::with_endpoint(endpoint, "test-key")?;
    OpenAiChatProvider::with_endpoint(endpoint, "test-key")?;
    OpenAiCompatibleProvider::new(endpoint, Some("test-key"))?;
    OpenAiResponsesProvider::with_endpoint(endpoint, "test-key")?;
    GeminiProvider::with_base_url(endpoint, "test-key")?;
    GeminiWebSearchProvider::with_endpoint(endpoint, "test-key", "gemini-test")?;
    Ok(())
}

#[test]
fn local_compatible_endpoint_accepts_loopback_address() {
    assert!(OpenAiCompatibleProvider::new("http://127.0.0.1:1234/v1", None).is_ok());
}

#[test]
fn loopback_endpoints_reject_malformed_ports_at_construction() {
    for endpoint in [
        "http://127.0.0.1:99999/v1",
        "http://localhost:not-a-port/v1",
        "http://[::1]:99999/v1",
        "http://[::1]:/v1",
    ] {
        assert!(is_invalid_endpoint(OpenAiChatProvider::with_endpoint(
            endpoint, "test-key"
        )));
    }
}
