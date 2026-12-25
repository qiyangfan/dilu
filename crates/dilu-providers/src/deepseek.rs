use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError, ProviderErrorKind,
    ProviderId,
};

use crate::http::validate_loopback_endpoint;
use crate::openai_compat::{OpenAiCompatClient, OpenAiCompatConfig};

const OFFICIAL_ENDPOINT: &str = "https://api.deepseek.com/v1/chat/completions";

pub struct DeepSeekProvider(DeepSeekClient);

struct DeepSeekClient(OpenAiCompatClient);

impl DeepSeekProvider {
    pub fn new(api_key: impl Into<String>) -> Result<Self, ProviderError> {
        Self::build(OFFICIAL_ENDPOINT, api_key.into())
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
        Ok(Self(DeepSeekClient(OpenAiCompatClient::new(
            endpoint.to_owned(),
            Some(api_key),
            OpenAiCompatConfig::DEEPSEEK,
        )?)))
    }
}

impl NativePlugin for DeepSeekProvider {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "provider.deepseek",
            permissions: &[PluginPermission::NetworkAccess],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Provider(self)
    }
}

impl Provider for DeepSeekProvider {
    fn id(&self) -> ProviderId {
        ProviderId::DeepSeek
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.0.0.complete(request)
    }

    fn metadata(&self, _model: &str) -> ModelMetadata {
        ModelMetadata::default()
    }
}
