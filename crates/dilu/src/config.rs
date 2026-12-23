use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dilu_core::memory::{MemoryIndexTool, MemoryReadTool, MemoryWriteTool};
use dilu_core::plugins::{PluginRegistry, PluginRegistryError};
use dilu_core::symbol::{FindDefinitionTool, FindReferencesTool};
use dilu_core::tools::delegate::{DelegateTool, SubagentRunner};
use dilu_core::tools::{
    ApplicationAuthorizer, BackgroundStatusTool, BashTool, ContextCompressTool,
    ContextDecompressTool, ContextSearchTool, ContextStatusTool, EditFileTool, PermissionTier,
    ReadFileTool, SearchFilesTool, WebSearchProvider, WebSearchTool, WriteFileTool,
};
use dilu_core::{Provider, ProviderError, ProviderId};
use dilu_mcp::{McpBridge, McpServerConfig};
use dilu_providers::{
    AnthropicProvider, DeepSeekProvider, GeminiProvider, GeminiWebSearchProvider,
    OpenAiChatProvider, OpenAiCompatibleProvider, OpenAiResponsesProvider,
};
use serde::Deserialize;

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
    InvalidMcpServers,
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
            Self::InvalidMcpServers => formatter
                .write_str("DILU_MCP_SERVERS must be a JSON array of {name, command, args?}"),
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
    code_mode_enabled: bool,
    lsp_server: Option<String>,
    sandbox_enabled: bool,
    egress_allow: String,
    api_key: Option<String>,
    compatible_endpoint: Option<String>,
    gemini_search_api_key: Option<String>,
    shell_environment: Vec<(OsString, OsString)>,
    mcp_servers: Vec<McpServerConfig>,
}

impl RuntimeConfig {
    pub fn from_env_map(variables: &HashMap<String, String>) -> Result<Self, ConfigError> {
        Self::from_env_map_opt(variables, false)
    }

    /// `optional_credentials = true`：缺 provider key 不报错（置 None）。
    /// 供 tool-docs 门禁用——provider 不产出工具定义，门禁不应要求凭据；
    /// 真对话路径（false）保持缺 key 即错的契约（TUI 侧不变）。
    pub fn from_env_map_opt(
        variables: &HashMap<String, String>,
        optional_credentials: bool,
    ) -> Result<Self, ConfigError> {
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
        // code mode 默认开启；DILU_CODE_MODE=off 显式关闭（design D6）。
        let code_mode_enabled = !matches!(non_empty(variables, "DILU_CODE_MODE"), Some("off"));
        let credential = |name: &'static str| -> Result<Option<String>, ConfigError> {
            match non_empty(variables, name) {
                Some(value) => Ok(Some(value.to_owned())),
                None if optional_credentials => Ok(None),
                None => Err(ConfigError::MissingCredential(name)),
            }
        };
        let (api_key, compatible_endpoint) = match provider_id {
            ProviderId::Anthropic => (credential("ANTHROPIC_API_KEY")?, None),
            ProviderId::OpenAiChat | ProviderId::OpenAiResponses => {
                (credential("OPENAI_API_KEY")?, None)
            }
            ProviderId::Gemini => (credential("GEMINI_API_KEY")?, None),
            ProviderId::DeepSeek => (credential("DEEPSEEK_API_KEY")?, None),
            ProviderId::OpenAiCompatible => {
                let endpoint = non_empty(variables, "DILU_OPENAI_COMPATIBLE_BASE_URL")
                    .ok_or(ConfigError::MissingCompatibleEndpoint)?;
                (
                    non_empty(variables, "OPENAI_API_KEY").map(str::to_owned),
                    Some(endpoint.to_owned()),
                )
            }
        };
        // LSP 语义缝（opt-in）：仅设 DILU_LSP_SERVER 才启用；缺省即关（spec 默认关）。
        let lsp_server = non_empty(variables, "DILU_LSP_SERVER").map(str::to_owned);
        // os-sandbox（opt-in）：仅 DILU_SANDBOX=on 才启用；缺省即关（spec 默认关，
        // Windows 降级告警见 runtime 接线）。
        let sandbox_enabled = matches!(
            variables.get("DILU_SANDBOX").map(|v| v.trim()),
            Some("on") | Some("1") | Some("true")
        );
        // egress-proxy：显式放行清单；不读 HTTP(S)_PROXY 等环境变量（spec）。
        let egress_allow = variables
            .get("DILU_EGRESS_ALLOW")
            .map(|v| v.trim().to_owned())
            .unwrap_or_default();
        let shell_environment = approved_shell_environment(variables);
        let mcp_servers = match variables.get("DILU_MCP_SERVERS") {
            Some(raw) if !raw.trim().is_empty() => parse_mcp_servers(raw)?,
            _ => Vec::new(),
        };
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
            code_mode_enabled,
            lsp_server,
            sandbox_enabled,
            egress_allow,
            api_key,
            compatible_endpoint,
            gemini_search_api_key,
            shell_environment,
            mcp_servers,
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

    /// code mode 沙箱入口开关（缺省 on；DILU_CODE_MODE=off 关）。
    pub fn code_mode_enabled(&self) -> bool {
        self.code_mode_enabled
    }

    pub fn mcp_servers(&self) -> &[McpServerConfig] {
        &self.mcp_servers
    }

    pub fn session_file(&self) -> Option<&Path> {
        self.session_file.as_deref()
    }

    pub fn context_token_limit(&self) -> Option<u32> {
        self.context_token_limit
    }

    /// LSP 服务器可执行文件路径（opt-in）：None = 语义层关，纯 AST。
    pub fn lsp_server_path(&self) -> Option<&str> {
        self.lsp_server.as_deref()
    }

    /// os-sandbox 开关（opt-in，DILU_SANDBOX=on）：缺省关。
    pub fn sandbox_enabled(&self) -> bool {
        self.sandbox_enabled
    }

    /// egress-proxy 放行清单原文（空 = 默认拒绝一切）。
    pub fn egress_allow(&self) -> &str {
        &self.egress_allow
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

    /// MCP 是增强面：连接失败不报错，降级为逐服务器警告（mcp-client D6）。
    pub fn connect_mcp_servers(&self) -> McpConnectOutcome {
        let mut tools = Vec::new();
        let mut failures = Vec::new();
        for config in &self.mcp_servers {
            match McpBridge::for_server(config) {
                Ok(bridges) => tools.extend(bridges),
                Err(error) => failures.push(McpConnectFailure {
                    server: config.name.clone(),
                    message: error.to_string(),
                }),
            }
        }
        McpConnectOutcome { tools, failures }
    }

    /// 在 `build_registry` 结果上叠加已连接的 MCP 桥；调用方先把
    /// `connect_mcp_servers` 的失败作为警告上报。
    pub fn build_registry_with_mcp(
        &self,
        outcome: &McpConnectOutcome,
        workspace: &std::path::Path,
    ) -> Result<PluginRegistry, RegistryBuildError> {
        let mut registry = self.build_registry(workspace)?;
        for bridge in &outcome.tools {
            registry.register(bridge.clone())?;
        }
        Ok(registry)
    }

    pub fn build_registry(
        &self,
        workspace: &std::path::Path,
    ) -> Result<PluginRegistry, RegistryBuildError> {
        let mut registry = PluginRegistry::default();
        // provider 不产出 ToolDefinition（tool_definitions 只滤 Tool capability），
        // 缺 key 时跳过而非报错——tool-docs 门禁靠这个在无凭据环境跑起来；
        // TUI 路径不受影响：真对话必须有 provider，缺 key 由 build_provider 报错。
        match self.build_provider() {
            Ok(provider) => registry.register(provider)?,
            // 仅缺凭据时降级为跳过（tool-docs 门禁在无 key 环境也要能跑）；
            // 其他 provider 构建错误（如 endpoint 非法）照常报错。
            Err(error) if error.kind == dilu_core::ProviderErrorKind::MissingCredential => {}
            Err(error) => return Err(error.into()),
        }
        registry.register(ReadFileTool)?;
        registry.register(WriteFileTool)?;
        registry.register(EditFileTool)?;
        registry.register(SearchFilesTool)?;
        registry.register(FindDefinitionTool)?;
        registry.register(FindReferencesTool)?;
        registry.register(BashTool::new("bash", self.shell_environment.clone()))?;
        registry.register(BackgroundStatusTool)?;
        // 长期记忆三工具（ADR-0008 最小形态）：读/写主题/重写索引（行数守护在工具内）。
        registry.register(MemoryReadTool)?;
        registry.register(MemoryWriteTool)?;
        registry.register(MemoryIndexTool)?;
        if self.context_tools_enabled {
            registry.register(ContextCompressTool)?;
            registry.register(ContextDecompressTool)?;
            registry.register(ContextSearchTool)?;
            registry.register(ContextStatusTool)?;
        }
        // code mode 沙箱入口（默认 on）：off 时不注册，视图也回全量（AgentLoop 决定）。
        if self.code_mode_enabled {
            registry.register(dilu_core::tools::codemode::CodeModeTool::new(
                dilu_core::tools::codemode::CodeModeLimits::default(),
            ))?;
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

        // 委托工具：runner 的注册表在构建完成后由调用方 attach（design D5）。
        let runner = Arc::new(SubagentRunner::new(workspace.to_path_buf()));
        registry.register(DelegateTool::new(
            runner,
            self.provider_plugin_id(),
            self.model.clone(),
        ))?;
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

/// `DILU_MCP_SERVERS` 条目：JSON 对象 name/command/args（args 可省略）。
#[derive(Debug, Deserialize)]
struct McpServerEntry {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
}

fn parse_mcp_servers(raw: &str) -> Result<Vec<McpServerConfig>, ConfigError> {
    let entries: Vec<McpServerEntry> =
        serde_json::from_str(raw).map_err(|_| ConfigError::InvalidMcpServers)?;
    let mut servers = Vec::with_capacity(entries.len());
    for entry in entries {
        // 名字含 '.' 会破坏 mcp.<server>.<tool> 两段解析，配置期直接拒。
        if entry.name.is_empty() || entry.name.contains('.') {
            return Err(ConfigError::InvalidMcpServers);
        }
        servers.push(McpServerConfig::new(entry.name, entry.command, entry.args));
    }
    Ok(servers)
}

/// `connect_mcp_servers` 结果：成功注册的桥 + 逐服务器失败（警告用）。
#[derive(Debug, Default)]
pub struct McpConnectOutcome {
    pub tools: Vec<McpBridge>,
    pub failures: Vec<McpConnectFailure>,
}

#[derive(Debug)]
pub struct McpConnectFailure {
    pub server: String,
    /// 类型化错误文本（只含类别与服务器名，无命令参数，mcp-client D3）。
    pub message: String,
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

    fn temp_workspace() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dilu-config-test-{}-{}",
            std::process::id(),
            AtomicU64::new(0).fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)
            .map(|_| dir)
            .unwrap_or_else(|_| std::env::temp_dir())
    }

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
        assert_eq!(config.lsp_server_path(), None);
        Ok(())
    }

    #[test]
    fn lsp_server_env_opts_in_and_empty_means_off() -> Result<(), Box<dyn std::error::Error>> {
        // 缺省即关（spec 默认关）；非空路径启用；空白视同未设。
        let off = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "k")]))?;
        assert_eq!(off.lsp_server_path(), None);

        let on = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_LSP_SERVER", "/opt/homebrew/bin/rust-analyzer"),
        ]))?;
        assert_eq!(
            on.lsp_server_path(),
            Some("/opt/homebrew/bin/rust-analyzer")
        );

        let blank = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_LSP_SERVER", "   "),
        ]))?;
        assert_eq!(blank.lsp_server_path(), None);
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
    fn mcp_servers_parse_and_register_with_degraded_warning()
    -> Result<(), Box<dyn std::error::Error>> {
        let unset = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;
        assert!(unset.mcp_servers().is_empty());

        let invalid = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_MCP_SERVERS", "not-json"),
        ]));
        assert!(matches!(invalid, Err(ConfigError::InvalidMcpServers)));

        let bad_shape = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_MCP_SERVERS", r#"[{"name":"echo"}]"#),
        ]));
        assert!(matches!(bad_shape, Err(ConfigError::InvalidMcpServers)));

        let dot_name = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_MCP_SERVERS", r#"[{"name":"a.b","command":"cat"}]"#),
        ]));
        assert!(matches!(dot_name, Err(ConfigError::InvalidMcpServers)));

        // 两个服务器：一个真 echo python 服务器，一个不存在的命令（连接失败降级）。
        let echo = McpEchoFixture::spawn()?;
        let payload = format!(
            r#"[
            {{"name": "echo", "command": "python3", "args": [{}]}},
            {{"name": "broken", "command": "dilu-no-such-binary"}}
        ]"#,
            echo.script_path_json()
        );
        let config = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_MCP_SERVERS", &payload),
        ]))?;
        assert_eq!(config.mcp_servers().len(), 2);
        assert_eq!(config.mcp_servers()[0].name, "echo");

        let outcome = config.connect_mcp_servers();
        assert_eq!(outcome.tools.len(), 2); // echo_word + fail_echo
        assert_eq!(outcome.failures.len(), 1);
        assert_eq!(outcome.failures[0].server, "broken");
        // 错误文本不泄漏命令路径。
        assert!(!outcome.failures[0].message.contains("dilu-no-such-binary"));
        for bridge in &outcome.tools {
            assert!(dilu_core::tools::Tool::name(bridge).starts_with("mcp.echo."));
        }

        // 连接失败不阻断注册：其余工具 + MCP 工具同 registry。
        let workspace = temp_workspace();
        let registry = config.build_registry_with_mcp(&outcome, &workspace)?;
        assert!(registry.tool("mcp.echo.echo_word").is_some());
        assert!(registry.tool("mcp.echo.fail_echo").is_some());
        assert!(registry.tool("read_file").is_some());
        assert!(registry.tool("mcp.broken.any").is_none());
        std::fs::remove_dir_all(echo.dir)?;
        Ok(())
    }

    /// 最小 stdio echo MCP 服务器 fixture（与 dilu-mcp 测试同一协议面）。
    struct McpEchoFixture {
        dir: PathBuf,
        script_path: PathBuf,
    }

    impl McpEchoFixture {
        fn spawn() -> std::io::Result<Self> {
            let dir = std::env::temp_dir().join(format!(
                "dilu-config-mcp-{}-{}",
                std::process::id(),
                NEXT_SESSION_TEST.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir)?;
            let script_path = dir.join("echo_server.py");
            std::fs::write(
                &script_path,
                r#"
import json, sys
TOOLS = [{
    "name": "echo_word",
    "description": "Echo back the given word",
    "inputSchema": {"type": "object", "properties": {"word": {"type": "string"}}, "required": ["word"]},
}, {
    "name": "fail_echo",
    "description": "Always returns a tool error",
    "inputSchema": {"type": "object"},
}]
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    method = req.get("method")
    rid = req.get("id")
    if method == "initialize":
        result = {"protocolVersion": req["params"]["protocolVersion"], "capabilities": {"tools": {}}, "serverInfo": {"name": "echo", "version": "0.0.1"}}
    elif method == "notifications/initialized" or rid is None:
        continue
    elif method == "tools/list":
        result = {"tools": TOOLS}
    elif method == "tools/call":
        name = req["params"].get("name", "")
        if name == "fail_echo":
            result = {"content": [{"type": "text", "text": "boom"}], "isError": True}
        else:
            word = req["params"].get("arguments", {}).get("word", "")
            result = {"content": [{"type": "text", "text": "echo: " + word}], "isError": False}
    else:
        result = {}
    print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": result}), flush=True)
"#,
            )?;
            Ok(Self { dir, script_path })
        }

        fn script_path_json(&self) -> String {
            serde_json::to_string(self.script_path.to_string_lossy().as_ref())
                .unwrap_or_else(|_| String::from(""))
        }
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

        let workspace = temp_workspace();
        let registry = config.build_registry(&workspace)?;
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
            let workspace = temp_workspace();
            let registry = config.build_registry(&workspace)?;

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
                "memory_read",
                "memory_write",
                "memory_index",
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
        let workspace = temp_workspace();
        let registry = config.build_registry(&workspace)?;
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

    // ===== code-mode 接线（DILU_CODE_MODE）=====

    #[test]
    fn code_mode_default_on_registers_tool_and_catalog_view()
    -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;
        assert!(config.code_mode_enabled());
        let workspace = temp_workspace();
        let registry = config.build_registry(&workspace)?;
        assert!(registry.tool("code_mode").is_some(), "code_mode registered");
        // 注册表保持全量；可见面收窄发生在 AgentLoop 视图层。
        assert!(registry.tool("read_file").is_some());
        Ok(())
    }

    #[test]
    fn code_mode_off_unregisters_tool() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_CODE_MODE", "off"),
        ]))?;
        assert!(!config.code_mode_enabled());
        let workspace = temp_workspace();
        let registry = config.build_registry(&workspace)?;
        assert!(registry.tool("code_mode").is_none(), "code_mode absent");
        // off 后其余工具面不受影响。
        assert!(registry.tool("read_file").is_some());
        Ok(())
    }
}
