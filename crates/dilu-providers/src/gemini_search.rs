use std::collections::BTreeSet;

use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::tools::{WebSearchError, WebSearchProvider, WebSearchResult};
use dilu_core::{ProviderError, ProviderErrorKind};
use serde_json::{Value, json};

use crate::http::{ProviderHttpClient, validate_loopback_endpoint};

pub struct GeminiWebSearchProvider {
    client: ProviderHttpClient,
    endpoint: String,
    api_key: String,
    model: String,
}

impl GeminiWebSearchProvider {
    pub fn new(
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            "https://generativelanguage.googleapis.com/v1beta/interactions".to_owned(),
            api_key.into(),
            model.into(),
        )
    }

    pub fn with_endpoint(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let endpoint = endpoint.into();
        validate_loopback_endpoint(&endpoint)?;
        Self::build(endpoint, api_key.into(), model.into())
    }

    fn build(endpoint: String, api_key: String, model: String) -> Result<Self, ProviderError> {
        if api_key.trim().is_empty() {
            return Err(ProviderError::new(
                ProviderErrorKind::MissingCredential,
                None,
            ));
        }
        Ok(Self {
            client: ProviderHttpClient::new()?,
            endpoint,
            api_key,
            model,
        })
    }
}

impl NativePlugin for GeminiWebSearchProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "search.gemini_google",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::WebSearch(self)
    }
}

impl WebSearchProvider for GeminiWebSearchProvider {
    fn search(&self, query: &str) -> Result<Vec<WebSearchResult>, WebSearchError> {
        let response = self
            .client
            .post_json(
                &self.endpoint,
                &[("x-goog-api-key", &self.api_key)],
                &json!({
                    "model": self.model,
                    "input": query,
                    "tools": [{"type": "google_search"}],
                }),
            )
            .map_err(|_| WebSearchError::Failed)?;
        parse_citations(&response)
    }
}

fn parse_citations(response: &Value) -> Result<Vec<WebSearchResult>, WebSearchError> {
    let steps = response
        .get("steps")
        .and_then(Value::as_array)
        .ok_or(WebSearchError::Failed)?;
    let mut seen = BTreeSet::new();
    let mut results = Vec::new();
    for step in steps {
        if step.get("type").and_then(Value::as_str) != Some("model_output") {
            continue;
        }
        let Some(contents) = step.get("content").and_then(Value::as_array) else {
            continue;
        };
        for content in contents {
            let Some(annotations) = content.get("annotations").and_then(Value::as_array) else {
                continue;
            };
            for annotation in annotations {
                if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
                    continue;
                }
                let (Some(title), Some(url)) = (
                    annotation.get("title").and_then(Value::as_str),
                    annotation.get("url").and_then(Value::as_str),
                ) else {
                    return Err(WebSearchError::Failed);
                };
                if seen.insert(url.to_owned()) {
                    results.push(WebSearchResult {
                        title: title.to_owned(),
                        url: url.to_owned(),
                        excerpt: None,
                    });
                }
            }
        }
    }
    Ok(results)
}
