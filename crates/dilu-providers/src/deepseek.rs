use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use std::collections::BTreeMap;

use dilu_core::{
    ModelMetadata, ModelRequest, ModelResponse, ProtocolId, Provider, ProviderError, VendorId,
};

use crate::auth::ProviderAuth;
use crate::http::validate_provider_endpoint;
use crate::openai_compat::{OpenAiCompatClient, OpenAiCompatConfig};
use crate::util::require_api_key;

const OFFICIAL_ENDPOINT: &str = "https://api.deepseek.com/v1/chat/completions";

pub struct DeepSeekProvider {
    inner: DeepSeekClient,
    vendor: VendorId,
}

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
        validate_provider_endpoint(&endpoint)?;
        Self::build(&endpoint, api_key.into())
    }

    fn build(endpoint: &str, api_key: String) -> Result<Self, ProviderError> {
        let api_key = require_api_key(api_key)?;
        Self::build_configured(
            endpoint.to_owned(),
            ProviderAuth::bearer(api_key),
            BTreeMap::new(),
        )
    }

    pub(crate) fn build_configured(
        endpoint: String,
        auth: ProviderAuth,
        headers: BTreeMap<String, String>,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            inner: DeepSeekClient(OpenAiCompatClient::new_configured(
                endpoint,
                auth,
                headers,
                OpenAiCompatConfig::DEEPSEEK,
            )?),
            vendor: VendorId::from_static("deepseek"),
        })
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
    fn vendor(&self) -> &VendorId {
        &self.vendor
    }

    fn protocol(&self) -> ProtocolId {
        ProtocolId::OpenAiChat
    }

    fn default_model(&self) -> Option<&'static str> {
        Some("deepseek-flash")
    }

    fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
        self.inner.0.complete(request)
    }

    fn metadata(&self, model: &str) -> ModelMetadata {
        crate::catalog::metadata(self.vendor(), model)
    }

    fn cost_summary(
        &self,
        model: &str,
        usage: Option<&dilu_core::usage::UsageRecord>,
        conditions: &dilu_core::usage::BillingConditions,
    ) -> Option<dilu_core::usage::CostSummary> {
        crate::pricing::estimate_cost(self.vendor(), model, usage, conditions)
    }
}
