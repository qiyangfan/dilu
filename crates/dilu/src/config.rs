use serde_json::Value;
use std::collections::HashMap;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dilu_core::approval::{
    AiReviewer, AlwaysAskInterceptor, ApprovalInterceptor, CachingInterceptor, ReviewTransport,
    ReviewingInterceptor,
};
use dilu_core::compression::{ContextPolicy, FoldGateConfig, GuardTierConfig};
use dilu_core::memory::{MemoryIndexTool, MemoryReadTool, MemoryWriteTool};
use dilu_core::plugins::{PluginRegistry, PluginRegistryError};
use dilu_core::symbol::{FindDefinitionTool, FindReferencesTool};
use dilu_core::tools::delegate::{DelegateTool, SubagentRunner};
use dilu_core::tools::user_question::AskUserQuestionTool;
use dilu_core::tools::{
    ApplicationAuthorizer, BackgroundStatusTool, BashTool, ContextCompressTool,
    ContextDecompressTool, ContextSearchTool, ContextStatusTool, DeleteFileTool, EditFileTool,
    PermissionTier, ReadFileTool, RestoreFileTool, SearchFilesTool, WebSearchProvider,
    WebSearchTool, WriteFileTool,
};
use dilu_core::user_question::{UserQuestionPolicy, UserQuestionWaitMode};
use dilu_core::{ModelCapability, Provider, ProviderError, ProviderId};
use dilu_mcp::{McpBridge, McpServerConfig};
use dilu_providers::{
    AnthropicProvider, DeepSeekProvider, GeminiProvider, GeminiWebSearchProvider,
    OpenAiChatProvider, OpenAiCompatibleProvider, OpenAiResponsesProvider,
};
use serde::{Deserialize, Serialize};

const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";
const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";

/// 审批询问超时缺省（design D2）：120 秒。
const APPROVAL_DEFAULT_TIMEOUT_SECS: u64 = 120;
const QUESTION_DEFAULT_TIMEOUT_SECS: u64 = 300;

#[derive(Debug)]
pub enum ConfigError {
    MissingProvider,
    UnknownProvider,
    MissingCredential(String),
    MissingModel,
    MissingCompatibleEndpoint,
    InvalidPermissionTier,
    InvalidContextTokenLimit,
    InvalidMcpServers,
    InvalidApprovalMode,
    InvalidApprovalTimeout,
    InvalidQuestionWaitMode,
    InvalidQuestionTimeout,
    InvalidSummaryExecutor,
    InvalidCompressionGateConfig,
    InvalidGuardTierConfig,
    UnsupportedBaseUrl,
    InvalidConfig(&'static str),
    InvalidModelOverrides,
    ConfigFile(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingProvider => formatter.write_str("provider vendor or protocol is required"),
            Self::UnknownProvider => formatter.write_str("unsupported provider vendor or protocol"),
            Self::MissingCredential(variable) => {
                write!(
                    formatter,
                    "required credential variable is missing: {variable}"
                )
            }
            Self::MissingModel => formatter.write_str("model is required for this provider"),
            Self::MissingCompatibleEndpoint => {
                formatter.write_str("base_url is required for the custom OpenAI-compatible provider")
            }
            Self::InvalidPermissionTier => formatter.write_str(
                "permission_tier must be read-only, workspace-write, or command-execution",
            ),
            Self::InvalidContextTokenLimit => {
                formatter.write_str("context_token_limit must be a positive integer")
            }
            Self::InvalidMcpServers => formatter
                .write_str("mcp_servers must be a JSON array of {name, command, args?, enabled?, timeout_secs?}"),
            Self::InvalidApprovalMode => {
                formatter.write_str("approval.mode must be off, ai_review, or always_ask")
            }
            Self::InvalidApprovalTimeout => formatter
                .write_str("approval.timeout_secs must be a positive integer up to 3600"),
            Self::InvalidQuestionWaitMode => formatter.write_str(
                "user_question.wait_mode must be wait_forever or recommended_after_timeout",
            ),
            Self::InvalidQuestionTimeout => formatter
                .write_str("user_question.timeout_secs must be a positive integer up to 3600"),
            Self::InvalidSummaryExecutor => {
                formatter.write_str("summary_executor must be provider or local")
            }
            Self::InvalidCompressionGateConfig => formatter.write_str(
                "compression settings must be: ratio in (0, 1], min_fold_tokens and protect_recent_turns positive integers",
            ),
            Self::InvalidGuardTierConfig => formatter.write_str(
                "guard ratios must be in (0, 1) with target_ratio < trigger_ratio",
            ),
            Self::UnsupportedBaseUrl => {
                formatter.write_str("base_url is not supported for this provider protocol")
            }
            Self::InvalidConfig(message) => write!(formatter, "invalid config: {message}"),
            Self::InvalidModelOverrides => formatter.write_str(
                "models must map \"provider/model\" to {image_input?, context_window?}",
            ),
            Self::ConfigFile(message) => write!(formatter, "config file error: {message}"),
        }
    }
}

impl Error for ConfigError {}

#[derive(Debug)]
pub enum RegistryBuildError {
    Provider(ProviderError),
    Registry(PluginRegistryError),
    /// ai_review 模式下裁判 provider 不可用（缺凭据/未注册）；
    /// 不阻断会话启动，调用方降级为不拦截并提示。
    ApprovalReviewerUnavailable(String),
}

impl fmt::Display for RegistryBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provider(error) => write!(formatter, "provider setup failed: {error}"),
            Self::Registry(error) => write!(formatter, "plugin registration failed: {error}"),
            Self::ApprovalReviewerUnavailable(message) => {
                write!(formatter, "approval ai reviewer unavailable: {message}")
            }
        }
    }
}

impl Error for RegistryBuildError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Provider(error) => Some(error),
            Self::Registry(error) => Some(error),
            Self::ApprovalReviewerUnavailable(_) => None,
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

#[derive(Clone)]
pub struct RuntimeConfig {
    provider_id: ProviderId,
    model: String,
    permission_tier: PermissionTier,
    session_file: Option<PathBuf>,
    context_policy: ContextPolicy,
    context_tools_enabled: bool,
    code_mode_enabled: bool,
    lsp_server: Option<String>,
    sandbox_enabled: bool,
    egress_allow: String,
    provider_target: ProviderTarget,
    review_target: Option<ProviderTarget>,
    gemini_search_api_key: Option<String>,
    shell_environment: Vec<(OsString, OsString)>,
    mcp_servers: Vec<McpServerConfig>,
    mcp_server_enabled: HashMap<String, bool>,
    approval_mode: ApprovalMode,
    approval_timeout_secs: u64,
    question_policy: UserQuestionPolicy,
    review_provider: Option<ProviderId>,
    review_model: Option<String>,
    summary_executor: SummaryExecutorChoice,
    compat_claude: bool,
    subagent_prompts_dir: Option<PathBuf>,
    tui_language: Option<String>,
    tui_status_mode: Option<String>,
    model_overrides: Vec<(ProviderId, String, dilu_core::ModelMetadataOverride)>,
    /// 显式或默认 JSON 配置路径；None 表示从环境构造或默认文件不存在。
    config_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct ProviderTarget {
    id: ProviderId,
    api_key: Option<String>,
    endpoint: Option<String>,
}

#[derive(Clone, Debug)]
struct ResolvedProvider {
    id: ProviderId,
    endpoint: Option<String>,
    credential_env: String,
    credential_optional: bool,
}

/// 摘要执行器选择（summary-executor-pluggable D3）：provider = 主模型
/// 智能摘要（缺省），local = 纯本地抽取；非法值报错停启（fail closed）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummaryExecutorChoice {
    Provider,
    Local,
}

/// 审批模式（approval-engine design D4）：off = 现状（不拦截），
/// ai_review = 裁判建议 + 询问，always_ask = 每个执行类新动作都询问。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApprovalMode {
    Off,
    AiReview,
    AlwaysAsk,
}

impl RuntimeConfig {
    /// 从配置值与运行环境映射构造运行时配置。配置值来自 JSON 文件，
    /// 环境映射只用于凭据和 shell 白名单；不再读取任何 `DILU_*` 环境变量。
    pub fn from_config_values(
        values: &HashMap<String, String>,
        optional_credentials: bool,
    ) -> Result<Self, ConfigError> {
        let resolved = resolve_provider(values, "")?;
        let api_key = match non_empty(values, &resolved.credential_env) {
            Some(value) => Some(value.to_owned()),
            None if optional_credentials || resolved.credential_optional => None,
            None => return Err(ConfigError::MissingCredential(resolved.credential_env)),
        };
        let model = match non_empty(values, "model") {
            Some(model) => model.to_owned(),
            None if resolved.id == ProviderId::Gemini => DEFAULT_GEMINI_MODEL.to_owned(),
            None if resolved.id == ProviderId::DeepSeek => DEFAULT_DEEPSEEK_MODEL.to_owned(),
            None => return Err(ConfigError::MissingModel),
        };
        let permission_tier = match non_empty(values, "permission_tier") {
            None | Some("read-only") => PermissionTier::ReadOnly,
            Some("workspace-write") => PermissionTier::WorkspaceWrite,
            Some("command-execution") => PermissionTier::CommandExecution,
            Some(_) => return Err(ConfigError::InvalidPermissionTier),
        };
        let session_file = non_empty(values, "session_file").map(PathBuf::from);
        let context_token_limit = match non_empty(values, "context_token_limit") {
            Some(raw) => match raw.parse::<u32>() {
                Ok(limit) if limit > 0 => Some(limit),
                _ => return Err(ConfigError::InvalidContextTokenLimit),
            },
            None => None,
        };
        let context_tools_enabled = parse_bool_opt(values, "context_tools", true)?;
        let code_mode_enabled = parse_bool_opt(values, "code_mode", true)?;
        let lsp_server = non_empty(values, "lsp_server").map(str::to_owned);
        let sandbox_enabled = parse_bool_opt(values, "sandbox", false)?;
        let egress_allow = non_empty(values, "egress_allow")
            .map(str::to_owned)
            .unwrap_or_default();
        let shell_environment = approved_shell_environment(values);
        let (mcp_servers, mcp_server_enabled) = match non_empty(values, "mcp_servers") {
            Some(raw) => parse_mcp_servers(raw)?,
            None => (Vec::new(), HashMap::new()),
        };
        let approval_mode = match non_empty(values, "approval_mode") {
            None | Some("off") => ApprovalMode::Off,
            Some("ai_review") => ApprovalMode::AiReview,
            Some("always_ask") => ApprovalMode::AlwaysAsk,
            Some(_) => return Err(ConfigError::InvalidApprovalMode),
        };
        let summary_executor = match non_empty(values, "summary_executor") {
            None | Some("provider") => SummaryExecutorChoice::Provider,
            Some("local") => SummaryExecutorChoice::Local,
            Some(_) => return Err(ConfigError::InvalidSummaryExecutor),
        };
        let compression_gate = parse_compression_gate(values)?;
        let guard_tier = parse_guard_tier(values)?;
        let context_policy = ContextPolicy::new(context_token_limit, compression_gate, guard_tier);
        let approval_timeout_secs = match non_empty(values, "approval_timeout_secs") {
            Some(raw) => match raw.parse::<u64>() {
                Ok(secs) if (1..=3600).contains(&secs) => secs,
                _ => return Err(ConfigError::InvalidApprovalTimeout),
            },
            None => APPROVAL_DEFAULT_TIMEOUT_SECS,
        };
        let question_mode = match values.get("user_question_wait_mode").map(String::as_str) {
            None | Some("wait_forever") => UserQuestionWaitMode::WaitForever,
            Some("recommended_after_timeout") => UserQuestionWaitMode::RecommendedAfterTimeout,
            Some(_) => return Err(ConfigError::InvalidQuestionWaitMode),
        };
        let question_timeout_secs =
            match values.get("user_question_timeout_secs").map(String::as_str) {
                Some(raw) => match raw.parse::<u64>() {
                    Ok(secs) if (1..=3600).contains(&secs) => secs,
                    _ => return Err(ConfigError::InvalidQuestionTimeout),
                },
                None => QUESTION_DEFAULT_TIMEOUT_SECS,
            };
        let question_policy = UserQuestionPolicy {
            mode: question_mode,
            timeout_secs: question_timeout_secs,
        };
        let review_model = non_empty(values, "review_model").map(str::to_owned);
        let has_review_target = non_empty(values, "review_vendor").is_some()
            || non_empty(values, "review_protocol").is_some()
            || non_empty(values, "review_base_url").is_some();
        let (review_provider, review_target) = if has_review_target {
            let resolved_review = resolve_provider(values, "review_")?;
            let review_key = non_empty(values, &resolved_review.credential_env).map(str::to_owned);
            (
                Some(resolved_review.id),
                Some(ProviderTarget {
                    id: resolved_review.id,
                    api_key: review_key,
                    endpoint: resolved_review.endpoint,
                }),
            )
        } else {
            (None, None)
        };
        let gemini_search_api_key = if resolved.id == ProviderId::Gemini {
            None
        } else {
            non_empty(values, "GEMINI_API_KEY").map(str::to_owned)
        };
        let compat_claude = parse_bool_opt(values, "compat_claude", false)?;
        let subagent_prompts_dir = non_empty(values, "subagent_prompts_dir").map(PathBuf::from);
        let tui_language = parse_tui_language(non_empty(values, "tui_language"))?;
        let tui_status_mode = parse_tui_status_mode(non_empty(values, "tui_status_mode"))?;
        let model_overrides = parse_model_overrides(non_empty(values, "models").unwrap_or(""))?;
        Ok(Self {
            provider_id: resolved.id,
            model,
            permission_tier,
            session_file,
            context_policy,
            context_tools_enabled,
            code_mode_enabled,
            lsp_server,
            sandbox_enabled,
            egress_allow,
            provider_target: ProviderTarget {
                id: resolved.id,
                api_key,
                endpoint: resolved.endpoint,
            },
            review_target,
            gemini_search_api_key,
            shell_environment,
            mcp_servers,
            mcp_server_enabled,
            approval_mode,
            approval_timeout_secs,
            question_policy,
            review_provider,
            review_model,
            summary_executor,
            compat_claude,
            subagent_prompts_dir,
            tui_language,
            tui_status_mode,
            model_overrides,
            config_path: None,
        })
    }

    pub fn load_from_path(
        path: &Path,
        environment: &HashMap<String, String>,
        optional_credentials: bool,
    ) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::ConfigFile(format!("{}: {error}", path.display())))?;
        let json: Value = serde_json::from_str(&text)
            .map_err(|error| ConfigError::ConfigFile(format!("{}: {error}", path.display())))?;
        let values = flatten_file_config(&json)?;
        let merged = merge_environment_for_config(values, environment);
        let mut config = Self::from_config_values(&merged, optional_credentials)?;
        config.config_path = Some(path.to_path_buf());
        Ok(config)
    }

    pub fn load_default(
        environment: &HashMap<String, String>,
        optional_credentials: bool,
    ) -> Result<Self, ConfigError> {
        let path = default_config_path(environment).ok_or_else(|| {
            ConfigError::ConfigFile("cannot determine the user config directory".to_owned())
        })?;
        if !path.exists() {
            let merged = merge_environment_for_config(HashMap::new(), environment);
            let mut config = Self::from_config_values(&merged, optional_credentials)?;
            config.config_path = Some(path);
            return Ok(config);
        }
        Self::load_from_path(&path, environment, optional_credentials)
    }

    /// tool-docs 门禁使用的无凭据默认配置，不依赖用户配置文件或环境变量。
    pub fn tool_docs() -> Result<Self, ConfigError> {
        let mut values = HashMap::new();
        values.insert("vendor".to_owned(), "gemini".to_owned());
        values.insert("model".to_owned(), DEFAULT_GEMINI_MODEL.to_owned());
        Self::from_config_values(&values, true)
    }

    pub fn provider_id(&self) -> ProviderId {
        self.provider_id
    }

    pub fn provider_plugin_id(&self) -> &'static str {
        provider_plugin_id(self.provider_id)
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn compat_claude(&self) -> bool {
        self.compat_claude
    }

    pub fn subagent_prompts_dir(&self) -> Option<&Path> {
        self.subagent_prompts_dir.as_deref()
    }

    pub fn tui_language(&self) -> Option<&str> {
        self.tui_language.as_deref()
    }

    pub fn tui_status_mode(&self) -> Option<&str> {
        self.tui_status_mode.as_deref()
    }

    pub fn model_metadata_override(
        &self,
        provider_id: ProviderId,
        model: &str,
    ) -> Option<dilu_core::ModelMetadataOverride> {
        self.model_overrides
            .iter()
            .find(|(id, name, _)| *id == provider_id && name == model)
            .map(|(_, _, metadata_override)| metadata_override.clone())
    }

    pub fn permission_tier(&self) -> PermissionTier {
        self.permission_tier
    }

    pub fn context_tools_enabled(&self) -> bool {
        self.context_tools_enabled
    }

    /// code mode 沙箱入口开关（缺省 on；配置 `code_mode: false` 关）。
    pub fn code_mode_enabled(&self) -> bool {
        self.code_mode_enabled
    }

    pub fn mcp_servers(&self) -> &[McpServerConfig] {
        &self.mcp_servers
    }

    pub fn mcp_server_enabled(&self, name: &str) -> bool {
        self.mcp_server_enabled.get(name).copied().unwrap_or(true)
    }

    pub fn session_file(&self) -> Option<&Path> {
        self.session_file.as_deref()
    }

    /// 覆盖会话文件路径（headless-runner 4.2）：`--session-file` 优先于
    /// 配置文件里的 `session_file`，由 CLI 在加载配置后调用；None 恢复默认规则。
    pub fn with_session_file(mut self, path: Option<PathBuf>) -> Self {
        self.session_file = path;
        self
    }

    pub fn context_policy(&self) -> &ContextPolicy {
        &self.context_policy
    }

    pub fn context_token_limit(&self) -> Option<u32> {
        self.context_policy.context_token_limit()
    }

    /// LSP 服务器可执行文件路径（opt-in）：None = 语义层关，纯 AST。
    pub fn lsp_server_path(&self) -> Option<&str> {
        self.lsp_server.as_deref()
    }

    /// os-sandbox 开关（opt-in，配置 `sandbox: true`）：缺省关。
    pub fn sandbox_enabled(&self) -> bool {
        self.sandbox_enabled
    }

    /// egress-proxy 放行清单原文（空 = 默认拒绝一切）。
    pub fn egress_allow(&self) -> &str {
        &self.egress_allow
    }

    pub fn build_provider(&self) -> Result<Arc<dyn Provider>, ProviderError> {
        build_provider_instance(&self.provider_target)
    }

    fn build_review_provider(&self) -> Result<Arc<dyn Provider>, ProviderError> {
        match &self.review_target {
            Some(target) => build_provider_instance(target),
            None => self.build_provider(),
        }
    }

    /// MCP 是增强面：连接失败不报错，降级为逐服务器警告（mcp-client D6）。
    pub fn connect_mcp_servers(&self) -> McpConnectOutcome {
        self.connect_mcp_servers_with_connections().outcome
    }

    pub(crate) fn connect_mcp_servers_with_connections(&self) -> McpRuntimeConnectionSet {
        let mut tools = Vec::new();
        let mut servers = Vec::new();
        let mut connections = Vec::new();
        let mut failures = Vec::new();
        for config in &self.mcp_servers {
            if !self.mcp_server_enabled(&config.name) {
                continue;
            }
            match dilu_mcp::McpServerConnection::connect(config) {
                Ok(connection) => {
                    servers.push(config.name.clone());
                    tools.extend(connection.bridges().iter().cloned());
                    connections.push(connection);
                }
                Err(error) => failures.push(McpConnectFailure {
                    server: config.name.clone(),
                    message: error.to_string(),
                }),
            }
        }
        McpRuntimeConnectionSet {
            outcome: McpConnectOutcome {
                tools,
                servers,
                failures,
            },
            connections,
        }
    }

    pub fn install_mcp_server(&mut self, server: McpServerConfig) -> Result<(), ConfigError> {
        let staged = self.staged_with_mcp_server(server)?;
        self.replace_mcp_servers(&staged)
    }

    pub fn staged_with_mcp_server_json(
        &self,
        name: &str,
        definition: &str,
    ) -> Result<Self, ConfigError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Definition {
            command: String,
            #[serde(default)]
            args: Vec<String>,
            #[serde(default = "default_mcp_timeout_secs")]
            timeout_secs: u64,
        }
        let definition: Definition =
            serde_json::from_str(definition).map_err(|_| ConfigError::InvalidMcpServers)?;
        self.staged_with_mcp_server(
            McpServerConfig::new(name, definition.command, definition.args)
                .with_timeout_secs(definition.timeout_secs),
        )
    }

    fn staged_with_mcp_server(&self, server: McpServerConfig) -> Result<Self, ConfigError> {
        if server.name.trim().is_empty()
            || server.name.contains('.')
            || server.command.trim().is_empty()
            || self.mcp_servers.iter().any(|item| item.name == server.name)
        {
            return Err(ConfigError::InvalidMcpServers);
        }
        let mut staged = self.clone();
        staged.mcp_server_enabled.insert(server.name.clone(), false);
        staged.mcp_servers.push(server);
        Ok(staged)
    }

    pub fn staged_with_mcp_server_enabled(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<Self, ConfigError> {
        let mut staged = self.clone();
        let server_exists = staged.mcp_servers.iter().any(|server| server.name == name);
        if !server_exists {
            return Err(ConfigError::InvalidMcpServers);
        }
        staged.mcp_server_enabled.insert(name.to_owned(), enabled);
        Ok(staged)
    }

    pub fn persist_mcp_servers_from(&mut self, staged: &RuntimeConfig) -> Result<(), ConfigError> {
        self.replace_mcp_servers(staged)
    }

    pub fn set_mcp_server_enabled(&mut self, name: &str, enabled: bool) -> Result<(), ConfigError> {
        let staged = self.staged_with_mcp_server_enabled(name, enabled)?;
        self.persist_mcp_servers_from(&staged)
    }

    fn replace_mcp_servers(&mut self, staged: &RuntimeConfig) -> Result<(), ConfigError> {
        let path = self.config_path.as_ref().ok_or_else(|| {
            ConfigError::ConfigFile("no persistent config path is available".to_owned())
        })?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| ConfigError::ConfigFile(error.to_string()))?;
        }
        let metadata = std::fs::symlink_metadata(path);
        if let Ok(metadata) = &metadata
            && (metadata.file_type().is_symlink() || !metadata.is_file())
        {
            return Err(ConfigError::ConfigFile(
                "MCP config target must be a regular file".to_owned(),
            ));
        }
        let entries = staged
            .mcp_servers
            .iter()
            .map(|server| {
                serde_json::json!({
                    "name": server.name,
                    "command": server.command,
                    "args": server.args,
                    "timeout_secs": server.timeout_secs,
                    "enabled": staged.mcp_server_enabled(&server.name),
                })
            })
            .collect::<Vec<_>>();
        let content = match std::fs::read_to_string(path) {
            Ok(raw) => {
                let value: Value = serde_json::from_str(&raw)
                    .map_err(|error| ConfigError::ConfigFile(error.to_string()))?;
                if !value.is_object() {
                    return Err(ConfigError::ConfigFile(
                        "config root must be a JSON object".to_owned(),
                    ));
                }
                replace_top_level_json_field(&raw, "mcp_servers", &Value::Array(entries))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                serde_json::to_string_pretty(&serde_json::json!({"mcp_servers": entries}))
                    .map_err(|error| ConfigError::ConfigFile(error.to_string()))?
            }
            Err(error) => return Err(ConfigError::ConfigFile(error.to_string())),
        };
        dilu_core::fsutil::atomic_replace(path, content.as_bytes(), true, ".dilu-mcp")
            .map_err(|error| ConfigError::ConfigFile(error.to_string()))?;
        self.mcp_servers.clone_from(&staged.mcp_servers);
        self.mcp_server_enabled
            .clone_from(&staged.mcp_server_enabled);
        Ok(())
    }

    /// 在 `build_registry` 结果上叠加 MCP 桥，并保留 provider 降级警告。
    pub fn build_registry_with_mcp_and_warnings(
        &self,
        outcome: &McpConnectOutcome,
        workspace: &std::path::Path,
    ) -> Result<(PluginRegistry, Vec<String>), RegistryBuildError> {
        self.build_registry_with_mcp_and_warnings_with_events(outcome, workspace, None)
    }

    /// 带摘要事件总线槽的版本：运行时把当前回合总线填入，摘要 provider 调用也产出
    /// 同形 provider-completed 事件（审计/trace/JSONL/TUI 共用一条口径）。
    pub(crate) fn build_registry_with_mcp_and_warnings_with_events(
        &self,
        outcome: &McpConnectOutcome,
        workspace: &std::path::Path,
        summary_event_slot: Option<Arc<std::sync::Mutex<Option<Arc<dilu_core::events::EventBus>>>>>,
    ) -> Result<(PluginRegistry, Vec<String>), RegistryBuildError> {
        let (mut registry, warnings) =
            self.build_registry_with_warnings_and_events(workspace, summary_event_slot)?;
        for bridge in &outcome.tools {
            registry.register(bridge.clone())?;
        }
        Ok((registry, warnings))
    }

    pub fn build_registry_with_mcp(
        &self,
        outcome: &McpConnectOutcome,
        workspace: &std::path::Path,
    ) -> Result<PluginRegistry, RegistryBuildError> {
        self.build_registry_with_mcp_and_warnings(outcome, workspace)
            .map(|(registry, _)| registry)
    }

    pub fn build_registry(
        &self,
        workspace: &std::path::Path,
    ) -> Result<PluginRegistry, RegistryBuildError> {
        self.build_registry_with_warnings(workspace)
            .map(|(registry, _)| registry)
    }

    /// 同 build_registry，另返降级警告文本（供调用方入 TUI 警告通道；
    /// 评审 P1-2：与 MCP/审批降级同口径，不走 stderr）。
    pub fn build_registry_with_warnings(
        &self,
        workspace: &std::path::Path,
    ) -> Result<(PluginRegistry, Vec<String>), RegistryBuildError> {
        self.build_registry_with_warnings_and_events(workspace, None)
    }

    fn build_registry_with_warnings_and_events(
        &self,
        workspace: &std::path::Path,
        summary_event_slot: Option<Arc<std::sync::Mutex<Option<Arc<dilu_core::events::EventBus>>>>>,
    ) -> Result<(PluginRegistry, Vec<String>), RegistryBuildError> {
        let mut registry = PluginRegistry::default();
        let mut warnings = Vec::new();
        // provider 不产出 ToolDefinition（tool_definitions 只滤 Tool capability），
        // 缺 key 时跳过而非报错——tool-docs 门禁靠这个在无凭据环境跑起来；
        // TUI 路径不受影响：真对话必须有 provider，缺 key 由 build_provider 报错。
        let provider = match self.build_provider() {
            Ok(provider) => Some(provider),
            // 仅缺凭据时降级为跳过（tool-docs 门禁在无 key 环境也要能跑）；
            // 其他 provider 构建错误（如 endpoint 非法）照常报错。
            Err(error) if error.kind == dilu_core::ProviderErrorKind::MissingCredential => None,
            Err(error) => return Err(error.into()),
        };
        // 摘要执行器（summary-executor-pluggable）：生产路径必须有可用执行器
        // （spec：注册表恒有摘要器）。provider 可用且选中 provider → 模型摘要
        // 执行器；否则本地执行器（显式 local 或 provider 缺 key 降级）。
        // 注意：若未来同时注册多个 SummaryExecutor 插件，
        // first_summary_executor 按「注册顺序」取第一个（plugins.iter()
        // .find_map 实现，plugins.rs:221 注释同口径）；互斥注册是当前约定
        // （评审 P2-1），顺序在互斥前提下无行为差异。
        match (self.summary_executor, provider.as_ref()) {
            (SummaryExecutorChoice::Provider, Some(provider)) => {
                let executor = crate::summary_provider::ProviderSummaryExecutor::new(
                    Arc::clone(provider),
                    self.model.clone(),
                );
                let executor = match summary_event_slot {
                    Some(slot) => executor.with_event_bus_slot(slot),
                    None => executor,
                };
                registry.register(executor)?;
            }
            (SummaryExecutorChoice::Provider, None) => {
                // provider 缺 key 降级 + 警告收集（与 mcp 降级同通道，评审 P1-2）。
                warnings.push(
                    "provider credentials unavailable; \
                     falling back to local extractive summarizer"
                        .to_owned(),
                );
                registry.register(dilu_core::compression::LocalSummaryExecutor)?;
            }
            (SummaryExecutorChoice::Local, _) => {
                registry.register(dilu_core::compression::LocalSummaryExecutor)?;
            }
        }
        if let Some(provider) = provider {
            registry.register(provider)?;
        }
        registry.register(ReadFileTool)?;
        registry.register(WriteFileTool)?;
        registry.register(EditFileTool)?;
        // 回收站删除（recycle-bin-delete）：删除 = 移进 .dilu/trash，可恢复；
        // 两个动作均执行类审批。
        registry.register(DeleteFileTool)?;
        registry.register(RestoreFileTool)?;
        registry.register(SearchFilesTool)?;
        registry.register(FindDefinitionTool)?;
        registry.register(FindReferencesTool)?;
        registry.register(BashTool::new("bash", self.shell_environment.clone()))?;
        registry.register(BackgroundStatusTool)?;
        registry.register(AskUserQuestionTool)?;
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
        let runner = Arc::new(
            SubagentRunner::new(workspace.to_path_buf())
                .with_prompt_dir(self.subagent_prompts_dir.clone()),
        );
        registry.register(DelegateTool::new(
            runner,
            self.provider_plugin_id(),
            self.model.clone(),
        ))?;
        Ok((registry, warnings))
    }

    /// 摘要执行器选择访问器（评审 P2-3，与 approval_mode 同型）。
    pub fn summary_executor(&self) -> SummaryExecutorChoice {
        self.summary_executor
    }

    /// 当前模型是否明确声明支持图片输入；能力只来自模型目录元数据。
    pub fn image_input_supported(&self) -> bool {
        self.build_provider()
            .map(|provider| {
                let mut metadata = provider.metadata(&self.model);
                if let Some(metadata_override) =
                    self.model_metadata_override(self.provider_id, &self.model)
                {
                    metadata_override.apply_to(&mut metadata);
                }
                metadata
                    .capabilities
                    .is_some_and(|capabilities| capabilities.contains(&ModelCapability::ImageInput))
            })
            .unwrap_or(false)
    }

    /// 经济闸门参数（auto-compression-economics D7）。
    pub fn compression_gate(&self) -> FoldGateConfig {
        self.context_policy.fold_gate_config().clone()
    }

    /// 守护层参数（context-guard-tier）。
    pub fn guard_tier(&self) -> GuardTierConfig {
        self.context_policy.guard_tier_config().clone()
    }

    pub fn build_authorizer(&self) -> ApplicationAuthorizer {
        ApplicationAuthorizer::new(self.permission_tier)
    }

    pub fn approval_mode(&self) -> ApprovalMode {
        self.approval_mode
    }

    pub fn approval_timeout_secs(&self) -> u64 {
        self.approval_timeout_secs
    }

    pub fn question_policy(&self) -> UserQuestionPolicy {
        self.question_policy
    }

    pub fn review_provider(&self) -> Option<ProviderId> {
        self.review_provider
    }

    pub fn review_model(&self) -> Option<&str> {
        self.review_model.as_deref()
    }

    /// 组装审批拦截器（approval-engine 3.3）：按模式返回 None（off）或
    /// 缓存前置的对应拦截器。裁判 provider 不可用（缺凭据）时降级为
    /// always_ask（design D4：审批是降噪器，缺裁判不阻断会话、更不
    /// 允许审批面消失；降级语义即 always_ask 并由调用方告警）。
    pub fn build_approval_interceptor(
        &self,
        workspace: &Path,
        event_bus: Option<Arc<dilu_core::events::EventBus>>,
        shared_cache: Option<&Arc<dilu_core::approval::ApprovalCacheState>>,
    ) -> Result<Option<Box<dyn ApprovalInterceptor>>, RegistryBuildError> {
        let inner: Box<dyn ApprovalInterceptor> = match self.approval_mode {
            ApprovalMode::Off => return Ok(None),
            ApprovalMode::AlwaysAsk => Box::new(AlwaysAskInterceptor),
            ApprovalMode::AiReview => {
                let provider_id = self.review_provider.unwrap_or(self.provider_id);
                // 裁判 provider 独立构建（design D4）：不走注册表查引（Box 泛指无法
                // Arc 化）；构建失败（缺凭据等）= 降级 always_ask，不 fail-open。
                let model = self
                    .review_model
                    .clone()
                    .unwrap_or_else(|| self.model.clone());
                match self.build_review_provider() {
                    Ok(provider) => Box::new(ReviewingInterceptor::new(Box::new(AiReviewer::new(
                        ProviderReviewTransport { provider, model },
                    )))),
                    Err(error) => {
                        return self.build_fallback_ask(workspace, event_bus, shared_cache, format!(
                            "review provider {} unavailable ({error}); falling back to always_ask",
                            provider_plugin_id(provider_id)
                        ));
                    }
                }
            }
        };
        let wrapped = wrap_with_cache_and_events(workspace, inner, event_bus, shared_cache);
        Ok(Some(wrapped))
    }

    /// 裁判不可用时的降级组装（design D4）：always_ask 语义 + 缓存/审计
    /// 面保持一致；告警文本在本函数内 eprintln 直接输出，返回 Ok(拦截器)。
    /// 不走 Err 返回值：错误通道只留给调用方的意外失败分支。
    fn build_fallback_ask(
        &self,
        workspace: &Path,
        event_bus: Option<Arc<dilu_core::events::EventBus>>,
        shared_cache: Option<&Arc<dilu_core::approval::ApprovalCacheState>>,
        warning: String,
    ) -> Result<Option<Box<dyn ApprovalInterceptor>>, RegistryBuildError> {
        let wrapped = wrap_with_cache_and_events(
            workspace,
            Box::new(AlwaysAskInterceptor),
            event_bus,
            shared_cache,
        );
        eprintln!("warning: {warning}");
        Ok(Some(wrapped))
    }

    fn gemini_search_api_key(&self) -> Option<&str> {
        if self.provider_id == ProviderId::Gemini {
            self.provider_target.api_key.as_deref()
        } else {
            self.gemini_search_api_key.as_deref()
        }
    }
}

/// 审批拦截器的缓存/事件统一包装（C18 单源）：主路径与降级 always_ask
/// 共用，保证缓存代际与事件总线接线一致。
fn wrap_with_cache_and_events(
    workspace: &Path,
    inner: Box<dyn ApprovalInterceptor>,
    event_bus: Option<Arc<dilu_core::events::EventBus>>,
    shared_cache: Option<&Arc<dilu_core::approval::ApprovalCacheState>>,
) -> Box<dyn ApprovalInterceptor> {
    let mut caching = match shared_cache {
        // 共享缓存代：宿主持同一 Arc，plugin_manager 启停即失效（场景 3）。
        Some(cache) => {
            CachingInterceptor::with_shared_cache(workspace.to_path_buf(), inner, Arc::clone(cache))
        }
        None => CachingInterceptor::new(workspace.to_path_buf(), inner),
    };
    if let Some(bus) = event_bus {
        caching = caching.with_event_bus(bus);
    }
    Box::new(caching)
}

/// ProviderId 的插件注册名（provider_plugin_id 的动态版）。
pub(crate) fn provider_plugin_id(provider_id: ProviderId) -> &'static str {
    // 注册表穷尽性由 tests::provider_registry_covers_all_ids 断言保证；
    // 兜底名仅供测试失约时的静态路径不 panic（生产配置先经 by_name 校验）。
    ProviderSpec::by_id(provider_id).map_or("provider.unknown", |spec| spec.plugin_id)
}

/// 裁判传输：把 Provider::complete 适配成 ReviewTransport。
/// 只发一条 user 消息（裁判 prompt 已最小化：动作类型 + 目标摘要）；
/// 零工具，取回文本。
struct ProviderReviewTransport {
    provider: Arc<dyn Provider>,
    model: String,
}

impl ReviewTransport for ProviderReviewTransport {
    fn review_completion(&self, prompt: &str) -> Result<String, String> {
        dilu_core::complete_oneshot(
            self.provider.as_ref(),
            &self.model.clone(),
            vec![dilu_core::Message {
                role: dilu_core::Role::User,
                content: prompt.to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            }],
            None,
        )
        .map_err(|error| error.to_string())
    }
}

/// 只替换 JSON 对象的一层字段值，保留其他字节与原有缩进/空白。
fn replace_top_level_json_field(
    content: &str,
    field: &str,
    value: &Value,
) -> Result<String, ConfigError> {
    let bytes = content.as_bytes();
    let open = skip_json_whitespace(bytes, 0);
    if bytes.get(open) != Some(&b'{') {
        return Err(json_update_error());
    }

    let mut cursor = skip_json_whitespace(bytes, open + 1);
    let mut first_key_start = None;
    let mut target_range = None;
    let close = if bytes.get(cursor) == Some(&b'}') {
        cursor
    } else {
        loop {
            let key_start = cursor;
            let key_end = scan_json_string(bytes, key_start).ok_or_else(json_update_error)?;
            if first_key_start.is_none() {
                first_key_start = Some(key_start);
            }
            let key: String = serde_json::from_slice(&bytes[key_start..key_end])
                .map_err(|_| json_update_error())?;
            cursor = skip_json_whitespace(bytes, key_end);
            if bytes.get(cursor) != Some(&b':') {
                return Err(json_update_error());
            }
            let value_start = skip_json_whitespace(bytes, cursor + 1);
            let value_end = scan_json_value(bytes, value_start).ok_or_else(json_update_error)?;
            if key == field
                && target_range
                    .replace((key_start, value_start, value_end))
                    .is_some()
            {
                return Err(ConfigError::ConfigFile(format!(
                    "config contains duplicate top-level {field} fields"
                )));
            }
            cursor = skip_json_whitespace(bytes, value_end);
            match bytes.get(cursor) {
                Some(b',') => cursor = skip_json_whitespace(bytes, cursor + 1),
                Some(b'}') => break cursor,
                _ => return Err(json_update_error()),
            }
        }
    };

    let newline = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    if let Some((key_start, value_start, value_end)) = target_range {
        let indent = json_member_indent(content, key_start);
        let pretty = indent.is_some() || bytes[value_start..value_end].contains(&b'\n');
        let serialized = format_json_value(value, pretty, indent.unwrap_or_default(), newline)?;
        let mut updated = String::with_capacity(content.len() + serialized.len());
        updated.push_str(&content[..value_start]);
        updated.push_str(&serialized);
        updated.push_str(&content[value_end..]);
        return Ok(updated);
    }

    let first_indent = first_key_start
        .and_then(|index| json_member_indent(content, index))
        .map(str::to_owned);
    let closing_indent = json_member_indent(content, close).map(str::to_owned);
    let pretty = first_indent.is_some() || closing_indent.is_some();
    let indent = first_indent.clone().or_else(|| {
        closing_indent
            .as_ref()
            .map(|indent| format!("{indent}{}", infer_indent_step(content)))
    });
    let indent = indent.as_deref().unwrap_or_default();
    let serialized = format_json_value(value, pretty, indent, newline)?;
    let property = format!("\"{field}\": {serialized}");

    let mut updated = String::with_capacity(content.len() + property.len() + indent.len() + 8);
    if first_key_start.is_none() && pretty {
        updated.push_str(&content[..open + 1]);
        updated.push_str(newline);
        updated.push_str(indent);
        updated.push_str(&property);
        updated.push_str(newline);
        updated.push_str(closing_indent.as_deref().unwrap_or_default());
        updated.push_str(&content[close..]);
        return Ok(updated);
    }

    let insertion = trim_json_whitespace_before(bytes, close);
    updated.push_str(&content[..insertion]);
    if first_key_start.is_some() {
        if pretty {
            updated.push(',');
            updated.push_str(newline);
            updated.push_str(indent);
        } else {
            updated.push_str(", ");
        }
    }
    updated.push_str(&property);
    updated.push_str(&content[insertion..]);
    Ok(updated)
}

fn json_update_error() -> ConfigError {
    ConfigError::ConfigFile("could not safely update the MCP config field".to_owned())
}

fn skip_json_whitespace(bytes: &[u8], mut index: usize) -> usize {
    while matches!(bytes.get(index), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        index += 1;
    }
    index
}

fn trim_json_whitespace_before(bytes: &[u8], mut index: usize) -> usize {
    while index > 0 && matches!(bytes[index - 1], b' ' | b'\t' | b'\n' | b'\r') {
        index -= 1;
    }
    index
}

fn scan_json_string(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut index = start + 1;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'\\' => index = index.checked_add(2)?,
            b'"' => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

fn scan_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'"' => scan_json_string(bytes, start),
        opening @ (b'{' | b'[') => {
            let mut closers = vec![if *opening == b'{' { b'}' } else { b']' }];
            let mut index = start + 1;
            let mut in_string = false;
            let mut escaped = false;
            while let Some(byte) = bytes.get(index) {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else {
                        match byte {
                            b'\\' => escaped = true,
                            b'"' => in_string = false,
                            _ => {}
                        }
                    }
                } else {
                    match byte {
                        b'"' => in_string = true,
                        b'{' => closers.push(b'}'),
                        b'[' => closers.push(b']'),
                        b'}' | b']' if closers.pop() == Some(*byte) => {
                            if closers.is_empty() {
                                return Some(index + 1);
                            }
                        }
                        b'}' | b']' => return None,
                        _ => {}
                    }
                }
                index += 1;
            }
            None
        }
        _ => {
            let mut index = start;
            while let Some(byte) = bytes.get(index) {
                if matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                index += 1;
            }
            (index > start).then_some(index)
        }
    }
}

fn json_member_indent(content: &str, member_start: usize) -> Option<&str> {
    let line_start = content[..member_start]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let indent = &content[line_start..member_start];
    (!indent.is_empty() || line_start > 0)
        .then_some(indent)
        .filter(|indent| indent.bytes().all(|byte| matches!(byte, b' ' | b'\t')))
}

fn infer_indent_step(content: &str) -> &'static str {
    if content.contains('\t') { "\t" } else { "  " }
}

fn format_json_value(
    value: &Value,
    pretty: bool,
    indent: &str,
    newline: &str,
) -> Result<String, ConfigError> {
    let serialized = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|error| ConfigError::ConfigFile(error.to_string()))?;
    if !pretty || !serialized.contains('\n') {
        return Ok(serialized);
    }
    let mut lines = serialized.split('\n');
    let mut formatted = lines.next().unwrap_or_default().to_owned();
    for line in lines {
        formatted.push_str(newline);
        formatted.push_str(indent);
        formatted.push_str(line);
    }
    Ok(formatted)
}

/// 配置 `mcp_servers` 条目：JSON 对象 name/command/args（args 可省略）。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct McpServerEntry {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default = "default_mcp_enabled")]
    enabled: bool,
    #[serde(default = "default_mcp_timeout_secs")]
    timeout_secs: u64,
}

fn default_mcp_enabled() -> bool {
    true
}

fn default_mcp_timeout_secs() -> u64 {
    30
}

fn parse_mcp_servers(
    raw: &str,
) -> Result<(Vec<McpServerConfig>, HashMap<String, bool>), ConfigError> {
    let entries: Vec<McpServerEntry> =
        serde_json::from_str(raw).map_err(|_| ConfigError::InvalidMcpServers)?;
    let mut servers = Vec::with_capacity(entries.len());
    let mut enabled = HashMap::with_capacity(entries.len());
    for entry in entries {
        // 名字含 '.' 会破坏 mcp.<server>.<tool> 两段解析，配置期直接拒。
        if entry.name.is_empty() || entry.name.contains('.') {
            return Err(ConfigError::InvalidMcpServers);
        }
        if enabled.insert(entry.name.clone(), entry.enabled).is_some() {
            return Err(ConfigError::InvalidMcpServers);
        }
        servers.push(
            McpServerConfig::new(entry.name, entry.command, entry.args)
                .with_timeout_secs(entry.timeout_secs),
        );
    }
    Ok((servers, enabled))
}

/// `connect_mcp_servers` 结果：成功注册的桥 + 逐服务器失败（警告用）。
#[derive(Debug, Default)]
pub struct McpConnectOutcome {
    pub tools: Vec<McpBridge>,
    /// 连接成功且完成工具枚举的服务器名（含零工具服务器）。
    pub servers: Vec<String>,
    pub failures: Vec<McpConnectFailure>,
}

pub(crate) struct McpRuntimeConnectionSet {
    pub outcome: McpConnectOutcome,
    pub connections: Vec<dilu_mcp::McpServerConnection>,
}

/// Provider 协议适配器静态注册表项（B4 单源）：新增协议只改这一行表。
struct ProviderSpec {
    /// 协议适配器配置名（兼容旧 `protocol` 值）。
    name: &'static str,
    id: ProviderId,
    /// 默认凭据环境变量；compatible 允许缺省。
    credential_env: Option<&'static str>,
    /// 插件注册名（provider_plugin_id）。
    plugin_id: &'static str,
}

impl ProviderSpec {
    fn by_name(name: &str) -> Option<&'static Self> {
        PROVIDERS.iter().find(|spec| spec.name == name)
    }

    fn by_id(id: ProviderId) -> Option<&'static Self> {
        PROVIDERS.iter().find(|spec| spec.id == id)
    }
}

const ANTHROPIC_SPEC: ProviderSpec = ProviderSpec {
    name: "anthropic",
    id: ProviderId::Anthropic,
    credential_env: Some("ANTHROPIC_API_KEY"),
    plugin_id: "provider.anthropic",
};

const OPENAI_CHAT_SPEC: ProviderSpec = ProviderSpec {
    name: "openai-chat",
    id: ProviderId::OpenAiChat,
    credential_env: Some("OPENAI_API_KEY"),
    plugin_id: "provider.openai_chat",
};

const OPENAI_RESPONSES_SPEC: ProviderSpec = ProviderSpec {
    name: "openai-responses",
    id: ProviderId::OpenAiResponses,
    credential_env: Some("OPENAI_API_KEY"),
    plugin_id: "provider.openai_responses",
};

const GEMINI_SPEC: ProviderSpec = ProviderSpec {
    name: "gemini",
    id: ProviderId::Gemini,
    credential_env: Some("GEMINI_API_KEY"),
    plugin_id: "provider.gemini",
};

const OPENAI_COMPATIBLE_SPEC: ProviderSpec = ProviderSpec {
    name: "openai-compatible",
    id: ProviderId::OpenAiCompatible,
    credential_env: Some("OPENAI_API_KEY"),
    plugin_id: "provider.openai_compatible",
};

const DEEPSEEK_SPEC: ProviderSpec = ProviderSpec {
    name: "deepseek",
    id: ProviderId::DeepSeek,
    credential_env: Some("DEEPSEEK_API_KEY"),
    plugin_id: "provider.deepseek",
};

/// 表序即历史 match 序（unknown 名错误面与遍历顺序无关，保持可读对齐）。
const PROVIDERS: &[ProviderSpec] = &[
    ANTHROPIC_SPEC,
    OPENAI_CHAT_SPEC,
    OPENAI_RESPONSES_SPEC,
    GEMINI_SPEC,
    OPENAI_COMPATIBLE_SPEC,
    DEEPSEEK_SPEC,
];

fn resolve_provider(
    values: &HashMap<String, String>,
    prefix: &str,
) -> Result<ResolvedProvider, ConfigError> {
    let vendor_key = format!("{prefix}vendor");
    let protocol_key = format!("{prefix}protocol");
    let base_url_key = format!("{prefix}base_url");
    let credential_key = format!("{prefix}credential_env");
    let vendor = non_empty(values, &vendor_key).map(|value| value.to_ascii_lowercase());
    let protocol = non_empty(values, &protocol_key).map(|value| value.to_ascii_lowercase());
    let base_url = non_empty(values, &base_url_key).map(str::to_owned);
    if vendor.is_none() && protocol.is_none() {
        return Err(ConfigError::MissingProvider);
    }
    let id = match (vendor.as_deref(), protocol.as_deref()) {
        (
            Some("anthropic"),
            None | Some("anthropic" | "anthropic-messages" | "anthropic_messages"),
        ) => ProviderId::Anthropic,
        (Some("openai"), None | Some("openai-chat" | "openai_chat")) => ProviderId::OpenAiChat,
        (Some("openai"), Some("openai-responses" | "openai_responses")) => {
            ProviderId::OpenAiResponses
        }
        (Some("gemini" | "google"), None | Some("gemini")) => ProviderId::Gemini,
        (Some("deepseek"), None | Some("openai-chat" | "openai_chat" | "deepseek")) => {
            ProviderId::DeepSeek
        }
        (
            Some("custom" | "openai-compatible" | "openai_compatible"),
            None | Some("openai-chat" | "openai_chat" | "openai-compatible" | "openai_compatible"),
        ) => ProviderId::OpenAiCompatible,
        (Some(_), _) => return Err(ConfigError::UnknownProvider),
        (None, Some("anthropic" | "anthropic-messages" | "anthropic_messages")) => {
            ProviderId::Anthropic
        }
        (None, Some("openai-chat" | "openai_chat")) => ProviderId::OpenAiChat,
        (None, Some("openai-responses" | "openai_responses")) => ProviderId::OpenAiResponses,
        (None, Some("gemini")) => ProviderId::Gemini,
        (None, Some("deepseek")) => ProviderId::DeepSeek,
        (None, Some("openai-compatible" | "openai_compatible")) => ProviderId::OpenAiCompatible,
        (None, Some(_)) => return Err(ConfigError::UnknownProvider),
        (None, None) => return Err(ConfigError::MissingProvider),
    };
    let endpoint = match id {
        ProviderId::OpenAiChat | ProviderId::DeepSeek => base_url.as_deref().map(|base| {
            let trimmed = base.trim_end_matches('/');
            if trimmed.ends_with("/chat/completions") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/chat/completions")
            }
        }),
        ProviderId::Gemini
        | ProviderId::OpenAiCompatible
        | ProviderId::Anthropic
        | ProviderId::OpenAiResponses => base_url,
    };
    if id == ProviderId::OpenAiCompatible && endpoint.is_none() {
        return Err(ConfigError::MissingCompatibleEndpoint);
    }
    let spec = ProviderSpec::by_id(id).ok_or(ConfigError::UnknownProvider)?;
    let credential_env = non_empty(values, &credential_key)
        .map(str::to_owned)
        .or_else(|| spec.credential_env.map(str::to_owned))
        .unwrap_or_else(|| "OPENAI_API_KEY".to_owned());
    Ok(ResolvedProvider {
        id,
        endpoint,
        credential_env,
        credential_optional: id == ProviderId::OpenAiCompatible,
    })
}

fn build_provider_instance(target: &ProviderTarget) -> Result<Arc<dyn Provider>, ProviderError> {
    match target.id {
        ProviderId::Anthropic => {
            let key = required_key(target.api_key.as_deref())?;
            match target.endpoint.as_deref() {
                Some(endpoint) => Ok(Arc::new(AnthropicProvider::with_endpoint(endpoint, key)?)),
                None => Ok(Arc::new(AnthropicProvider::new(key)?)),
            }
        }
        ProviderId::OpenAiChat => {
            let key = required_key(target.api_key.as_deref())?;
            match target.endpoint.as_deref() {
                Some(endpoint) => Ok(Arc::new(OpenAiChatProvider::with_endpoint(endpoint, key)?)),
                None => Ok(Arc::new(OpenAiChatProvider::new(key)?)),
            }
        }
        ProviderId::OpenAiResponses => {
            let key = required_key(target.api_key.as_deref())?;
            match target.endpoint.as_deref() {
                Some(endpoint) => Ok(Arc::new(OpenAiResponsesProvider::with_endpoint(
                    endpoint, key,
                )?)),
                None => Ok(Arc::new(OpenAiResponsesProvider::new(key)?)),
            }
        }
        ProviderId::Gemini => {
            let key = required_key(target.api_key.as_deref())?;
            match target.endpoint.as_deref() {
                Some(base_url) => Ok(Arc::new(GeminiProvider::with_base_url(base_url, key)?)),
                None => Ok(Arc::new(GeminiProvider::new(key)?)),
            }
        }
        ProviderId::OpenAiCompatible => Ok(Arc::new(OpenAiCompatibleProvider::new(
            target.endpoint.as_deref().unwrap_or_default(),
            target.api_key.as_deref(),
        )?)),
        ProviderId::DeepSeek => {
            let key = required_key(target.api_key.as_deref())?;
            match target.endpoint.as_deref() {
                Some(endpoint) => Ok(Arc::new(DeepSeekProvider::with_endpoint(endpoint, key)?)),
                None => Ok(Arc::new(DeepSeekProvider::new(key)?)),
            }
        }
    }
}

fn parse_bool_opt(
    values: &HashMap<String, String>,
    key: &str,
    default: bool,
) -> Result<bool, ConfigError> {
    match non_empty(values, key)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None => Ok(default),
        Some("true" | "on" | "1") => Ok(true),
        Some("false" | "off" | "0") => Ok(false),
        Some(_) => Err(ConfigError::InvalidConfig(match key {
            "context_tools" => "context_tools must be a boolean",
            "code_mode" => "code_mode must be a boolean",
            "sandbox" => "sandbox must be a boolean",
            "compat_claude" => "compat_claude must be a boolean",
            _ => "invalid boolean setting",
        })),
    }
}

fn parse_tui_language(raw: Option<&str>) -> Result<Option<String>, ConfigError> {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        None | Some("auto") => Ok(None),
        Some("zh" | "en") => Ok(raw.map(|value| value.to_ascii_lowercase())),
        Some(_) => Err(ConfigError::InvalidConfig(
            "tui.language must be auto, zh, or en",
        )),
    }
}

fn parse_tui_status_mode(raw: Option<&str>) -> Result<Option<String>, ConfigError> {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        None => Ok(None),
        Some(value @ ("full" | "compact" | "minimal")) => Ok(Some(value.to_owned())),
        Some(_) => Err(ConfigError::InvalidConfig(
            "tui.status_mode must be full, compact, or minimal",
        )),
    }
}

fn override_provider_id(name: &str) -> Option<ProviderId> {
    let normalized = name.to_ascii_lowercase();
    if let Some(spec) = ProviderSpec::by_name(&normalized) {
        return Some(spec.id);
    }
    match normalized.as_str() {
        "anthropic-messages" => Some(ProviderId::Anthropic),
        "openai" => Some(ProviderId::OpenAiChat),
        "google" => Some(ProviderId::Gemini),
        "custom" => Some(ProviderId::OpenAiCompatible),
        _ => None,
    }
}

fn parse_model_overrides(
    raw: &str,
) -> Result<Vec<(ProviderId, String, dilu_core::ModelMetadataOverride)>, ConfigError> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let value: Value = serde_json::from_str(raw).map_err(|_| ConfigError::InvalidModelOverrides)?;
    let object = value
        .as_object()
        .ok_or(ConfigError::InvalidModelOverrides)?;
    let mut overrides = Vec::with_capacity(object.len());
    for (key, entry) in object {
        let (provider_name, model) = key
            .split_once('/')
            .ok_or(ConfigError::InvalidModelOverrides)?;
        if model.trim().is_empty() {
            return Err(ConfigError::InvalidModelOverrides);
        }
        let provider_id =
            override_provider_id(provider_name).ok_or(ConfigError::InvalidModelOverrides)?;
        let fields = entry
            .as_object()
            .ok_or(ConfigError::InvalidModelOverrides)?;
        let mut metadata_override = dilu_core::ModelMetadataOverride::default();
        for (field, value) in fields {
            match field.as_str() {
                "image_input" => {
                    metadata_override.image_input =
                        Some(value.as_bool().ok_or(ConfigError::InvalidModelOverrides)?);
                }
                "context_window" => {
                    let window = value.as_u64().ok_or(ConfigError::InvalidModelOverrides)?;
                    if window == 0 || window > u64::from(u32::MAX) {
                        return Err(ConfigError::InvalidModelOverrides);
                    }
                    metadata_override.context_window = Some(window as u32);
                }
                _ => return Err(ConfigError::InvalidModelOverrides),
            }
        }
        overrides.push((provider_id, model.to_owned(), metadata_override));
    }
    Ok(overrides)
}

fn default_config_path(environment: &HashMap<String, String>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        return environment
            .get("HOME")
            .filter(|value| !value.trim().is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("dilu")
                    .join("config.json")
            });
    }
    if cfg!(target_os = "windows") {
        return environment
            .get("APPDATA")
            .filter(|value| !value.trim().is_empty())
            .map(|appdata| PathBuf::from(appdata).join("dilu").join("config.json"));
    }
    if let Some(xdg) = environment
        .get("XDG_CONFIG_HOME")
        .filter(|value| !value.trim().is_empty())
    {
        return Some(PathBuf::from(xdg).join("dilu").join("config.json"));
    }
    environment
        .get("HOME")
        .filter(|value| !value.trim().is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".config")
                .join("dilu")
                .join("config.json")
        })
}

/// 配置值只来自 JSON 文件；环境映射仅补充凭据与 shell 白名单，
/// 避免同名普通环境变量意外覆盖配置文件字段。
fn merge_environment_for_config(
    mut values: HashMap<String, String>,
    environment: &HashMap<String, String>,
) -> HashMap<String, String> {
    let configured_credentials: Vec<String> = ["credential_env", "review_credential_env"]
        .iter()
        .filter_map(|key| values.get(*key).cloned())
        .collect();
    for (name, value) in environment {
        let allowlisted = dilu_core::hooks::SHELL_ENV_ALLOWLIST
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(name));
        let credential = name.ends_with("_API_KEY")
            || configured_credentials
                .iter()
                .any(|configured| configured.eq_ignore_ascii_case(name));
        if allowlisted || credential {
            values.insert(name.clone(), value.clone());
        }
    }
    values
}

fn flatten_file_config(json: &Value) -> Result<HashMap<String, String>, ConfigError> {
    let object = json
        .as_object()
        .ok_or_else(|| ConfigError::ConfigFile("config root must be a JSON object".to_owned()))?;
    let mut values = HashMap::new();
    let scalar_keys = [
        "vendor",
        "protocol",
        "base_url",
        "credential_env",
        "model",
        "permission_tier",
        "session_file",
        "context_token_limit",
        "context_tools",
        "code_mode",
        "lsp_server",
        "sandbox",
        "egress_allow",
        "compat_claude",
        "summary_executor",
        "subagent_prompts_dir",
        "approval_mode",
        "approval_timeout_secs",
        "user_question_wait_mode",
        "user_question_timeout_secs",
        "compression_effective_window_ratio",
        "compression_min_fold_tokens",
        "compression_protect_recent_turns",
        "guard_trigger_ratio",
        "guard_target_ratio",
        "review_vendor",
        "review_protocol",
        "review_base_url",
        "review_credential_env",
        "review_model",
        "tui_language",
        "tui_status_mode",
    ];
    for (key, value) in object {
        match key.as_str() {
            key if scalar_keys.contains(&key) => {
                insert_config_scalar(&mut values, key, value)?;
            }
            "mcp_servers" => {
                if !value.is_array() {
                    return Err(ConfigError::InvalidMcpServers);
                }
                values.insert(
                    "mcp_servers".to_owned(),
                    serde_json::to_string(value).map_err(|_| ConfigError::InvalidMcpServers)?,
                );
            }
            "models" => {
                if !value.is_object() {
                    return Err(ConfigError::InvalidModelOverrides);
                }
                values.insert(
                    "models".to_owned(),
                    serde_json::to_string(value).map_err(|_| ConfigError::InvalidModelOverrides)?,
                );
            }
            "approval" => flatten_config_section(
                value,
                &[
                    ("mode", "approval_mode"),
                    ("timeout_secs", "approval_timeout_secs"),
                ],
                &mut values,
            )?,
            "user_question" => flatten_config_section(
                value,
                &[
                    ("wait_mode", "user_question_wait_mode"),
                    ("timeout_secs", "user_question_timeout_secs"),
                ],
                &mut values,
            )?,
            "compression" => flatten_config_section(
                value,
                &[
                    (
                        "effective_window_ratio",
                        "compression_effective_window_ratio",
                    ),
                    ("min_fold_tokens", "compression_min_fold_tokens"),
                    ("protect_recent_turns", "compression_protect_recent_turns"),
                ],
                &mut values,
            )?,
            "guard" => flatten_config_section(
                value,
                &[
                    ("trigger_ratio", "guard_trigger_ratio"),
                    ("target_ratio", "guard_target_ratio"),
                ],
                &mut values,
            )?,
            "review" => flatten_config_section(
                value,
                &[
                    ("vendor", "review_vendor"),
                    ("protocol", "review_protocol"),
                    ("base_url", "review_base_url"),
                    ("model", "review_model"),
                    ("credential_env", "review_credential_env"),
                ],
                &mut values,
            )?,
            "tui" => flatten_config_section(
                value,
                &[
                    ("language", "tui_language"),
                    ("status_mode", "tui_status_mode"),
                ],
                &mut values,
            )?,
            other => {
                return Err(ConfigError::ConfigFile(format!(
                    "unknown config field: {other}"
                )));
            }
        }
    }
    Ok(values)
}

fn flatten_config_section(
    value: &Value,
    mapping: &[(&str, &str)],
    values: &mut HashMap<String, String>,
) -> Result<(), ConfigError> {
    let object = value.as_object().ok_or_else(|| {
        ConfigError::ConfigFile("config section must be a JSON object".to_owned())
    })?;
    for (key, value) in object {
        let Some((_, target)) = mapping.iter().find(|(source, _)| source == key) else {
            return Err(ConfigError::ConfigFile(format!(
                "unknown config section field: {key}"
            )));
        };
        insert_config_scalar(values, target, value)?;
    }
    Ok(())
}

fn insert_config_scalar(
    values: &mut HashMap<String, String>,
    key: &str,
    value: &Value,
) -> Result<(), ConfigError> {
    match value {
        Value::Null => Ok(()),
        Value::String(text) => {
            values.insert(key.to_owned(), text.clone());
            Ok(())
        }
        Value::Bool(flag) => {
            values.insert(key.to_owned(), flag.to_string());
            Ok(())
        }
        Value::Number(number) => {
            values.insert(key.to_owned(), number.to_string());
            Ok(())
        }
        _ => Err(ConfigError::ConfigFile(format!(
            "config field {key} must be a scalar"
        ))),
    }
}

#[derive(Debug)]
pub struct McpConnectFailure {
    pub server: String,
    /// 类型化错误文本（只含类别与服务器名，无命令参数，mcp-client D3）。
    pub message: String,
}

fn approved_shell_environment(variables: &HashMap<String, String>) -> Vec<(OsString, OsString)> {
    // 白名单单源在 dilu-core（SHELL_ENV_ALLOWLIST），bash 与 hooks 同单（secret-path-hygiene）。
    dilu_core::hooks::shell_environment_from(
        variables
            .iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    )
    .into_iter()
    .map(|(name, value)| (OsString::from(name), OsString::from(value)))
    .collect()
}

/// 经济闸门参数解析（auto-compression-economics D7）：三个 env 各自可选；
/// 出现即必须合法（(0,1] 比例、正整数），否则拒绝启动。
fn parse_compression_gate(
    variables: &HashMap<String, String>,
) -> Result<FoldGateConfig, ConfigError> {
    let mut config = FoldGateConfig::default();
    if let Some(raw) = non_empty(variables, "compression_effective_window_ratio") {
        let ratio = raw
            .trim()
            .parse::<f32>()
            .map_err(|_| ConfigError::InvalidCompressionGateConfig)?;
        if !(ratio > 0.0 && ratio <= 1.0) {
            return Err(ConfigError::InvalidCompressionGateConfig);
        }
        config.effective_window_ratio = ratio;
    }
    if let Some(raw) = non_empty(variables, "compression_min_fold_tokens") {
        let tokens = raw
            .trim()
            .parse::<u32>()
            .map_err(|_| ConfigError::InvalidCompressionGateConfig)?;
        if tokens == 0 {
            return Err(ConfigError::InvalidCompressionGateConfig);
        }
        config.min_fold_tokens = tokens;
    }
    if let Some(raw) = non_empty(variables, "compression_protect_recent_turns") {
        let turns = raw
            .trim()
            .parse::<usize>()
            .map_err(|_| ConfigError::InvalidCompressionGateConfig)?;
        config.protect_recent_turns = turns;
    }
    Ok(config)
}

fn non_empty<'a>(variables: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    variables
        .get(name)
        .map(String::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// 守护层参数解析（context-guard-tier spec：Guard tier configuration
/// rejects invalid ratios）：两个 env 各自可选；出现即必须合法——
/// (0,1) 比例且目标线严格小于触发线，否则拒绝启动。
fn parse_guard_tier(variables: &HashMap<String, String>) -> Result<GuardTierConfig, ConfigError> {
    let mut config = GuardTierConfig::default();
    if let Some(raw) = non_empty(variables, "guard_trigger_ratio") {
        let ratio = raw
            .trim()
            .parse::<f32>()
            .map_err(|_| ConfigError::InvalidGuardTierConfig)?;
        if !(ratio > 0.0 && ratio < 1.0) {
            return Err(ConfigError::InvalidGuardTierConfig);
        }
        config.guard_trigger_ratio = ratio;
    }
    if let Some(raw) = non_empty(variables, "guard_target_ratio") {
        let ratio = raw
            .trim()
            .parse::<f32>()
            .map_err(|_| ConfigError::InvalidGuardTierConfig)?;
        if !(ratio > 0.0 && ratio < 1.0) {
            return Err(ConfigError::InvalidGuardTierConfig);
        }
        config.guard_target_ratio = ratio;
    }
    if config.guard_target_ratio >= config.guard_trigger_ratio {
        return Err(ConfigError::InvalidGuardTierConfig);
    }
    Ok(config)
}

fn required_key(api_key: Option<&str>) -> Result<&str, ProviderError> {
    api_key.ok_or_else(|| ProviderError::new(dilu_core::ProviderErrorKind::MissingCredential, None))
}

#[cfg(test)]
mod tests {
    #![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use dilu_core::ProviderErrorKind;
    use dilu_core::ProviderId;
    use dilu_core::tools::PermissionTier;
    use dilu_mcp::McpServerConfig;

    use super::{ConfigError, RuntimeConfig};

    static NEXT_CONFIG_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_workspace() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dilu-config-test-{}-{}",
            std::process::id(),
            NEXT_CONFIG_TEST_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)
            .map(|_| dir)
            .unwrap_or_else(|_| std::env::temp_dir())
    }

    fn temp_config_dir() -> std::io::Result<PathBuf> {
        let dir = std::env::temp_dir().join(format!(
            "dilu-mcp-config-test-{}-{}",
            std::process::id(),
            NEXT_CONFIG_TEST_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    static NEXT_SESSION_TEST: AtomicU64 = AtomicU64::new(0);

    /// 摘要执行器三态（summary-executor-pluggable，评审 P1-1 补测）：
    /// 缺省+key → provider 执行器；缺 key → 降级 local + 警告；非法值报错。
    #[test]
    fn summary_executor_registry_states() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = temp_workspace();
        // from_env_map_opt：缺 key 不报错（置 None），降级路径才能走到。
        let opt = |entries: &[(&str, &str)]| -> Result<RuntimeConfig, ConfigError> {
            RuntimeConfig::from_config_values(&env(entries), true)
        };
        // 1) 缺省 + key：注册 provider 摘要执行器。
        let config = opt(&[
            ("DILU_PROVIDER", "gemini"),
            ("DILU_MODEL", "gemini-test"),
            ("GEMINI_API_KEY", "k"),
        ])?;
        assert_eq!(
            config.summary_executor(),
            super::SummaryExecutorChoice::Provider
        );
        let (registry, warnings) = config.build_registry_with_warnings(&workspace)?;
        assert!(warnings.is_empty());
        assert!(registry.get("summary.provider").is_some());
        assert!(registry.get("summary.local").is_none());

        // 2) 缺 key：注册 local + 降级警告（fail-open 到本地摘要，不阻断启动）。
        let config = opt(&[("DILU_PROVIDER", "gemini"), ("DILU_MODEL", "gemini-test")])?;
        let (registry, warnings) = config.build_registry_with_warnings(&workspace)?;
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("local extractive summarizer"),
            "{warnings:?}"
        );
        assert!(registry.get("summary.local").is_some());
        assert!(registry.get("summary.provider").is_none());

        // 3) 显式 local：无警告。
        let config = opt(&[
            ("DILU_PROVIDER", "gemini"),
            ("DILU_MODEL", "gemini-test"),
            ("GEMINI_API_KEY", "k"),
            ("DILU_SUMMARY_EXECUTOR", "local"),
        ])?;
        assert_eq!(
            config.summary_executor(),
            super::SummaryExecutorChoice::Local
        );
        let (registry, warnings) = config.build_registry_with_warnings(&workspace)?;
        assert!(warnings.is_empty());
        assert!(registry.get("summary.local").is_some());
        assert!(registry.get("summary.provider").is_none());

        // 4) 非法值：报错停启（fail closed）；非法值在凭据解析前即报。
        let error = match RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "gemini"),
                ("DILU_MODEL", "gemini-test"),
                ("DILU_SUMMARY_EXECUTOR", "wat"),
            ]),
            true,
        ) {
            Err(error) => error,
            Ok(_) => return Err("invalid executor must error".into()),
        };
        assert!(matches!(error, ConfigError::InvalidSummaryExecutor));
        Ok(())
    }

    fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
        // 测试沿用历史 DILU_* 名称，翻译成配置文件字段；凭据变量原样保留。
        fn config_key(key: &str) -> Option<&'static str> {
            Some(match key {
                "DILU_PROVIDER" => "protocol",
                "DILU_MODEL" => "model",
                "DILU_PERMISSION_TIER" => "permission_tier",
                "DILU_SESSION_FILE" => "session_file",
                "DILU_CONTEXT_TOKEN_LIMIT" => "context_token_limit",
                "DILU_CONTEXT_TOOLS" => "context_tools",
                "DILU_CODE_MODE" => "code_mode",
                "DILU_OPENAI_COMPATIBLE_BASE_URL" => "base_url",
                "DILU_LSP_SERVER" => "lsp_server",
                "DILU_SANDBOX" => "sandbox",
                "DILU_EGRESS_ALLOW" => "egress_allow",
                "DILU_MCP_SERVERS" => "mcp_servers",
                "DILU_APPROVAL_MODE" => "approval_mode",
                "DILU_APPROVAL_TIMEOUT_SECS" => "approval_timeout_secs",
                "DILU_USER_QUESTION_WAIT_MODE" => "user_question_wait_mode",
                "DILU_USER_QUESTION_TIMEOUT_SECS" => "user_question_timeout_secs",
                "DILU_REVIEW_PROVIDER" => "review_protocol",
                "DILU_REVIEW_MODEL" => "review_model",
                "DILU_SUMMARY_EXECUTOR" => "summary_executor",
                "DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO" => "compression_effective_window_ratio",
                "DILU_COMPRESSION_MIN_FOLD_TOKENS" => "compression_min_fold_tokens",
                "DILU_COMPRESSION_PROTECT_RECENT_TURNS" => "compression_protect_recent_turns",
                "DILU_GUARD_TRIGGER_RATIO" => "guard_trigger_ratio",
                "DILU_GUARD_TARGET_RATIO" => "guard_target_ratio",
                "DILU_MODEL_IMAGE_INPUT" => return None,
                _ => return None,
            })
        }
        let mut variables = HashMap::from([(String::from("protocol"), String::from("gemini"))]);
        for (key, value) in entries {
            if let Some(mapped) = config_key(key) {
                variables.insert(mapped.to_owned(), (*value).to_owned());
            } else if !key.starts_with("DILU_") {
                variables.insert((*key).to_owned(), (*value).to_owned());
            }
        }
        variables
    }

    fn load_mcp_test_config(path: &Path) -> Result<RuntimeConfig, Box<dyn std::error::Error>> {
        std::fs::write(
            path,
            r#"{"vendor":"gemini","model":"gemini-test","tui":{"language":"zh","status_mode":"compact"},"mcp_servers":[]}"#,
        )?;
        Ok(RuntimeConfig::load_from_path(path, &HashMap::new(), true)?)
    }

    fn test_mcp_server() -> McpServerConfig {
        McpServerConfig::new("local-search", "mcp-search", vec!["--stdio".to_owned()])
    }

    #[test]
    fn requires_explicit_provider_and_keeps_gemini_model_default()
    -> Result<(), Box<dyn std::error::Error>> {
        for variables in [
            HashMap::new(),
            HashMap::from([(String::from("GEMINI_API_KEY"), String::from("test-key"))]),
            HashMap::from([(String::from("protocol"), String::from("  "))]),
        ] {
            let error = RuntimeConfig::from_config_values(&variables, false)
                .err()
                .ok_or_else(|| std::io::Error::other("provider selection was inferred"))?;
            assert!(matches!(error, ConfigError::MissingProvider));
            assert!(error.to_string().contains("provider vendor or protocol"));
        }

        let config = RuntimeConfig::from_config_values(
            &env(&[("DILU_PROVIDER", "gemini"), ("GEMINI_API_KEY", "test-key")]),
            false,
        )?;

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
        let off = RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "k")]), false)?;
        assert_eq!(off.lsp_server_path(), None);

        let on = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "k"),
                ("DILU_LSP_SERVER", "/opt/homebrew/bin/rust-analyzer"),
            ]),
            false,
        )?;
        assert_eq!(
            on.lsp_server_path(),
            Some("/opt/homebrew/bin/rust-analyzer")
        );

        let blank = RuntimeConfig::from_config_values(
            &env(&[("GEMINI_API_KEY", "k"), ("DILU_LSP_SERVER", "   ")]),
            false,
        )?;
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
            let config = RuntimeConfig::from_config_values(
                &env(&[
                    ("DILU_PROVIDER", provider),
                    ("DILU_MODEL", "chosen-model"),
                    ("DILU_PERMISSION_TIER", "workspace-write"),
                    (credential_name, "test-key"),
                ]),
                false,
            )?;
            assert_eq!(config.provider_id(), provider_id);
            assert_eq!(config.model(), "chosen-model");
            assert_eq!(config.permission_tier(), PermissionTier::WorkspaceWrite);
        }

        let local = RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "openai-compatible"),
                ("DILU_MODEL", "local-model"),
                (
                    "DILU_OPENAI_COMPATIBLE_BASE_URL",
                    "http://127.0.0.1:8080/v1",
                ),
                ("DILU_PERMISSION_TIER", "command-execution"),
            ]),
            false,
        )?;
        assert_eq!(local.provider_id(), ProviderId::OpenAiCompatible);
        assert_eq!(local.model(), "local-model");
        assert_eq!(local.permission_tier(), PermissionTier::CommandExecution);
        Ok(())
    }

    #[test]
    fn rejects_missing_credentials_and_unknown_permission_tiers() {
        let missing = RuntimeConfig::from_config_values(&env(&[]), false);
        assert!(matches!(
            missing,
            Err(ConfigError::MissingCredential(name)) if name == "GEMINI_API_KEY"
        ));

        let invalid = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_PERMISSION_TIER", "unrestricted"),
            ]),
            false,
        );
        assert!(matches!(invalid, Err(ConfigError::InvalidPermissionTier)));

        let unknown =
            RuntimeConfig::from_config_values(&env(&[("DILU_PROVIDER", "unknown")]), false);
        assert!(matches!(unknown, Err(ConfigError::UnknownProvider)));
    }

    #[test]
    fn mcp_servers_parse_and_register_with_degraded_warning()
    -> Result<(), Box<dyn std::error::Error>> {
        let unset =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;
        assert!(unset.mcp_servers().is_empty());

        let invalid = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_MCP_SERVERS", "not-json"),
            ]),
            false,
        );
        assert!(matches!(invalid, Err(ConfigError::InvalidMcpServers)));

        let bad_shape = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_MCP_SERVERS", r#"[{"name":"echo"}]"#),
            ]),
            false,
        );
        assert!(matches!(bad_shape, Err(ConfigError::InvalidMcpServers)));

        let dot_name = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_MCP_SERVERS", r#"[{"name":"a.b","command":"cat"}]"#),
            ]),
            false,
        );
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
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_MCP_SERVERS", &payload),
            ]),
            false,
        )?;
        assert_eq!(config.mcp_servers().len(), 2);
        assert_eq!(config.mcp_servers()[0].name, "echo");
        assert!(config.mcp_server_enabled("echo"));

        let outcome = config.connect_mcp_servers();
        assert_eq!(outcome.tools.len(), 2); // echo_word + fail_echo
        assert_eq!(outcome.servers, vec!["echo".to_string()]);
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

    #[test]
    fn mcp_install_updates_active_config_and_preserves_unrelated_fields()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = temp_config_dir()?;
        let active_config = directory.join("config.json");
        std::fs::write(
            &active_config,
            "{\n  \"vendor\" : \"gemini\",\n  \"model\":\"gemini-test\",\n  \"tui\" : {\"language\":\"zh\", \"status_mode\" : \"compact\"},\n  \"mcp_servers\" : []\n}\n",
        )?;
        let mut config = RuntimeConfig::load_from_path(&active_config, &HashMap::new(), true)?;

        config.install_mcp_server(test_mcp_server())?;

        let saved_text = std::fs::read_to_string(&active_config)?;
        assert!(saved_text.contains("\"vendor\" : \"gemini\""));
        assert!(
            saved_text.contains("\"tui\" : {\"language\":\"zh\", \"status_mode\" : \"compact\"}")
        );
        let saved: serde_json::Value = serde_json::from_str(&saved_text)?;
        assert_eq!(saved["vendor"], "gemini");
        assert_eq!(saved["model"], "gemini-test");
        assert_eq!(saved["tui"]["language"], "zh");
        assert_eq!(saved["tui"]["status_mode"], "compact");
        assert_eq!(saved["mcp_servers"][0]["name"], "local-search");
        assert_eq!(saved["mcp_servers"][0]["enabled"], false);
        assert!(!directory.join("mcp-servers.json").exists());
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn mcp_install_adds_field_without_reformatting_existing_config()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = temp_config_dir()?;
        let active_config = directory.join("config.json");
        std::fs::write(
            &active_config,
            r#"{"vendor" : "gemini","model":"gemini-test","tui" : {"language":"zh","status_mode" : "compact"}}"#,
        )?;
        let mut config = RuntimeConfig::load_from_path(&active_config, &HashMap::new(), true)?;

        config.install_mcp_server(test_mcp_server())?;

        let saved_text = std::fs::read_to_string(&active_config)?;
        assert!(saved_text.starts_with(
            r#"{"vendor" : "gemini","model":"gemini-test","tui" : {"language":"zh","status_mode" : "compact"}, "mcp_servers": "#
        ));
        let saved: serde_json::Value = serde_json::from_str(&saved_text)?;
        assert_eq!(saved["mcp_servers"][0]["name"], "local-search");
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn mcp_install_creates_missing_active_config_with_only_mcp_servers()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = temp_config_dir()?;
        let active_config = directory.join("config.json");
        let mut config = load_mcp_test_config(&active_config)?;
        std::fs::remove_file(&active_config)?;

        config.install_mcp_server(test_mcp_server())?;

        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&active_config)?)?;
        let root = saved
            .as_object()
            .ok_or_else(|| std::io::Error::other("created config root is not an object"))?;
        assert_eq!(root.len(), 1);
        assert!(root.contains_key("mcp_servers"));
        assert_eq!(saved["mcp_servers"][0]["enabled"], false);
        assert!(!directory.join("mcp-servers.json").exists());
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn mcp_install_never_creates_a_sidecar_file() -> Result<(), Box<dyn std::error::Error>> {
        let directory = temp_config_dir()?;
        let active_config = directory.join("config.json");
        let mut config = load_mcp_test_config(&active_config)?;

        config.install_mcp_server(test_mcp_server())?;

        assert!(active_config.is_file());
        assert!(!directory.join("mcp-servers.json").exists());
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn mcp_install_without_active_config_path_has_no_side_effects()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = temp_config_dir()?;
        let mut config =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;

        let error = config
            .install_mcp_server(test_mcp_server())
            .err()
            .ok_or_else(|| std::io::Error::other("install unexpectedly succeeded"))?;

        assert!(
            error
                .to_string()
                .contains("no persistent config path is available")
        );
        assert!(config.mcp_servers().is_empty());
        assert_eq!(std::fs::read_dir(&directory)?.count(), 0);
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn mcp_install_rejects_symlink_active_config_target() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = temp_config_dir()?;
        let active_config = directory.join("config.json");
        let symlink_config = directory.join("linked-config.json");
        let mut config = load_mcp_test_config(&active_config)?;
        let original = std::fs::read_to_string(&active_config)?;
        std::os::unix::fs::symlink(&active_config, &symlink_config)?;
        config.config_path = Some(symlink_config);

        let error = config
            .install_mcp_server(test_mcp_server())
            .err()
            .ok_or_else(|| std::io::Error::other("install unexpectedly followed symlink"))?;

        assert!(
            error
                .to_string()
                .contains("MCP config target must be a regular file")
        );
        assert_eq!(std::fs::read_to_string(&active_config)?, original);
        assert!(config.mcp_servers().is_empty());
        assert!(!directory.join("mcp-servers.json").exists());
        std::fs::remove_dir_all(directory)?;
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
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "deepseek"),
                ("DEEPSEEK_API_KEY", "provider-secret"),
            ]),
            false,
        )?;

        assert_eq!(config.provider_id(), ProviderId::DeepSeek);
        assert_eq!(config.provider_plugin_id(), "provider.deepseek");
        assert_eq!(config.model(), "deepseek-flash");

        let with_model = RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "deepseek"),
                ("DILU_MODEL", "deepseek-flash"),
                ("DEEPSEEK_API_KEY", "provider-secret"),
            ]),
            false,
        )?;
        assert_eq!(with_model.model(), "deepseek-flash");

        let workspace = temp_workspace();
        let registry = config.build_registry(&workspace)?;
        assert!(registry.provider("provider.deepseek").is_some());

        let missing = RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "deepseek"),
                ("DILU_MODEL", "deepseek-chat"),
            ]),
            false,
        );
        assert!(matches!(
            missing,
            Err(ConfigError::MissingCredential(name)) if name == "DEEPSEEK_API_KEY"
        ));
        Ok(())
    }

    #[test]
    fn compression_gate_config_parses_with_defaults_and_rejects_invalid()
    -> Result<(), Box<dyn std::error::Error>> {
        // 缺省：0.6 / 50000 / 2（design D7）。
        let unset =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;
        let gate = unset.compression_gate();
        assert!((gate.effective_window_ratio - 0.6).abs() < f32::EPSILON);
        assert_eq!(gate.min_fold_tokens, 50_000);
        assert_eq!(gate.protect_recent_turns, 2);

        // 合法显式值全部生效（含空白修剪）。
        let configured = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO", " 0.75 "),
                ("DILU_COMPRESSION_MIN_FOLD_TOKENS", "8000"),
                ("DILU_COMPRESSION_PROTECT_RECENT_TURNS", "4"),
            ]),
            false,
        )?;
        let gate = configured.compression_gate();
        assert!((gate.effective_window_ratio - 0.75).abs() < f32::EPSILON);
        assert_eq!(gate.min_fold_tokens, 8_000);
        assert_eq!(gate.protect_recent_turns, 4);

        // 非法值拒绝启动（与 summary_executor 同纪律）。
        let bad_ratio = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO", "1.5"),
            ]),
            false,
        );
        assert!(matches!(
            bad_ratio,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let zero_ratio = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO", "0"),
            ]),
            false,
        );
        assert!(matches!(
            zero_ratio,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let zero_min_fold = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_COMPRESSION_MIN_FOLD_TOKENS", "0"),
            ]),
            false,
        );
        assert!(matches!(
            zero_min_fold,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let not_a_number = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_COMPRESSION_MIN_FOLD_TOKENS", "many"),
            ]),
            false,
        );
        assert!(matches!(
            not_a_number,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let negative_turns = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_COMPRESSION_PROTECT_RECENT_TURNS", "-1"),
            ]),
            false,
        );
        assert!(matches!(
            negative_turns,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        Ok(())
    }

    #[test]
    fn guard_tier_config_parses_with_defaults_and_rejects_invalid()
    -> Result<(), Box<dyn std::error::Error>> {
        // 缺省：0.9 / 0.8（ADR-0025 D1）。
        let unset =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;
        let guard = unset.guard_tier();
        assert!((guard.guard_trigger_ratio - 0.9).abs() < f32::EPSILON);
        assert!((guard.guard_target_ratio - 0.8).abs() < f32::EPSILON);

        // 合法显式值全部生效（含空白修剪）。
        let configured = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_GUARD_TRIGGER_RATIO", " 0.95 "),
                ("DILU_GUARD_TARGET_RATIO", "0.7"),
            ]),
            false,
        )?;
        let guard = configured.guard_tier();
        assert!((guard.guard_trigger_ratio - 0.95).abs() < f32::EPSILON);
        assert!((guard.guard_target_ratio - 0.7).abs() < f32::EPSILON);

        // 非法值拒绝启动：超出 (0,1)、目标 ≥ 触发、非数字。
        for (name, raw) in [
            ("DILU_GUARD_TRIGGER_RATIO", "1.2"),
            ("DILU_GUARD_TRIGGER_RATIO", "0"),
            ("DILU_GUARD_TRIGGER_RATIO", "many"),
            ("DILU_GUARD_TARGET_RATIO", "1.0"),
            ("DILU_GUARD_TARGET_RATIO", "-0.5"),
            ("DILU_GUARD_TARGET_RATIO", "many"),
        ] {
            let rejected = RuntimeConfig::from_config_values(
                &env(&[("GEMINI_API_KEY", "test-key"), (name, raw)]),
                false,
            );
            assert!(
                matches!(rejected, Err(ConfigError::InvalidGuardTierConfig)),
                "{name}={raw} must be rejected"
            );
        }
        // 目标 ≥ 触发组合拒绝。
        let equal = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_GUARD_TRIGGER_RATIO", "0.8"),
                ("DILU_GUARD_TARGET_RATIO", "0.8"),
            ]),
            false,
        );
        assert!(matches!(equal, Err(ConfigError::InvalidGuardTierConfig)));
        let inverted = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_GUARD_TRIGGER_RATIO", "0.8"),
                ("DILU_GUARD_TARGET_RATIO", "0.9"),
            ]),
            false,
        );
        assert!(matches!(inverted, Err(ConfigError::InvalidGuardTierConfig)));
        Ok(())
    }

    #[test]
    fn context_token_limit_parses_and_validates() -> Result<(), Box<dyn std::error::Error>> {
        let unset =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;
        assert_eq!(unset.context_token_limit(), None);

        let configured = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_CONTEXT_TOKEN_LIMIT", " 40000 "),
            ]),
            false,
        )?;
        assert_eq!(configured.context_token_limit(), Some(40_000));

        let zero = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_CONTEXT_TOKEN_LIMIT", "0"),
            ]),
            false,
        );
        assert!(matches!(zero, Err(ConfigError::InvalidContextTokenLimit)));

        let not_a_number = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_CONTEXT_TOKEN_LIMIT", "many"),
            ]),
            false,
        );
        assert!(matches!(
            not_a_number,
            Err(ConfigError::InvalidContextTokenLimit)
        ));
        Ok(())
    }

    #[test]
    fn requires_a_model_for_non_gemini_providers() {
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "anthropic"),
                ("ANTHROPIC_API_KEY", "test-key"),
            ]),
            false,
        );
        assert!(matches!(config, Err(ConfigError::MissingModel)));
    }

    #[test]
    fn rejects_remote_openai_compatible_endpoints() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("DILU_PROVIDER", "openai-compatible"),
                ("DILU_MODEL", "local-model"),
                (
                    "DILU_OPENAI_COMPATIBLE_BASE_URL",
                    "https://provider.example/v1",
                ),
            ]),
            false,
        )?;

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
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_SESSION_FILE", "sessions/custom.jsonl"),
            ]),
            false,
        )?;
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
                ("GEMINI_API_KEY", "search-secret"),
                ("PATH", "/bin"),
                ("API_TOKEN", "must-not-pass"),
            ]);
            if !matches!(provider, "anthropic" | "openai-responses") {
                variables.insert("base_url".to_owned(), "http://127.0.0.1:8080/v1".to_owned());
            }
            variables.insert(key_name.to_owned(), "provider-secret".to_owned());
            let config = RuntimeConfig::from_config_values(&variables, false)?;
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
            let _journal = crate::session_journal::SessionJournal::open(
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
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "test-key"),
                ("DILU_CONTEXT_TOOLS", "off"),
            ]),
            false,
        )?;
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

        let default_on =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;
        assert!(default_on.context_tools_enabled());
        Ok(())
    }

    // ===== code-mode 接线（code_mode）=====

    #[test]
    fn code_mode_default_on_registers_tool_and_catalog_view()
    -> Result<(), Box<dyn std::error::Error>> {
        let config =
            RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "test-key")]), false)?;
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
        let config = RuntimeConfig::from_config_values(
            &env(&[("GEMINI_API_KEY", "test-key"), ("DILU_CODE_MODE", "off")]),
            false,
        )?;
        assert!(!config.code_mode_enabled());
        let workspace = temp_workspace();
        let registry = config.build_registry(&workspace)?;
        assert!(registry.tool("code_mode").is_none(), "code_mode absent");
        // off 后其余工具面不受影响。
        assert!(registry.tool("read_file").is_some());
        Ok(())
    }
}

#[cfg(test)]
mod approval_config_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_CONFIG_FILE_TEST_DIR: AtomicU64 = AtomicU64::new(0);

    fn temp_config_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "dilu-config-file-test-{}-{}",
            std::process::id(),
            NEXT_CONFIG_FILE_TEST_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
        let mut variables = HashMap::from([(String::from("protocol"), String::from("gemini"))]);
        variables.extend(
            entries
                .iter()
                .map(|(k, v)| (String::from(*k), String::from(*v))),
        );
        variables
    }

    #[test]
    fn approval_defaults_off_with_default_timeout() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "k")]), false)?;
        assert_eq!(config.approval_mode(), ApprovalMode::Off);
        assert_eq!(
            config.approval_timeout_secs(),
            super::APPROVAL_DEFAULT_TIMEOUT_SECS
        );
        assert_eq!(config.review_provider(), None);
        assert_eq!(config.review_model(), None);
        Ok(())
    }

    #[test]
    fn question_policy_defaults_and_bounds() -> Result<(), Box<dyn std::error::Error>> {
        let defaults = RuntimeConfig::from_config_values(&env(&[("GEMINI_API_KEY", "k")]), false)?;
        assert_eq!(
            defaults.question_policy().mode,
            UserQuestionWaitMode::WaitForever
        );
        assert_eq!(defaults.question_policy().timeout_secs, 300);

        let configured = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "k"),
                ("user_question_wait_mode", "recommended_after_timeout"),
                ("user_question_timeout_secs", "12"),
            ]),
            false,
        )?;
        assert_eq!(
            configured.question_policy().mode,
            UserQuestionWaitMode::RecommendedAfterTimeout
        );
        assert_eq!(configured.question_policy().timeout_secs, 12);

        let bad_mode = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "k"),
                ("user_question_wait_mode", "later"),
            ]),
            false,
        );
        assert!(matches!(
            bad_mode,
            Err(ConfigError::InvalidQuestionWaitMode)
        ));
        for bad in ["0", "3601", "abc", "", "  "] {
            let result = RuntimeConfig::from_config_values(
                &env(&[("GEMINI_API_KEY", "k"), ("user_question_timeout_secs", bad)]),
                false,
            );
            assert!(
                matches!(result, Err(ConfigError::InvalidQuestionTimeout)),
                "value {bad:?}"
            );
        }
        for bad_mode in ["", "  "] {
            let result = RuntimeConfig::from_config_values(
                &env(&[
                    ("GEMINI_API_KEY", "k"),
                    ("user_question_wait_mode", bad_mode),
                ]),
                false,
            );
            assert!(
                matches!(result, Err(ConfigError::InvalidQuestionWaitMode)),
                "mode {bad_mode:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn parses_all_approval_modes() -> Result<(), Box<dyn std::error::Error>> {
        for (raw, expected) in [
            ("off", ApprovalMode::Off),
            ("ai_review", ApprovalMode::AiReview),
            ("always_ask", ApprovalMode::AlwaysAsk),
        ] {
            let config = RuntimeConfig::from_config_values(
                &env(&[("GEMINI_API_KEY", "k"), ("approval_mode", raw)]),
                false,
            )?;
            assert_eq!(config.approval_mode(), expected, "mode {raw}");
        }
        Ok(())
    }

    #[test]
    fn rejects_unknown_approval_mode() {
        let result = RuntimeConfig::from_config_values(
            &env(&[("GEMINI_API_KEY", "k"), ("approval_mode", "yolo")]),
            false,
        );
        assert!(matches!(result, Err(ConfigError::InvalidApprovalMode)));
    }

    #[test]
    fn timeout_bounds_enforced() -> Result<(), Box<dyn std::error::Error>> {
        let ok = RuntimeConfig::from_config_values(
            &env(&[("GEMINI_API_KEY", "k"), ("approval_timeout_secs", "30")]),
            false,
        )?;
        assert_eq!(ok.approval_timeout_secs(), 30);

        // 空白视同未设、走默认值（与其他 DILU_ 环境变量同语义），非数、越界才报错。
        for bad in ["0", "3601", "abc"] {
            let result = RuntimeConfig::from_config_values(
                &env(&[("GEMINI_API_KEY", "k"), ("approval_timeout_secs", bad)]),
                false,
            );
            assert!(
                matches!(result, Err(ConfigError::InvalidApprovalTimeout)),
                "value {bad}"
            );
        }
        Ok(())
    }

    #[test]
    fn review_provider_accepts_known_and_rejects_unknown() -> Result<(), Box<dyn std::error::Error>>
    {
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "k"),
                ("review_protocol", "anthropic"),
                ("review_model", "claude-haiku"),
            ]),
            false,
        )?;
        assert_eq!(config.review_provider(), Some(ProviderId::Anthropic));
        assert_eq!(config.review_model(), Some("claude-haiku"));

        let bad = RuntimeConfig::from_config_values(
            &env(&[("GEMINI_API_KEY", "k"), ("review_protocol", "nope")]),
            false,
        );
        assert!(matches!(bad, Err(ConfigError::UnknownProvider)));
        Ok(())
    }

    /// P1-1 返工（design D4）：ai_review 模式下裁判 provider 构建失败
    /// （缺凭据）必须降级 always_ask，不得让审批面整体消失（fail-open）。
    #[test]
    fn ai_review_missing_review_provider_credentials_falls_back_to_always_ask()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("dilu-p11-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        // 主 provider（gemini）有主 key，但裁判指向 anthropic 且无 anthropic
        // key → build_provider_for 失败 → 回落 always_ask。
        let config = RuntimeConfig::from_config_values(
            &env(&[
                ("GEMINI_API_KEY", "k"),
                ("approval_mode", "ai_review"),
                ("review_protocol", "anthropic"),
            ]),
            false,
        )?;
        let Some(interceptor) = config.build_approval_interceptor(&dir, None, None)? else {
            panic!("fallback interceptor must be built");
        };
        // 降级语义即 always_ask：执行类动作必须被升级（无网关即拒绝，
        // 拒绝本身证明「审批面仍在」，而非静默放行）。
        let authorizer = dilu_core::tools::ApplicationAuthorizer::new(
            dilu_core::tools::PermissionTier::CommandExecution,
        );
        let context = dilu_core::tools::ToolContext::new(&dir, Arc::new(authorizer))?;
        let action = dilu_core::tools::ToolAction::RunCommand {
            command: "cargo test".to_owned(),
            workspace: dir.clone(),
        };
        let result = context
            .with_approval(std::sync::Arc::from(interceptor))
            .read_authorized(&action);
        assert!(
            result.is_err(),
            "always_ask fallback must still gate execution actions"
        );
        std::fs::remove_dir_all(&dir).ok();
        Ok(())
    }

    #[test]
    fn loads_json_config_sections_and_ignores_dilu_environment_overrides()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_config_dir()?;
        let path = dir.join("config.json");
        std::fs::write(
            &path,
            r#"{
                "vendor": "gemini",
                "model": "vision-model",
                "permission_tier": "workspace-write",
                "credential_env": "CUSTOM_GEMINI_KEY",
                "sandbox": true,
                "egress_allow": "example.com:443",
                "compat_claude": true,
                "subagent_prompts_dir": "prompts",
                "tui": {"language": "zh", "status_mode": "compact"},
                "approval": {"mode": "always_ask", "timeout_secs": 45},
                "user_question": {"wait_mode": "recommended_after_timeout", "timeout_secs": 60},
                "compression": {"effective_window_ratio": 0.75, "min_fold_tokens": 8000, "protect_recent_turns": 4},
                "guard": {"trigger_ratio": 0.9, "target_ratio": 0.8},
                "review": {"vendor": "openai", "protocol": "openai-responses", "model": "review-model"},
                "models": {"gemini/vision-model": {"image_input": true, "context_window": 128000}},
                "mcp_servers": [{"name": "echo", "command": "cat", "args": []}]
            }"#,
        )?;
        let environment = HashMap::from([
            ("CUSTOM_GEMINI_KEY".to_owned(), "secret".to_owned()),
            ("DILU_PROVIDER".to_owned(), "anthropic".to_owned()),
            ("DILU_MODEL".to_owned(), "wrong-model".to_owned()),
            ("PATH".to_owned(), "/bin".to_owned()),
            ("OPENAI_API_KEY".to_owned(), "review-secret".to_owned()),
        ]);
        let config = RuntimeConfig::load_from_path(&path, &environment, false)?;
        assert_eq!(config.provider_id(), ProviderId::Gemini);
        assert_eq!(config.model(), "vision-model");
        assert_eq!(config.permission_tier(), PermissionTier::WorkspaceWrite);
        assert!(config.sandbox_enabled());
        assert_eq!(config.egress_allow(), "example.com:443");
        assert!(config.compat_claude());
        assert_eq!(config.subagent_prompts_dir(), Some(Path::new("prompts")));
        assert_eq!(config.tui_language(), Some("zh"));
        assert_eq!(config.tui_status_mode(), Some("compact"));
        assert_eq!(config.approval_mode(), super::ApprovalMode::AlwaysAsk);
        assert_eq!(config.approval_timeout_secs(), 45);
        assert_eq!(
            config.question_policy().mode,
            dilu_core::user_question::UserQuestionWaitMode::RecommendedAfterTimeout
        );
        assert_eq!(config.question_policy().timeout_secs, 60);
        assert_eq!(config.review_provider(), Some(ProviderId::OpenAiResponses));
        assert_eq!(config.review_model(), Some("review-model"));
        assert_eq!(config.mcp_servers().len(), 1);
        assert_eq!(config.mcp_servers()[0].name, "echo");
        assert!(config.image_input_supported());
        assert_eq!(
            config.model_metadata_override(ProviderId::Gemini, "vision-model"),
            Some(dilu_core::ModelMetadataOverride {
                image_input: Some(true),
                context_window: Some(128000),
            })
        );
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
                .any(|(name, _)| name == "CUSTOM_GEMINI_KEY")
        );
        Ok(())
    }

    #[test]
    fn config_file_rejects_unknown_fields_and_missing_provider()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_config_dir()?;
        let unknown = dir.join("unknown.json");
        std::fs::write(&unknown, r#"{"protocol":"gemini","mystery":true}"#)?;
        let error = RuntimeConfig::load_from_path(&unknown, &HashMap::new(), true)
            .err()
            .ok_or("unknown field must fail")?;
        assert!(matches!(&error, ConfigError::ConfigFile(_)));
        assert!(error.to_string().contains("unknown config field: mystery"));

        let no_provider = dir.join("no-provider.json");
        std::fs::write(&no_provider, r#"{"model":"gemini-test"}"#)?;
        let environment = HashMap::from([
            ("DILU_PROVIDER".to_owned(), "gemini".to_owned()),
            ("GEMINI_API_KEY".to_owned(), "k".to_owned()),
        ]);
        let error = RuntimeConfig::load_from_path(&no_provider, &environment, false)
            .err()
            .ok_or("environment must not supply provider")?;
        assert!(matches!(error, ConfigError::MissingProvider));
        Ok(())
    }

    #[test]
    fn config_file_supports_protocol_without_vendor_and_rejects_unknown_sections()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_config_dir()?;
        let path = dir.join("protocol.json");
        std::fs::write(
            &path,
            r#"{"protocol":"openai-chat","base_url":"http://127.0.0.1:8080/v1","model":"local"}"#,
        )?;
        let environment = HashMap::from([("OPENAI_API_KEY".to_owned(), "k".to_owned())]);
        let config = RuntimeConfig::load_from_path(&path, &environment, false)?;
        assert_eq!(config.provider_id(), ProviderId::OpenAiChat);

        let bad = dir.join("bad-section.json");
        std::fs::write(&bad, r#"{"protocol":"gemini","tui":{"mystery":true}}"#)?;
        let error = RuntimeConfig::load_from_path(&bad, &environment, true)
            .err()
            .ok_or("unknown section field must fail")?;
        assert!(matches!(&error, ConfigError::ConfigFile(_)));
        assert!(
            error
                .to_string()
                .contains("unknown config section field: mystery")
        );
        Ok(())
    }

    /// 图片能力默认跟随模型目录，配置文件里的 models 覆盖可以显式修正。
    #[test]
    fn image_input_capability_follows_catalog_and_model_override()
    -> Result<(), Box<dyn std::error::Error>> {
        let unknown = RuntimeConfig::from_config_values(
            &env(&[
                ("protocol", "gemini"),
                ("model", "custom-vision"),
                ("GEMINI_API_KEY", "k"),
            ]),
            false,
        )?;
        assert!(!unknown.image_input_supported());
        let overridden = RuntimeConfig::from_config_values(
            &env(&[
                ("protocol", "gemini"),
                ("model", "custom-vision"),
                ("GEMINI_API_KEY", "k"),
                ("models", r#"{"gemini/custom-vision":{"image_input":true}}"#),
            ]),
            false,
        )?;
        assert!(overridden.image_input_supported());
        let disabled = RuntimeConfig::from_config_values(
            &env(&[
                ("protocol", "gemini"),
                ("model", "gemini-3.5-flash-lite"),
                ("GEMINI_API_KEY", "k"),
                (
                    "models",
                    r#"{"gemini/gemini-3.5-flash-lite":{"image_input":false}}"#,
                ),
            ]),
            false,
        )?;
        assert!(!disabled.image_input_supported());
        Ok(())
    }

    /// B4 注册表穷尽断言：每个 ProviderId 变体在表中恰一次，name/plugin_id
    /// 全局唯一，非 compatible 项均有凭据环境变量。新增 provider 漏登表时
    /// 在此红，而非在五处 match 各自漏一处。
    #[test]
    fn provider_registry_covers_all_ids() {
        let all_ids = [
            ProviderId::Anthropic,
            ProviderId::OpenAiChat,
            ProviderId::OpenAiResponses,
            ProviderId::Gemini,
            ProviderId::OpenAiCompatible,
            ProviderId::DeepSeek,
        ];
        assert_eq!(PROVIDERS.len(), all_ids.len());
        for id in all_ids {
            let spec = ProviderSpec::by_id(id)
                .unwrap_or_else(|| panic!("provider id {id:?} missing from registry"));
            assert!(!spec.name.is_empty());
            assert!(spec.plugin_id.starts_with("provider."));
            if spec.id != ProviderId::OpenAiCompatible {
                let env = spec
                    .credential_env
                    .unwrap_or_else(|| panic!("non-compatible provider {id:?} lacks env"));
                assert!(env.ends_with("_API_KEY"), "unexpected env name {env}");
            }
        }
        // name 与 plugin_id 全局唯一（配置面与注册面都不许重名）。
        for (index, spec) in PROVIDERS.iter().enumerate() {
            assert!(
                PROVIDERS[..index]
                    .iter()
                    .all(|other| other.name != spec.name && other.plugin_id != spec.plugin_id),
                "duplicate name/plugin_id for {}",
                spec.name
            );
        }
    }
}
