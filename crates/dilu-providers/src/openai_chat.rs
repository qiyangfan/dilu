use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    ProviderId,
};

use crate::http::validate_loopback_endpoint;
use crate::openai_compat::{OpenAiCompatClient, OpenAiCompatConfig};

pub struct OpenAiChatProvider(OpenAiCompatClient);

pub struct OpenAiCompatibleProvider(OpenAiCompatClient);

impl OpenAiChatProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build("https://api.openai.com/v1/chat/completions", api_key.into())
    }

    pub fn with_endpoint(
        endpoint: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let endpoint = endpoint.into();
        validate_loopback_endpoint(&endpoint)?;
        Self::build(&endpoint, api_key.into())
    }

    fn build(endpoint: &str, api_key: String) -> Result<Self, ProviderError> {
        if api_key.trim().is_empty() {
            return Err(ProviderError::new(
                ProviderErrorKind::MissingCredential,
                None,
            ));
        }
        Ok(Self(OpenAiCompatClient::new(
            endpoint.to_owned(),
            Some(api_key),
            OpenAiCompatConfig::OPENAI,
        )?))
    }
}

impl OpenAiCompatibleProvider {
    pub fn new(base_url: impl AsRef<str>, api_key: Option<&str>) -> Result<Self, ProviderError> {
        let base_url = base_url.as_ref().trim_end_matches('/');
        validate_loopback_endpoint(base_url)?;
        let api_key = api_key
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        Ok(Self(OpenAiCompatClient::new(
            format!("{base_url}/chat/completions"),
            api_key,
            OpenAiCompatConfig::OPENAI,
        )?))
    }
}

impl NativePlugin for OpenAiChatProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.openai_chat",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl NativePlugin for OpenAiCompatibleProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.openai_compatible",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for OpenAiChatProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAiChat
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.0.complete(request)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
    }
}

impl Provider for OpenAiCompatibleProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAiCompatible
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.0.complete(request)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
    }
}
