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
use dilu_core::{Provider, ProviderError, ProviderId};
use dilu_mcp::{McpBridge, McpServerConfig};
use dilu_providers::{
    AnthropicProvider, DeepSeekProvider, GeminiProvider, GeminiWebSearchProvider,
    OpenAiChatProvider, OpenAiCompatibleProvider, OpenAiResponsesProvider,
};
use serde::Deserialize;

const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";
const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";

/// 审批询问超时缺省（design D2）：120 秒。
const APPROVAL_DEFAULT_TIMEOUT_SECS: u64 = 120;
const QUESTION_DEFAULT_TIMEOUT_SECS: u64 = 300;

#[derive(Debug)]
pub enum ConfigError {
    MissingProvider,
    UnknownProvider,
    MissingCredential(&'static str),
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
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingProvider => formatter.write_str("DILU_PROVIDER is required; choose a supported provider"),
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
            Self::InvalidApprovalMode => {
                formatter.write_str("DILU_APPROVAL_MODE must be off, ai_review, or always_ask")
            }
            Self::InvalidApprovalTimeout => formatter
                .write_str("DILU_APPROVAL_TIMEOUT_SECS must be a positive integer up to 3600"),
            Self::InvalidQuestionWaitMode => formatter.write_str(
                "DILU_USER_QUESTION_WAIT_MODE must be wait_forever or recommended_after_timeout",
            ),
            Self::InvalidQuestionTimeout => formatter
                .write_str("DILU_USER_QUESTION_TIMEOUT_SECS must be a positive integer up to 3600"),
            Self::InvalidSummaryExecutor => {
                formatter.write_str("DILU_SUMMARY_EXECUTOR must be provider or local")
            }
            Self::InvalidCompressionGateConfig => formatter.write_str(
                "DILU_COMPRESSION_* must be: ratio in (0, 1], min fold tokens and protect turns positive integers",
            ),
            Self::InvalidGuardTierConfig => formatter.write_str(
                "DILU_GUARD_*_RATIO must be: trigger and target ratios in (0, 1) with target < trigger",
            ),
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
    api_key: Option<String>,
    compatible_endpoint: Option<String>,
    gemini_search_api_key: Option<String>,
    shell_environment: Vec<(OsString, OsString)>,
    mcp_servers: Vec<McpServerConfig>,
    approval_mode: ApprovalMode,
    approval_timeout_secs: u64,
    question_policy: UserQuestionPolicy,
    review_provider: Option<ProviderId>,
    review_model: Option<String>,
    summary_executor: SummaryExecutorChoice,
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
        let provider_name =
            non_empty(variables, "DILU_PROVIDER").ok_or(ConfigError::MissingProvider)?;
        let provider_id = ProviderSpec::by_name(provider_name)
            .ok_or(ConfigError::UnknownProvider)?
            .id;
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
        let (api_key, compatible_endpoint) = if provider_id == ProviderId::OpenAiCompatible {
            // compatible 特例：endpoint 必填校验先于凭据读取（fail closed 顺序不变），
            // key 允许缺省（部分兼容网关免鉴权）。
            let endpoint = non_empty(variables, "DILU_OPENAI_COMPATIBLE_BASE_URL")
                .ok_or(ConfigError::MissingCompatibleEndpoint)?;
            (
                non_empty(variables, "OPENAI_API_KEY").map(str::to_owned),
                Some(endpoint.to_owned()),
            )
        } else {
            let spec = ProviderSpec::by_id(provider_id).ok_or(ConfigError::UnknownProvider)?;
            let env = spec.credential_env.ok_or(ConfigError::UnknownProvider)?;
            (credential(env)?, None)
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
        // 审批模式（approval-engine）：默认 off = 不拦截，行为与历史版本一致。
        let approval_mode = match non_empty(variables, "DILU_APPROVAL_MODE") {
            None | Some("off") => ApprovalMode::Off,
            Some("ai_review") => ApprovalMode::AiReview,
            Some("always_ask") => ApprovalMode::AlwaysAsk,
            Some(_) => return Err(ConfigError::InvalidApprovalMode),
        };
        // 摘要执行器（summary-executor-pluggable D3）：默认 provider。
        let summary_executor = match non_empty(variables, "DILU_SUMMARY_EXECUTOR") {
            None | Some("provider") => SummaryExecutorChoice::Provider,
            Some("local") => SummaryExecutorChoice::Local,
            Some(_) => return Err(ConfigError::InvalidSummaryExecutor),
        };
        // 经济闸门参数（auto-compression-economics D7）：缺省 0.6/50000/2；
        // 任一非法拒绝启动（fail closed，不静默回落缺省）。
        let compression_gate = parse_compression_gate(variables)?;
        // 守护层参数（context-guard-tier D1）：缺省 0.9/0.8；非法拒绝启动。
        let guard_tier = parse_guard_tier(variables)?;
        let context_policy = ContextPolicy::new(context_token_limit, compression_gate, guard_tier);
        // 询问超时：默认 120 秒，上限 3600（design D2）。
        let approval_timeout_secs = match variables.get("DILU_APPROVAL_TIMEOUT_SECS") {
            Some(raw) if !raw.trim().is_empty() => match raw.trim().parse::<u64>() {
                Ok(secs) if (1..=3600).contains(&secs) => secs,
                _ => return Err(ConfigError::InvalidApprovalTimeout),
            },
            _ => APPROVAL_DEFAULT_TIMEOUT_SECS,
        };
        // 出现即校验（含空串/纯空白）：这两个变量属于交互提问的安全边界，
        // 非法值必须启动失败，不静默回落默认等待策略（user-questions spec）。
        let question_mode = match variables.get("DILU_USER_QUESTION_WAIT_MODE") {
            None => UserQuestionWaitMode::WaitForever,
            Some(raw) => match raw.trim() {
                "wait_forever" => UserQuestionWaitMode::WaitForever,
                "recommended_after_timeout" => UserQuestionWaitMode::RecommendedAfterTimeout,
                _ => return Err(ConfigError::InvalidQuestionWaitMode),
            },
        };
        let question_timeout_secs = match variables.get("DILU_USER_QUESTION_TIMEOUT_SECS") {
            None => QUESTION_DEFAULT_TIMEOUT_SECS,
            Some(raw) => match raw.trim().parse::<u64>() {
                Ok(secs) if (1..=3600).contains(&secs) => secs,
                _ => return Err(ConfigError::InvalidQuestionTimeout),
            },
        };
        let question_policy = UserQuestionPolicy {
            mode: question_mode,
            timeout_secs: question_timeout_secs,
        };
        // 裁判模型缝（design D4）：缺省跟随主 provider/model；
        // 未配的 provider 名报错（fail closed，防静默回落主 provider）。
        let review_provider = match non_empty(variables, "DILU_REVIEW_PROVIDER") {
            None => None,
            Some(name) => Some(
                ProviderSpec::by_name(name)
                    .ok_or(ConfigError::UnknownProvider)?
                    .id,
            ),
        };
        let review_model = non_empty(variables, "DILU_REVIEW_MODEL").map(str::to_owned);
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
            context_policy,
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
            approval_mode,
            approval_timeout_secs,
            question_policy,
            review_provider,
            review_model,
            summary_executor,
        })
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

    /// 覆盖会话文件路径（headless-runner 4.2）：`--session-file` 优先于
    /// DILU_SESSION_FILE，由 CLI 在 from_env_map 之后调用；None 恢复默认规则。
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

    /// os-sandbox 开关（opt-in，DILU_SANDBOX=on）：缺省关。
    pub fn sandbox_enabled(&self) -> bool {
        self.sandbox_enabled
    }

    /// egress-proxy 放行清单原文（空 = 默认拒绝一切）。
    pub fn egress_allow(&self) -> &str {
        &self.egress_allow
    }

    pub fn build_provider(&self) -> Result<Arc<dyn Provider>, ProviderError> {
        self.build_provider_for(self.provider_id)
    }

    /// 按 provider 构建实例（主对话与裁判共用；review provider 复用同名
    /// 环境变量凭据——与主 provider 同源，design D4）。
    fn build_provider_for(
        &self,
        provider_id: ProviderId,
    ) -> Result<Arc<dyn Provider>, ProviderError> {
        // 注册表穷尽性由 tests::provider_registry_covers_all_ids 断言保证；
        // find 落空仅发生在测试失约时，fail closed 而非静默。
        let spec = ProviderSpec::by_id(provider_id).ok_or_else(|| {
            ProviderError::new(dilu_core::ProviderErrorKind::UnsupportedCapability, None)
        })?;
        (spec.build)(self)
    }

    /// MCP 是增强面：连接失败不报错，降级为逐服务器警告（mcp-client D6）。
    pub fn connect_mcp_servers(&self) -> McpConnectOutcome {
        let mut tools = Vec::new();
        let mut servers = Vec::new();
        let mut failures = Vec::new();
        for config in &self.mcp_servers {
            match McpBridge::for_server(config) {
                Ok(bridges) => {
                    servers.push(config.name.clone());
                    tools.extend(bridges);
                }
                Err(error) => failures.push(McpConnectFailure {
                    server: config.name.clone(),
                    message: error.to_string(),
                }),
            }
        }
        McpConnectOutcome {
            tools,
            servers,
            failures,
        }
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
        let runner = Arc::new(SubagentRunner::new(workspace.to_path_buf()));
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
                match self.build_provider_for(provider_id) {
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
            self.api_key.as_deref()
        } else {
            self.gemini_search_api_key.as_deref()
        }
    }

    fn api_key(&self) -> Option<&str> {
        self.api_key.as_deref()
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
            }],
            None,
        )
        .map_err(|error| error.to_string())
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
    /// 连接成功且完成工具枚举的服务器名（含零工具服务器）。
    pub servers: Vec<String>,
    pub failures: Vec<McpConnectFailure>,
}

/// Provider 静态注册表项（B4 单源）：新增 provider 只改这一行表。
/// 五元组 = 配置名 / ID / 凭据环境变量 / 插件注册名 / 构造函数，与
/// 改造前五处 match 逐项等价（穷尽断言见 tests::provider_registry_covers_all_ids）。
struct ProviderSpec {
    /// `DILU_PROVIDER` / `DILU_REVIEW_PROVIDER` 的配置名。
    name: &'static str,
    id: ProviderId,
    /// 凭据环境变量；compatible 特例不适用（key 可缺省，见 from_env_map_opt）。
    credential_env: Option<&'static str>,
    /// 插件注册名（provider_plugin_id）。
    plugin_id: &'static str,
    /// 构造函数：读 config 的凭据/endpoint 字段组装实例。
    build: fn(&RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError>,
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
    build: build_anthropic,
};

const OPENAI_CHAT_SPEC: ProviderSpec = ProviderSpec {
    name: "openai-chat",
    id: ProviderId::OpenAiChat,
    credential_env: Some("OPENAI_API_KEY"),
    plugin_id: "provider.openai_chat",
    build: build_openai_chat,
};

const OPENAI_RESPONSES_SPEC: ProviderSpec = ProviderSpec {
    name: "openai-responses",
    id: ProviderId::OpenAiResponses,
    credential_env: Some("OPENAI_API_KEY"),
    plugin_id: "provider.openai_responses",
    build: build_openai_responses,
};

const GEMINI_SPEC: ProviderSpec = ProviderSpec {
    name: "gemini",
    id: ProviderId::Gemini,
    credential_env: Some("GEMINI_API_KEY"),
    plugin_id: "provider.gemini",
    build: build_gemini,
};

const OPENAI_COMPATIBLE_SPEC: ProviderSpec = ProviderSpec {
    name: "openai-compatible",
    id: ProviderId::OpenAiCompatible,
    credential_env: Some("OPENAI_API_KEY"),
    plugin_id: "provider.openai_compatible",
    build: build_openai_compatible,
};

const DEEPSEEK_SPEC: ProviderSpec = ProviderSpec {
    name: "deepseek",
    id: ProviderId::DeepSeek,
    credential_env: Some("DEEPSEEK_API_KEY"),
    plugin_id: "provider.deepseek",
    build: build_deepseek,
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

fn build_anthropic(config: &RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    Ok(Arc::new(AnthropicProvider::new(required_key(
        config.api_key(),
    )?)?))
}

fn build_openai_chat(config: &RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    Ok(Arc::new(OpenAiChatProvider::new(required_key(
        config.api_key(),
    )?)?))
}

fn build_openai_responses(config: &RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    Ok(Arc::new(OpenAiResponsesProvider::new(required_key(
        config.api_key(),
    )?)?))
}

fn build_gemini(config: &RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    Ok(Arc::new(GeminiProvider::new(required_key(
        config.api_key(),
    )?)?))
}

fn build_openai_compatible(config: &RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    Ok(Arc::new(OpenAiCompatibleProvider::new(
        config.compatible_endpoint.as_deref().unwrap_or_default(),
        config.api_key.as_deref(),
    )?))
}

fn build_deepseek(config: &RuntimeConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    Ok(Arc::new(DeepSeekProvider::new(required_key(
        config.api_key(),
    )?)?))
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
    if let Some(raw) = non_empty(variables, "DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO") {
        let ratio = raw
            .trim()
            .parse::<f32>()
            .map_err(|_| ConfigError::InvalidCompressionGateConfig)?;
        if !(ratio > 0.0 && ratio <= 1.0) {
            return Err(ConfigError::InvalidCompressionGateConfig);
        }
        config.effective_window_ratio = ratio;
    }
    if let Some(raw) = non_empty(variables, "DILU_COMPRESSION_MIN_FOLD_TOKENS") {
        let tokens = raw
            .trim()
            .parse::<u32>()
            .map_err(|_| ConfigError::InvalidCompressionGateConfig)?;
        if tokens == 0 {
            return Err(ConfigError::InvalidCompressionGateConfig);
        }
        config.min_fold_tokens = tokens;
    }
    if let Some(raw) = non_empty(variables, "DILU_COMPRESSION_PROTECT_RECENT_TURNS") {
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
    if let Some(raw) = non_empty(variables, "DILU_GUARD_TRIGGER_RATIO") {
        let ratio = raw
            .trim()
            .parse::<f32>()
            .map_err(|_| ConfigError::InvalidGuardTierConfig)?;
        if !(ratio > 0.0 && ratio < 1.0) {
            return Err(ConfigError::InvalidGuardTierConfig);
        }
        config.guard_trigger_ratio = ratio;
    }
    if let Some(raw) = non_empty(variables, "DILU_GUARD_TARGET_RATIO") {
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
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use dilu_core::ProviderErrorKind;
    use dilu_core::ProviderId;
    use dilu_core::tools::PermissionTier;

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

    static NEXT_SESSION_TEST: AtomicU64 = AtomicU64::new(0);

    /// 摘要执行器三态（summary-executor-pluggable，评审 P1-1 补测）：
    /// 缺省+key → provider 执行器；缺 key → 降级 local + 警告；非法值报错。
    #[test]
    fn summary_executor_registry_states() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = temp_workspace();
        // from_env_map_opt：缺 key 不报错（置 None），降级路径才能走到。
        let opt = |entries: &[(&str, &str)]| -> Result<RuntimeConfig, ConfigError> {
            RuntimeConfig::from_env_map_opt(&env(entries), true)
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
        let error = match RuntimeConfig::from_env_map_opt(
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
        // 有效配置用例默认显式选 Gemini；缺失 provider 用例直接构造原始环境。
        let mut variables =
            HashMap::from([(String::from("DILU_PROVIDER"), String::from("gemini"))]);
        variables.extend(
            entries
                .iter()
                .map(|(key, value)| (String::from(*key), String::from(*value))),
        );
        variables
    }

    #[test]
    fn requires_explicit_provider_and_keeps_gemini_model_default()
    -> Result<(), Box<dyn std::error::Error>> {
        for variables in [
            HashMap::new(),
            HashMap::from([(String::from("GEMINI_API_KEY"), String::from("test-key"))]),
            HashMap::from([(String::from("DILU_PROVIDER"), String::from("  "))]),
        ] {
            let error = RuntimeConfig::from_env_map(&variables)
                .err()
                .ok_or_else(|| std::io::Error::other("provider selection was inferred"))?;
            assert!(matches!(error, ConfigError::MissingProvider));
            assert!(error.to_string().contains("DILU_PROVIDER"));
        }

        let config = RuntimeConfig::from_env_map(&env(&[
            ("DILU_PROVIDER", "gemini"),
            ("GEMINI_API_KEY", "test-key"),
        ]))?;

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
        assert_eq!(config.model(), "deepseek-flash");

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
    fn compression_gate_config_parses_with_defaults_and_rejects_invalid()
    -> Result<(), Box<dyn std::error::Error>> {
        // 缺省：0.6 / 50000 / 2（design D7）。
        let unset = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;
        let gate = unset.compression_gate();
        assert!((gate.effective_window_ratio - 0.6).abs() < f32::EPSILON);
        assert_eq!(gate.min_fold_tokens, 50_000);
        assert_eq!(gate.protect_recent_turns, 2);

        // 合法显式值全部生效（含空白修剪）。
        let configured = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO", " 0.75 "),
            ("DILU_COMPRESSION_MIN_FOLD_TOKENS", "8000"),
            ("DILU_COMPRESSION_PROTECT_RECENT_TURNS", "4"),
        ]))?;
        let gate = configured.compression_gate();
        assert!((gate.effective_window_ratio - 0.75).abs() < f32::EPSILON);
        assert_eq!(gate.min_fold_tokens, 8_000);
        assert_eq!(gate.protect_recent_turns, 4);

        // 非法值拒绝启动（与 DILU_SUMMARY_EXECUTOR 同纪律）。
        let bad_ratio = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO", "1.5"),
        ]));
        assert!(matches!(
            bad_ratio,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let zero_ratio = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_COMPRESSION_EFFECTIVE_WINDOW_RATIO", "0"),
        ]));
        assert!(matches!(
            zero_ratio,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let zero_min_fold = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_COMPRESSION_MIN_FOLD_TOKENS", "0"),
        ]));
        assert!(matches!(
            zero_min_fold,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let not_a_number = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_COMPRESSION_MIN_FOLD_TOKENS", "many"),
        ]));
        assert!(matches!(
            not_a_number,
            Err(ConfigError::InvalidCompressionGateConfig)
        ));
        let negative_turns = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_COMPRESSION_PROTECT_RECENT_TURNS", "-1"),
        ]));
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
        let unset = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key")]))?;
        let guard = unset.guard_tier();
        assert!((guard.guard_trigger_ratio - 0.9).abs() < f32::EPSILON);
        assert!((guard.guard_target_ratio - 0.8).abs() < f32::EPSILON);

        // 合法显式值全部生效（含空白修剪）。
        let configured = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_GUARD_TRIGGER_RATIO", " 0.95 "),
            ("DILU_GUARD_TARGET_RATIO", "0.7"),
        ]))?;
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
            let rejected =
                RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "test-key"), (name, raw)]));
            assert!(
                matches!(rejected, Err(ConfigError::InvalidGuardTierConfig)),
                "{name}={raw} must be rejected"
            );
        }
        // 目标 ≥ 触发组合拒绝。
        let equal = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_GUARD_TRIGGER_RATIO", "0.8"),
            ("DILU_GUARD_TARGET_RATIO", "0.8"),
        ]));
        assert!(matches!(equal, Err(ConfigError::InvalidGuardTierConfig)));
        let inverted = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "test-key"),
            ("DILU_GUARD_TRIGGER_RATIO", "0.8"),
            ("DILU_GUARD_TARGET_RATIO", "0.9"),
        ]));
        assert!(matches!(inverted, Err(ConfigError::InvalidGuardTierConfig)));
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

#[cfg(test)]
mod approval_config_tests {
    use super::*;

    fn env(entries: &[(&str, &str)]) -> HashMap<String, String> {
        let mut variables =
            HashMap::from([(String::from("DILU_PROVIDER"), String::from("gemini"))]);
        variables.extend(
            entries
                .iter()
                .map(|(k, v)| (String::from(*k), String::from(*v))),
        );
        variables
    }

    #[test]
    fn approval_defaults_off_with_default_timeout() -> Result<(), Box<dyn std::error::Error>> {
        let config = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "k")]))?;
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
        let defaults = RuntimeConfig::from_env_map(&env(&[("GEMINI_API_KEY", "k")]))?;
        assert_eq!(
            defaults.question_policy().mode,
            UserQuestionWaitMode::WaitForever
        );
        assert_eq!(defaults.question_policy().timeout_secs, 300);

        let configured = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_USER_QUESTION_WAIT_MODE", "recommended_after_timeout"),
            ("DILU_USER_QUESTION_TIMEOUT_SECS", "12"),
        ]))?;
        assert_eq!(
            configured.question_policy().mode,
            UserQuestionWaitMode::RecommendedAfterTimeout
        );
        assert_eq!(configured.question_policy().timeout_secs, 12);

        let bad_mode = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_USER_QUESTION_WAIT_MODE", "later"),
        ]));
        assert!(matches!(
            bad_mode,
            Err(ConfigError::InvalidQuestionWaitMode)
        ));
        for bad in ["0", "3601", "abc", "", "  "] {
            let result = RuntimeConfig::from_env_map(&env(&[
                ("GEMINI_API_KEY", "k"),
                ("DILU_USER_QUESTION_TIMEOUT_SECS", bad),
            ]));
            assert!(
                matches!(result, Err(ConfigError::InvalidQuestionTimeout)),
                "value {bad:?}"
            );
        }
        for bad_mode in ["", "  "] {
            let result = RuntimeConfig::from_env_map(&env(&[
                ("GEMINI_API_KEY", "k"),
                ("DILU_USER_QUESTION_WAIT_MODE", bad_mode),
            ]));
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
            let config = RuntimeConfig::from_env_map(&env(&[
                ("GEMINI_API_KEY", "k"),
                ("DILU_APPROVAL_MODE", raw),
            ]))?;
            assert_eq!(config.approval_mode(), expected, "mode {raw}");
        }
        Ok(())
    }

    #[test]
    fn rejects_unknown_approval_mode() {
        let result = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_APPROVAL_MODE", "yolo"),
        ]));
        assert!(matches!(result, Err(ConfigError::InvalidApprovalMode)));
    }

    #[test]
    fn timeout_bounds_enforced() -> Result<(), Box<dyn std::error::Error>> {
        let ok = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_APPROVAL_TIMEOUT_SECS", "30"),
        ]))?;
        assert_eq!(ok.approval_timeout_secs(), 30);

        // 空白视同未设、走默认值（与其他 DILU_ 环境变量同语义），非数、越界才报错。
        for bad in ["0", "3601", "abc"] {
            let result = RuntimeConfig::from_env_map(&env(&[
                ("GEMINI_API_KEY", "k"),
                ("DILU_APPROVAL_TIMEOUT_SECS", bad),
            ]));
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
        let config = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_REVIEW_PROVIDER", "anthropic"),
            ("DILU_REVIEW_MODEL", "claude-haiku"),
        ]))?;
        assert_eq!(config.review_provider(), Some(ProviderId::Anthropic));
        assert_eq!(config.review_model(), Some("claude-haiku"));

        let bad = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_REVIEW_PROVIDER", "nope"),
        ]));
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
        let config = RuntimeConfig::from_env_map(&env(&[
            ("GEMINI_API_KEY", "k"),
            ("DILU_APPROVAL_MODE", "ai_review"),
            ("DILU_REVIEW_PROVIDER", "anthropic"),
        ]))?;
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
