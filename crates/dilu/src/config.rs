use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dilu_core::plugins::{PluginRegistry, PluginRegistryError};
use dilu_core::tools::{
    ApplicationAuthorizer, BackgroundStatusTool, BashTool, ContextCompressTool,
    ContextDecompressTool, ContextSearchTool, ContextStatusTool, EditFileTool, PermissionTier,
    ReadFileTool, SearchFilesTool, WebSearchProvider, WebSearchTool, WriteFileTool,
};
use dilu_core::{Provider, ProviderError, ProviderId};
use dilu_providers::{
    AnthropicProvider, DeepSeekProvider, GeminiProvider, GeminiWebSearchProvider,
    OpenAiChatProvider, OpenAiCompatibleProvider, OpenAiResponsesProvider,
};

const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";
const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-chat";

#[derive(Debug)]
pub enum ConfigError {
    UnknownProvider,
    MissingCredential(&'static str),
    MissingModel,
    MissingCompatibleEndpoint,
    InvalidPermissionTier,
    InvalidContextTokenLimit,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProvider => formatter.write_str("unsupported provider"),
            Self::MissingCredential(variable) => {
                write!(
                    formatter,
                    "required credential variable is missing: {variable}"
                )
            }
            Self::MissingModel => formatter.write_str("DILU_MODEL is required for this provider"),
            Self::MissingCompatibleEndpoint => {
                formatter.write_str("DILU_OPENAI_COMPATIBLE_BASE_URL is required")
            }
            Self::InvalidPermissionTier => formatter.write_str(
                "DILU_PERMISSION_TIER must be read-only, workspace-write, or command-execution",
            ),
            Self::InvalidContextTokenLimit => {
                formatter.write_str("DILU_CONTEXT_TOKEN_LIMIT must be a positive integer")
            }
        }
    }
}

impl Error for ConfigError {}

#[derive(Debug)]
pub enum RegistryBuildError {
    Provider(ProviderError),
    Registry(PluginRegistryError),
}

impl fmt::Display for RegistryBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(error) => write!(formatter, "provider setup failed: {error}"),
            Self::Registry(error) => write!(formatter, "plugin registration failed: {error}"),
        }
    }
}

impl Error for RegistryBuildError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Provider(error) => Some(error),
            Self::Registry(error) => Some(error),
        }
    }
}

impl From<ProviderError> for RegistryBuildError {
    fn from(error: ProviderError) -> Self {
        Self::Provider(error)
    }
}

impl From<PluginRegistryError> for RegistryBuildError {
    fn from(error: PluginRegistryError) -> Self {
        Self::Registry(error)
    }
}

pub struct RuntimeConfig {
    provider_id: ProviderId,
    model: String,
    permission_tier: PermissionTier,
    session_file: Option<PathBuf>,
    context_token_limit: Option<u32>,
    context_tools_enabled: bool,
    api_key: Option<String>,
    compatible_endpoint: Option<String>,
    gemini_search_api_key: Option<String>,
    shell_environment: Vec<(OsString, OsString)>,
}

impl RuntimeConfig {
    pub fn from_env_map(variables: &HashMap<String, String>) -> Result<Self, ConfigError> {
        let provider_name = non_empty(variables, "DILU_PROVIDER").unwrap_or("gemini");
        let provider_id = match provider_name {
            "anthropic" => ProviderId::Anthropic,
            "openai-chat" => ProviderId::OpenAiChat,
            "openai-responses" => ProviderId::OpenAiResponses,
            "gemini" => ProviderId::Gemini,
            "openai-compatible" => ProviderId::OpenAiCompatible,
            "deepseek" => ProviderId::DeepSeek,
            _ => return Err(ConfigError::UnknownProvider),
        };
        let model = match non_empty(variables, "DILU_MODEL") {
            Some(model) => model.to_owned(),
            None if provider_id == ProviderId::Gemini => DEFAULT_GEMINI_MODEL.to_owned(),
            None if provider_id == ProviderId::DeepSeek => DEFAULT_DEEPSEEK_MODEL.to_owned(),
            None => return Err(ConfigError::MissingModel),
        };
        let permission_tier = match non_empty(variables, "DILU_PERMISSION_TIER") {
            None | Some("read-only") => PermissionTier::ReadOnly,
            Some("workspace-write") => PermissionTier::WorkspaceWrite,
            Some("command-execution") => PermissionTier::CommandExecution,
            Some(_) => return Err(ConfigError::InvalidPermissionTier),
        };
        let session_file = variables
            .get("DILU_SESSION_FILE")
            .filter(|value| !value.trim().is_empty())
            .map(PathBuf::from);
        let context_token_limit = match variables.get("DILU_CONTEXT_TOKEN_LIMIT") {
            Some(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u32>() {
                Ok(limit) if limit > 0 => Some(limit),
                _ => return Err(ConfigError::InvalidContextTokenLimit),
            },
            _ => None,
        };
        let context_tools_enabled =
            !matches!(non_empty(variables, "DILU_CONTEXT_TOOLS"), Some("off"));
        let (api_key, compatible_endpoint) = match provider_id {
            ProviderId::Anthropic => (
                Some(required_credential(variables, "ANTHROPIC_API_KEY")?),
                None,
            ),
            ProviderId::OpenAiChat | ProviderId::OpenAiResponses => (
                Some(required_credential(variables, "OPENAI_API_KEY")?),
                None,
            ),
            ProviderId::Gemini => (
                Some(required_credential(variables, "GEMINI_API_KEY")?),
                None,
            ),
            ProviderId::DeepSeek => (
                Some(required_credential(variables, "DEEPSEEK_API_KEY")?),
                None,
            ),
            ProviderId::OpenAiCompatible => {
                let endpoint = non_empty(variables, "DILU_OPENAI_COMPATIBLE_BASE_URL")
                    .ok_or(ConfigError::MissingCompatibleEndpoint)?;
                (
                    non_empty(variables, "OPENAI_API_KEY").map(str::to_owned),
                    Some(endpoint.to_owned()),
                )
            }
        };
        let shell_environment = approved_shell_environment(variables);
        let gemini_search_api_key = if provider_id == ProviderId::Gemini {
            None
        } else {
            non_empty(variables, "GEMINI_API_KEY").map(str::to_owned)
        };
        Ok(Self {
            provider_id,
            model,
            permission_tier,
            session_file,
            context_token_limit,
            context_tools_enabled,
            api_key,
            compatible_endpoint,
            gemini_search_api_key,
            shell_environment,
        })
    }

    pub fn provider_id(&self) -> ProviderId {
        self.provider_id
    }

    pub fn provider_plugin_id(&self) -> &'static str {
        match self.provider_id {
            ProviderId::Anthropic => "provider.anthropic",
            ProviderId::OpenAiChat => "provider.openai_chat",
            ProviderId::OpenAiResponses => "provider.openai_responses",
            ProviderId::Gemini => "provider.gemini",
            ProviderId::OpenAiCompatible => "provider.openai_compatible",
            ProviderId::DeepSeek => "provider.deepseek",
        }
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn permission_tier(&self) -> PermissionTier {
        self.permission_tier
    }

    pub fn context_tools_enabled(&self) -> bool {
        self.context_tools_enabled
    }

    pub fn session_file(&self) -> Option<&Path> {
        self.session_file.as_deref()
    }

    pub fn context_token_limit(&self) -> Option<u32> {
        self.context_token_limit
    }

    pub fn build_provider(&self) -> Result<Arc<dyn Provider>, ProviderError> {
        let provider: Arc<dyn Provider> = match self.provider_id {
            ProviderId::Anthropic => {
                Arc::new(AnthropicProvider::new(required_key(self.api_key())?)?)
            }
            ProviderId::OpenAiChat => {
                Arc::new(OpenAiChatProvider::new(required_key(self.api_key())?)?)
            }
            ProviderId::OpenAiResponses => {
                Arc::new(OpenAiResponsesProvider::new(required_key(self.api_key())?)?)
            }
            ProviderId::Gemini => Arc::new(GeminiProvider::new(required_key(self.api_key())?)?),
            ProviderId::OpenAiCompatible => Arc::new(OpenAiCompatibleProvider::new(
                self.compatible_endpoint.as_deref().unwrap_or_default(),
                self.api_key.as_deref(),
            )?),
            ProviderId::DeepSeek => Arc::new(DeepSeekProvider::new(required_key(self.api_key())?)?),
        };
        Ok(provider)
    }

    pub fn build_registry(&self) -> Result<PluginRegistry, RegistryBuildError> {
        let mut registry = PluginRegistry::default();
        registry.register(self.build_provider()?)?;
        registry.register(ReadFileTool)?;
        registry.register(WriteFileTool)?;
        registry.register(EditFileTool)?;
        registry.register(SearchFilesTool)?;
        registry.register(BashTool::new("bash", self.shell_environment.clone()))?;
        registry.register(BackgroundStatusTool)?;
        if self.context_tools_enabled {
            registry.register(ContextCompressTool)?;
            registry.register(ContextDecompressTool)?;
            registry.register(ContextSearchTool)?;
            registry.register(ContextStatusTool)?;
        }

        let search_provider: Option<Arc<dyn WebSearchProvider>> = self
            .gemini_search_api_key()
            .map(|api_key| {
                GeminiWebSearchProvider::new(api_key, DEFAULT_GEMINI_MODEL)
                    .map(|provider| Arc::new(provider) as Arc<dyn WebSearchProvider>)
            })
            .transpose()?;
        if let Some(provider) = &search_provider {
            registry.register(Arc::clone(provider))?;
        }
        registry.register(WebSearchTool::new(search_provider))?;
        Ok(registry)
    }

    pub fn build_authorizer(&self) -> ApplicationAuthorizer {
        ApplicationAuthorizer::new(self.permission_tier)
    }

    fn gemini_search_api_key(&self) -> Option<&str> {
        if self.provider_id == ProviderId::Gemini {
            self.api_key.as_deref()
        } else {
            self.gemini_search_api_key.as_deref()
        }
    }

    fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
    }
}

fn approved_shell_environment(variables: &HashMap<String, String>) -> Vec<(OsString, OsString)> {
    const ALLOWED: &[&str] = &[
        "PATH",
        "HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "LANG",
        "LC_ALL",
        "SYSTEMROOT",
    ];

    variables
        .iter()
        .filter(|(name, _)| ALLOWED.contains(&name.to_ascii_uppercase().as_str()))
        .map(|(name, value)| (OsString::from(name), OsString::from(value)))
        .collect()
}

fn non_empty<'a>(variables: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    variables
        .get(name)
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn required_credential(
    variables: &HashMap<String, String>,
    name: &'static str,
) -> Result<String, ConfigError> {
    non_empty(variables, name)
        .map(str::to_owned)
        .ok_or(ConfigError::MissingCredential(name))
}

fn required_key(api_key: Option<&str>) -> Result<&str, ProviderError> {
    api_key.ok_or_else(|| ProviderError::new(dilu_core::ProviderErrorKind::MissingCredential, None))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use dilu_core::ProviderErrorKind;
    use dilu_core::ProviderId;
    use dilu_core::tools::PermissionTier;

    use super::{ConfigError, RuntimeConfig};

    static NEXT_SESSION_TEST: AtomicU64 = AtomicU64::new(0);

    fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(key, value)| (String::from(*key), String::from(*value)))
            .collect()
    }

    #[test]
    fn defaults_to_gemini_and_read_only() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;

        assert_eq!(config.provider_id(), ProviderId::Gemini);
        assert_eq!(config.provider_plugin_id(), "provider.gemini");
        assert_eq!(config.model(), "gemini-3.5-flash-lite");
        assert_eq!(config.permission_tier(), PermissionTier::ReadOnly);
        assert_eq!(config.session_file(), None);
        Ok(())
    }

    #[test]
    fn parses_each_provider_and_permission_tier() -> Result<(), Box<dyn std::error::Error>> {
        let cases = [
            ("anthropic", "ANTHROPIC_API_KEY", ProviderId::Anthropic),
            ("openai-chat", "OPENAI_API_KEY", ProviderId::OpenAiChat),
            (
                "openai-responses",
                "OPENAI_API_KEY",
                ProviderId::OpenAiResponses,
            ),
            ("gemini", "GEMINI_API_KEY", ProviderId::Gemini),
        ];
        for (provider, credential_name, provider_id) in cases {
            let config = RuntimeConfig::from_env_map(&env(&[
                ("DILU_PROVIDER", provider),
                ("DILU_MODEL", "chosen-model"),
                ("DILU_PERMISSION_TIER", "workspace-write"),
                (credential_name, "test-key"),
            ]))?;
            assert_eq!(config.provider_id(), provider_id);
            assert_eq!(config.model(), "chosen-model");
            assert_eq!(config.permission_tier(), PermissionTier::WorkspaceWrite);
        }

        let local = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "openai-compatible"),
            ("DILU_MODEL", "local-model"),
            (
                "DILU_OPENAI_COMPATIBLE_BASE_URL",
                "http://127.0.0.1:8080/v1",
            ),
            ("DILU_PERMISSION_TIER", "command-execution"),
        ]))?;
        assert_eq!(local.provider_id(), ProviderId::OpenAiCompatible);
        assert_eq!(local.model(), "local-model");
        assert_eq!(local.permission_tier(), PermissionTier::CommandExecution);
        Ok(())
    }

    #[test]
    fn rejects_missing_credentials_and_unknown_permission_tiers() {
        let missing = RuntimeConfig::from_env_map(&env(&[]));
        assert!(matches!(
            missing,
            Err(ConfigError::MissingCredential("GEMINI_API_KEY"))
        ));

        let invalid = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_PERMISSION_TIER", "unrestricted"),
        ]));
        assert!(matches!(invalid, Err(ConfigError::InvalidPermissionTier)));

        let unknown = RuntimeConfig::from_env_map(&env(&[("DILU_PROVIDER", "unknown")]));
        assert!(matches!(unknown, Err(ConfigError::UnknownProvider)));
    }

    #[test]
    fn deepseek_config_uses_deepseek_credential_and_registers_its_provider()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "deepseek"),
            ("DEEPSEEK_API_KEY", "provider-secret"),
        ]))?;

        assert_eq!(config.provider_id(), ProviderId::DeepSeek);
        assert_eq!(config.provider_plugin_id(), "provider.deepseek");
        assert_eq!(config.model(), "deepseek-chat");

        let with_model = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "deepseek"),
            ("DILU_MODEL", "deepseek-flash"),
            ("DEEPSEEK_API_KEY", "provider-secret"),
        ]))?;
        assert_eq!(with_model.model(), "deepseek-flash");

        let registry = config.build_registry()?;
        assert!(registry.provider("provider.deepseek").is_some());

        let missing = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "deepseek"),
            ("DILU_MODEL", "deepseek-chat"),
        ]));
        assert!(matches!(
            missing,
            Err(ConfigError::MissingCredential("DEEPSEEK_API_KEY"))
        ));
        Ok(())
    }

    #[test]
    fn context_token_limit_parses_and_validates() -> Result<(), Box<dyn std::error::Error>> {
        let unset = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;
        assert_eq!(unset.context_token_limit(), None);

        let configured = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_CONTEXT_TOKEN_LIMIT", " 40000 "),
        ]))?;
        assert_eq!(configured.context_token_limit(), Some(40_000));

        let zero = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_CONTEXT_TOKEN_LIMIT", "0"),
        ]));
        assert!(matches!(zero, Err(ConfigError::InvalidContextTokenLimit)));

        let not_a_number = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_CONTEXT_TOKEN_LIMIT", "many"),
        ]));
        assert!(matches!(
            not_a_number,
            Err(ConfigError::InvalidContextTokenLimit)
        ));
        Ok(())
    }

    #[test]
    fn requires_a_model_for_non_gemini_providers() {
        let config = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "anthropic"),
            ("ANTHROPIC_API_KEY", "test-key"),
        ]));
        assert!(matches!(config, Err(ConfigError::MissingModel)));
    }

    #[test]
    fn rejects_remote_openai_compatible_endpoints() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "openai-compatible"),
            ("DILU_MODEL", "local-model"),
            (
                "DILU_OPENAI_COMPATIBLE_BASE_URL",
                "https://provider.example/v1",
            ),
        ]))?;

        let error = config
            .build_provider()
            .err()
            .ok_or_else(|| std::io::Error::other("remote compatible endpoint was accepted"))?;
        assert_eq!(error.kind, ProviderErrorKind::InvalidEndpoint);
        Ok(())
    }

    #[test]
    fn stores_an_explicit_session_file() -> Result<(), Box<dyn std::error::Error>> {
        let path = PathBuf::from("sessions/custom.jsonl");
        let config = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_SESSION_FILE", "sessions/custom.jsonl"),
        ]))?;
        assert_eq!(config.session_file(), Some(path.as_path()));
        Ok(())
    }

    #[test]
    fn builds_each_selected_provider_with_the_shared_tool_registry()
    -> Result<(), Box<dyn std::error::Error>> {
        let cases = [
            ("anthropic", "ANTHROPIC_API_KEY"),
            ("openai-chat", "OPENAI_API_KEY"),
            ("openai-responses", "OPENAI_API_KEY"),
            ("gemini", "GEMINI_API_KEY"),
            ("openai-compatible", "OPENAI_API_KEY"),
        ];
        for (provider, key_name) in cases {
            let mut variables = env(&[
                ("DILU_PROVIDER", provider),
                ("DILU_MODEL", "test-model"),
                (
                    "DILU_OPENAI_COMPATIBLE_BASE_URL",
                    "http://127.0.0.1:8080/v1",
                ),
                ("GEMINI_API_KEY", "search-secret"),
                ("PATH", "/bin"),
                ("API_TOKEN", "must-not-pass"),
            ]);
            variables.insert(key_name.to_owned(), "provider-secret".to_owned());
            let config = RuntimeConfig::from_env_map(&variables)?;
            let registry = config.build_registry()?;

            assert!(registry.provider(config.provider_plugin_id()).is_some());
            assert!(
                registry
                    .web_search_provider("search.gemini_google")
                    .is_some()
            );
            for tool in [
                "read_file",
                "write_file",
                "edit_file",
                "search_files",
                "bash",
                "web_search",
                "context_compress",
                "context_decompress",
                "context_search",
                "context_status",
            ] {
                assert!(registry.tool(tool).is_some(), "missing tool {tool}");
            }
            assert!(
                config
                    .shell_environment
                    .iter()
                    .any(|(name, value)| name == "PATH" && value == "/bin")
            );
            assert!(
                !config
                    .shell_environment
                    .iter()
                    .any(|(name, _)| name == "GEMINI_API_KEY" || name == "API_TOKEN")
            );

            let data_dir = std::env::temp_dir().join(format!(
                "dilu-config-session-{}-{}",
                std::process::id(),
                NEXT_SESSION_TEST.fetch_add(1, Ordering::Relaxed)
            ));
            let session_path = crate::runtime::new_session_path_in(&data_dir)?;
            let _journal = crate::runtime::SessionJournal::open(
                &session_path,
                config.provider_plugin_id(),
                config.model(),
            )?;
            let session_payload = std::fs::read_to_string(&session_path)?;
            assert!(!session_payload.contains("provider-secret"));
            assert!(!session_payload.contains("search-secret"));
            std::fs::remove_dir_all(data_dir)?;
        }
        Ok(())
    }

    #[test]
    fn context_tools_switch_off_removes_the_four_tools() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_CONTEXT_TOOLS", "off"),
        ]))?;
        assert!(!config.context_tools_enabled());
        let registry = config.build_registry()?;
        for tool in [
            "context_compress",
            "context_decompress",
            "context_search",
            "context_status",
        ] {
            assert!(registry.tool(tool).is_none(), "{tool} should be absent");
        }

        let default_on = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;
        assert!(default_on.context_tools_enabled());
        Ok(())
    }
}
