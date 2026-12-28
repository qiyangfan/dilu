use std::sync::Arc;

use serde_json::{Value, json};

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub excerpt: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WebSearchError {
    Failed,
}

pub trait WebSearchProvider: NativePlugin + Send + Sync {
    fn search(&self, query: &str) -> Result<Vec<WebSearchResult>, WebSearchError>;
}

pub struct WebSearchTool {
    provider: Option<Arc<dyn WebSearchProvider>>,
}

impl WebSearchTool {
    pub fn new(provider: Option<Arc<dyn WebSearchProvider>>) -> Self {
        Self { provider }
    }
}

impl NativePlugin for WebSearchTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "web_search",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for WebSearchTool {
    fn name(&self) -> &'static str {
        "web_search"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Search the web through the explicitly configured service and return cited sources."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "minLength": 1, "description": "Search query"}},
                "required": ["query"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        input
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.is_empty())
            .map(|query| ToolAction::WebSearch {
                query: query.to_owned(),
            })
    }
    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let query = input
            .get("query")
            .and_then(Value::as_str)
            .filter(|query| !query.is_empty())
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            let provider = self
                .provider
                .as_ref()
                .ok_or_else(|| ToolError::new(ToolErrorKind::SearchUnavailable))?;
            let results = provider
                .search(query)
                .map_err(|_| ToolError::new(ToolErrorKind::SearchFailed))?;
            let results = results
                .into_iter()
                .map(|result| {
                    json!({
                        "title": result.title,
                        "url": result.url,
                        "excerpt": result.excerpt
                    })
                })
                .collect::<Vec<_>>();
            Ok(json!({"results": results}))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use crate::plugins::NativePlugin;
    use crate::tools::{
        AuthorizationDecision, Tool, ToolAction, ToolAuthorizer, ToolContext, ToolErrorKind,
        WebSearchError, WebSearchProvider, WebSearchResult, WebSearchTool,
    };

    struct FixtureProvider {
        queries: Mutex<Vec<String>>,
        results: Result<Vec<WebSearchResult>, WebSearchError>,
    }

    impl NativePlugin for FixtureProvider {
        fn descriptor(&self) -> crate::plugins::PluginDescriptor {
            crate::plugins::PluginDescriptor {
                id: "search.fixture",
                permissions: &[crate::plugins::PluginPermission::NetworkAccess],
            }
        }

        fn capability(&self) -> crate::plugins::PluginCapability<'_> {
            crate::plugins::PluginCapability::WebSearch(self)
        }
    }

    impl WebSearchProvider for FixtureProvider {
        fn search(&self, query: &str) -> Result<Vec<WebSearchResult>, WebSearchError> {
            self.queries
                .lock()
                .map_err(|_| WebSearchError::Failed)?
                .push(query.to_owned());
            self.results.clone()
        }
    }

    #[derive(Clone)]
    struct AllowAll;

    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    struct DenyAll;

    impl ToolAuthorizer for DenyAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Denied
        }
    }

    #[test]
    fn forwards_query_to_configured_provider_and_returns_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        let provider = Arc::new(FixtureProvider {
            queries: Mutex::new(Vec::new()),
            results: Ok(vec![WebSearchResult {
                title: "Documentation".to_owned(),
                url: "https://example.invalid/docs".to_owned(),
                excerpt: Some("A fixture result".to_owned()),
            }]),
        });
        let tool = WebSearchTool::new(Some(provider.clone()));
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(std::env::temp_dir(), authorizer.clone())?;

        let result = tool.execute(&json!({"query": "Rust docs"}), &context)?;

        assert_eq!(
            result,
            json!({"results": [{
                "title": "Documentation",
                "url": "https://example.invalid/docs",
                "excerpt": "A fixture result"
            }]})
        );
        assert_eq!(
            *provider
                .queries
                .lock()
                .map_err(|_| io::Error::other("fixture query lock poisoned"))?,
            ["Rust docs"]
        );
        Ok(())
    }

    #[test]
    fn missing_provider_returns_unavailable_error() -> Result<(), Box<dyn std::error::Error>> {
        let tool = WebSearchTool::new(None);
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(std::env::temp_dir(), authorizer.clone())?;

        let result = tool.execute(&json!({"query": "Rust docs"}), &context);

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::SearchUnavailable
        ));
        Ok(())
    }

    #[test]
    fn provider_failure_returns_typed_error() -> Result<(), Box<dyn std::error::Error>> {
        let provider = Arc::new(FixtureProvider {
            queries: Mutex::new(Vec::new()),
            results: Err(WebSearchError::Failed),
        });
        let tool = WebSearchTool::new(Some(provider));
        let authorizer = Arc::new(AllowAll);
        let context = ToolContext::new(std::env::temp_dir(), authorizer.clone())?;

        let result = tool.execute(&json!({"query": "Rust docs"}), &context);

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::SearchFailed
        ));
        Ok(())
    }

    #[test]
    fn denied_search_does_not_call_provider() -> Result<(), Box<dyn std::error::Error>> {
        let provider = Arc::new(FixtureProvider {
            queries: Mutex::new(Vec::new()),
            results: Ok(Vec::new()),
        });
        let tool = WebSearchTool::new(Some(provider.clone()));
        let authorizer = Arc::new(DenyAll);
        let context = ToolContext::new(std::env::temp_dir(), authorizer.clone())?;

        let result = tool.execute(&json!({"query": "Rust docs"}), &context);

        assert!(matches!(
            result,
            Err(error) if error.kind == ToolErrorKind::AuthorizationDenied
        ));
        assert!(
            provider
                .queries
                .lock()
                .map_err(|_| io::Error::other("fixture query lock poisoned"))?
                .is_empty()
        );
        Ok(())
    }
}
