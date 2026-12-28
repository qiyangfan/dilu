mod support;

use dilu_core::tools::{WebSearchError, WebSearchProvider, WebSearchResult};
use serde_json::Value;

use dilu_providers::GeminiWebSearchProvider;

#[test]
fn gemini_search_returns_cited_sources() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "200 OK",
        r#"{"steps":[{"type":"model_output","content":[{"type":"text","text":"Rust documentation is at docs.rs.","annotations":[{"type":"url_citation","url":"https://docs.rs/","title":"docs.rs"},{"type":"url_citation","url":"https://doc.rust-lang.org/","title":"Rust Documentation"},{"type":"url_citation","url":"https://docs.rs/","title":"duplicate docs.rs citation"}]}]}]}"#,
    )?;
    let provider =
        GeminiWebSearchProvider::with_endpoint(&endpoint, "test-key", "gemini-3.8-flash")?;

    let results = provider.search("Rust docs").map_err(|_| "search failed")?;
    assert_eq!(
        results,
        vec![
            WebSearchResult {
                title: "docs.rs".to_owned(),
                url: "https://docs.rs/".to_owned(),
                excerpt: None,
            },
            WebSearchResult {
                title: "Rust Documentation".to_owned(),
                url: "https://doc.rust-lang.org/".to_owned(),
                excerpt: None,
            },
        ]
    );

    let raw_request = worker.join().map_err(|_| "mock server panicked")??;
    assert!(raw_request.contains("x-goog-api-key: test-key"));
    let body = raw_request.split("\r\n\r\n").nth(1).ok_or("missing body")?;
    let body: Value = serde_json::from_str(body)?;
    assert_eq!(body["input"], "Rust docs");
    assert_eq!(body["tools"][0]["type"], "google_search");
    Ok(())
}

#[test]
fn missing_gemini_search_key_is_rejected() {
    let result =
        GeminiWebSearchProvider::with_endpoint("http://127.0.0.1:1/", "", "gemini-3.8-flash");
    assert!(matches!(
        result,
        Err(error) if error.kind == dilu_core::ProviderErrorKind::MissingCredential
    ));
}

#[test]
fn gemini_search_hides_http_error_details() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, worker) = support::serve_once(
        "429 Too Many Requests",
        r#"{"error":{"message":"test-key"}}"#,
    )?;
    let provider =
        GeminiWebSearchProvider::with_endpoint(&endpoint, "test-key", "gemini-3.8-flash")?;

    assert_eq!(provider.search("Rust docs"), Err(WebSearchError::Failed));
    let _ = worker.join().map_err(|_| "mock server panicked")??;
    Ok(())
}

#[test]
#[ignore = "requires GEMINI_API_KEY and may use billable Google Search grounding"]
fn live_google_search_smoke() -> Result<(), Box<dyn std::error::Error>> {
    let api_key = std::env::var("GEMINI_API_KEY")?;
    let provider = GeminiWebSearchProvider::new(api_key, "gemini-3.5-flash-lite")?;
    let results = provider
        .search("official Rust documentation")
        .map_err(|_| "Gemini web search failed")?;
    assert!(!results.is_empty());
    assert!(
        results
            .iter()
            .all(|result| result.url.starts_with("https://"))
    );
    Ok(())
}

/// 坏 citation 条目（缺 title/url）按 continue 口径跳过，不毁掉其余结果
/// （与文件内缺 step/content/annotations 的容错口径统一）。
#[test]
fn gemini_search_skips_malformed_citations() -> Result<(), Box<dyn std::error::Error>> {
    let (endpoint, _worker) = support::serve_once(
        "200 OK",
        r#"{"steps":[{"type":"model_output","content":[{"type":"text","text":"mixed quality","annotations":[{"type":"url_citation","title":"no url here"},{"type":"url_citation","url":"https://good.example/","title":"Good Example"}]}]}]}"#,
    )?;
    let provider =
        GeminiWebSearchProvider::with_endpoint(&endpoint, "test-key", "gemini-3.8-flash")?;
    let results = provider.search("query").map_err(|_| "search failed")?;
    assert_eq!(results.len(), 1, "good citation must survive: {results:?}");
    assert_eq!(results[0].url, "https://good.example/");
    Ok(())
}
