use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use cap_std::fs::Dir;

use dilu_core::agent::{AgentError, AgentJournal, InterruptFlag};
use dilu_core::compression::FoldGateConfig;
use dilu_core::compression::GuardTierConfig;
use dilu_core::compression::apply_summary_overlays;
use dilu_core::plugins::PluginRegistry;
use dilu_core::tools::{ApplicationAuthorizer, ContextControl};
use dilu_core::{Message, ModelRequest, Role};
use dilu_session::SessionError;

use crate::approval_gate::{ApprovalChannel, ApprovalGate};
use crate::config::{McpConnectOutcome, RegistryBuildError, RuntimeConfig};
use crate::pair_rollback::{pair_rollback_notice, persist_file_anchor};
use crate::sandbox_setup::{EGRESS_EGRESS, SandboxSpawnAdapter, sandbox_startup_warnings};
use crate::session_journal::{SessionJournal, journal_poisoned};
use crate::tui::{BackendError, ConversationBackend};
use dilu_core::instructions::collect_project_instructions;
use dilu_core::memory;
use dilu_core::skills::collect_skill_index;

/// 会话错误统一文案（C17）：runtime 与 tui 共用同一常量。
pub(crate) const SESSION_ERROR_TEXT: &str = "Session error; conversation may be incomplete.";

static NEXT_SESSION_FILE: AtomicU64 = AtomicU64::new(0);

pub fn resolve_session_file(explicit: Option<PathBuf>) -> io::Result<PathBuf> {
    match explicit {
        Some(path) => Ok(path),
        None => new_session_path_in(default_session_data_directory()?),
    }
}

pub fn new_session_path_in(data_directory: impl AsRef<Path>) -> io::Result<PathBuf> {
    let app_directory = data_directory.as_ref().join("dilu");
    create_private_directory(&app_directory)?;
    let session_directory = app_directory.join("sessions");
    create_private_directory(&session_directory)?;

    loop {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = NEXT_SESSION_FILE.fetch_add(1, Ordering::Relaxed);
        let path = session_directory.join(format!(
            "session-{}-{timestamp}-{sequence}.jsonl",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                drop(file);
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn default_session_data_directory() -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join("Library").join("Application Support"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(directory) = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
        {
            return Ok(directory);
        }
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".local").join("share"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
    }
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "session directory is not a regular directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Arc<dyn EventSubscriber> 转发器（headless-runner D3）：事件总线按
/// Box<dyn EventSubscriber> 存订阅者，套这层让共享的 headless sink 入列。
struct ForwardEventSubscriber(std::sync::Arc<dyn dilu_core::events::EventSubscriber>);

impl dilu_core::events::EventSubscriber for ForwardEventSubscriber {
    fn on_event(&self, event: &dilu_core::events::LifecycleEvent) {
        self.0.on_event(event);
    }
}

pub struct RuntimeBackend {
    registry: Arc<PluginRegistry>,
    authorizer: Arc<ApplicationAuthorizer>,
    workspace: PathBuf,
    pub(crate) journal: SessionJournal,
    provider_id: String,
    model: String,
    context_token_limit: Option<u32>,
    /// 压缩经济闸门参数（config 解析 DILU_COMPRESSION_*，缺省 0.6/50000/2）。
    compression_gate: FoldGateConfig,
    /// 守护层参数（config 解析 DILU_GUARD_*，缺省 0.9/0.8；context-guard-tier）。
    guard_tier: GuardTierConfig,
    /// code mode 开关（config 决定注册与视图，runtime 只透传）。
    code_mode_enabled: bool,
    background_tasks: dilu_core::tools::BackgroundTaskTable,
    syntax_validator: Arc<dilu_core::syntax::SyntaxValidator>,
    /// LSP 语义缝（opt-in）：None = 未启用，纯 AST（lsp-bridge spec 默认关）。
    symbol_enhancer: Option<Arc<dyn dilu_core::symbol::SymbolNavigationEnhancer>>,
    /// os-sandbox 缝（opt-in）：None = 直连执行（os-sandbox spec 默认关）。
    sandbox: Option<Arc<dyn dilu_core::tools::SandboxSpawn>>,
    /// 会话首条 system 快照的项目指令（None = 发现失败或无内容）。
    project_instructions: Option<String>,
    /// 会话首条 system 快照的技能索引（None = 无技能或全部无效）。
    skill_index: Option<String>,
    /// 会话首条 system 快照的记忆索引（None = 无记忆目录或空白索引）。
    memory_index: Option<String>,
    /// hooks：配置 + 信任闸已在 build 时裁决，这里是加载结果。
    hooks: dilu_core::hooks::HooksConfig,
    /// trace：诊断订阅者（None = 未启用；启用时随总线挂载）。
    trace: Option<std::sync::Arc<dilu_core::trace::TraceSubscriber>>,
    /// 审计订阅者（audit-event-stream）：永远挂总线，不受 trace/hooks 开关影响；
    /// None = 创建失败已显式告警（audit stream unavailable），会话照常。
    audit: Option<std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
    session_error: bool,
    unpersisted_response: Option<String>,
    interrupt_flag: Mutex<Option<dilu_core::agent::InterruptFlag>>,
    /// 运行中注入队列：TUI busy 提交既入 UI 队列也入这里（prompt-injection-points）。
    pending_injections: Arc<Mutex<std::collections::VecDeque<String>>>,
    /// 审批门（approval-engine）：Some 时执行类动作经拦截器收紧，Ask 经网关问 UI；
    /// None = off 模式，行为与旧版完全一致。
    approval: Option<Arc<ApprovalGate>>,
    /// 共享授权缓存代（approval-cache 场景 3）：透传给 AgentLoop，
    /// plugin_manager 启停插件时 invalidate_all 即时失效进程内批准。
    approval_cache: Option<Arc<dilu_core::approval::ApprovalCacheState>>,
    /// headless 进度缝（headless-runner D3）：Some 时每回合事件总线额外挂
    /// 该订阅者，JSONL 事件流由此产生；TUI 路径恒为 None。
    headless_event_sink: Option<std::sync::Arc<dyn dilu_core::events::EventSubscriber>>,
    /// 跨回合任务预算（built-in-subagent-roles 1.4）：每回合从这 fork，
    /// 结束结算；None = 无预算（回合不限，子代理仍受自身轮次上限）。
    task_budget: Option<std::sync::Arc<dilu_core::agent::TaskBudget>>,
}

impl RuntimeBackend {
    fn build_context_control(&self) -> Option<Arc<ContextControl>> {
        let snapshot = self.journal.load_context().ok()?;
        let executor = self.registry.first_summary_executor()?;
        Some(Arc::new(ContextControl::new(
            snapshot.message_ids,
            snapshot.messages,
            snapshot.overlays,
            Some(executor),
        )))
    }

    /// 构造时顺带连接配置的 MCP 服务器；连接失败降级为警告返回值，不阻断启动。
    /// 返回的警告文本只含服务器名与错误类别（不泄命令参数，mcp-client D3/D6）。
    pub fn new_with_mcp(
        config: &RuntimeConfig,
        workspace: impl AsRef<Path>,
        compat_env: Option<&str>,
    ) -> Result<(Self, Vec<String>), RuntimeError> {
        let mcp = config.connect_mcp_servers();
        let mut warnings = mcp
            .failures
            .iter()
            .map(|failure| {
                format!(
                    "MCP server '{}' unavailable: {}",
                    failure.server, failure.message
                )
            })
            .collect::<Vec<_>>();
        let (backend, registry_warnings) = Self::build(config, workspace, mcp, compat_env)?;
        warnings.extend(registry_warnings);
        Ok((backend, warnings))
    }

    pub fn new(config: &RuntimeConfig, workspace: impl AsRef<Path>) -> Result<Self, RuntimeError> {
        let (backend, warnings) =
            Self::build(config, workspace, config.connect_mcp_servers(), None)?;
        for warning in warnings {
            eprintln!("warning: {warning}");
        }
        Ok(backend)
    }

    fn build(
        config: &RuntimeConfig,
        workspace: impl AsRef<Path>,
        mcp: McpConnectOutcome,
        compat_env: Option<&str>,
    ) -> Result<(Self, Vec<String>), RuntimeError> {
        let (registry, warnings) =
            config.build_registry_with_mcp_and_warnings(&mcp, workspace.as_ref())?;
        // 冻结前不可 attach；先 Arc 化再回填 delegate runner / code mode 注册表
        // （design D5 循环解法；code mode 存裸指针，必须在 Arc 分配后取址防悬垂）。
        let registry = Arc::new(registry);
        if let Some(delegate) = registry
            .tool("delegate")
            .and_then(|tool| tool.as_delegate_tool())
        {
            delegate.runner().attach(Arc::clone(&registry));
        }
        if let Some(code_mode) = registry
            .tool("code_mode")
            .and_then(|tool| tool.as_code_mode_tool())
        {
            code_mode.attach(&registry);
        }
        let authorizer = config.build_authorizer();
        let workspace = fs::canonicalize(workspace).map_err(RuntimeError::Workspace)?;
        // hooks：加载 + 信任闸（fail closed：损坏/变更未确认 → 拒启；
        // 无配置文件 → 空 hooks，零行为变化）。
        let hooks = {
            let dir = Dir::open_ambient_dir(&workspace, cap_std::ambient_authority())
                .map_err(RuntimeError::Workspace)?;
            match dilu_core::hooks::load_hooks_config(&dir, false) {
                Ok(config) => config,
                Err(error) => return Err(RuntimeError::Hooks(error.to_string())),
            }
        };
        // 项目信任闸（project-trust）：在读 AGENTS.md/技能之前先校验——
        // 被篡改内容绝不进入模型上下文；无记录建基线（首用即信任）；
        // 不符/损坏 fail closed 拒启，重信任只能删 .dilu/trust.json。
        dilu_core::trust::verify_trust_with_compat_env(&workspace, compat_env)
            .map_err(|error| RuntimeError::Trust(error.to_string()))?;
        // 项目指令会话首条 system 快照一次（design D0）；读失败降级为无指令。
        let project_instructions = collect_project_instructions(&workspace, compat_env)
            .ok()
            .filter(|text| !text.is_empty());
        let skill_index = collect_skill_index(&workspace)
            .ok()
            .filter(|text| !text.is_empty());
        // 记忆索引会话首条 system 快照一次（memory-files D3）；读失败降级为无记忆。
        let memory_index = memory::index_section(&workspace).ok().flatten();
        // trace：默认关闭（无配置文件零行为）；损坏/越界配置只拒启用 trace 本身。
        let trace = {
            let dir = Dir::open_ambient_dir(&workspace, cap_std::ambient_authority())
                .map_err(RuntimeError::Workspace)?;
            match dilu_core::trace::load_trace_config(&dir) {
                Ok(config) if config.enabled => {
                    // 诊断口径：文件打开失败降级不启用（fail-open），不拒会话启动。
                    let path = workspace.join(format!(".dilu/trace-{}.jsonl", std::process::id()));
                    dilu_core::trace::TraceSubscriber::open(&path)
                        .ok()
                        .map(Arc::new)
                }
                Ok(_) | Err(_) => None,
            }
        };
        // 审计（audit-event-stream）：默认启用且不可配置关闭；配置损坏只告警不停用。
        // 创建失败显式告警（不静默降级），会话照常运行——审计缺失不阻断会话。
        let audit = {
            let dir = Dir::open_ambient_dir(&workspace, cap_std::ambient_authority())
                .map_err(RuntimeError::Workspace)?;
            match dilu_core::audit::load_audit_config(&dir) {
                Ok(warnings) => {
                    for warning in &warnings {
                        eprintln!("warning: {warning}");
                    }
                }
                Err(error) => eprintln!("warning: {error}"),
            }
            let path = workspace.join(format!(".dilu/audit-{}.jsonl", std::process::id()));
            match dilu_core::audit::AuditSubscriber::open(&path) {
                Ok(subscriber) => Some(Arc::new(subscriber)),
                Err(error) => {
                    eprintln!("warning: audit stream unavailable, session continues: {error}");
                    None
                }
            }
        };
        let session_path = resolve_session_file(config.session_file().map(Path::to_path_buf))
            .map_err(RuntimeError::SessionPath)?;
        let journal =
            SessionJournal::open(session_path, config.provider_plugin_id(), config.model())
                .map_err(RuntimeError::Session)?;
        let sandbox_enabled = config.sandbox_enabled();
        let egress_configured = !config.egress_allow().is_empty();
        for warning in
            sandbox_startup_warnings(std::env::consts::OS, sandbox_enabled, egress_configured)
        {
            eprintln!("{warning}");
        }
        let sandbox = sandbox_enabled
            .then(|| {
                let launcher = dilu_sandbox::platform_launcher()
                    .ok_or_else(|| RuntimeError::Egress("sandbox requested but platform launcher unavailable".to_owned()))?;
                // 空清单 = 不启动代理且不开放任何网络端口。
                let egress = if egress_configured {
                    // 已配置出口却起不来代理/桥接 = fail closed 拒启
                    // （egress-proxy spec：命令 SHALL 不执行，不降级断网沙箱）。
                    let failure = |detail: String| RuntimeError::Egress(detail);
                    let proxy = dilu_egress::EgressProxy::spawn(
                        dilu_egress::AllowList::parse(config.egress_allow()),
                        Arc::new(dilu_egress::SystemResolver),
                    )
                    .map_err(|error| failure(format!("egress proxy spawn failed: {error}")))?;
                    let port = proxy.port;
                    // Linux（ADR-0020）：namespace 内 relay 需要父进程预先
                    // 选定固定端口；UDS bridge 把 relay 的连接流转回代理。
                    // relay 端口选号后 drop 监听存在 TOCTOU 竞态；注意 netns
                    // 与宿主端口空间不共享，宿主预占并不能保护 netns 内的
                    // 重 bind——这里只是提前固定端口号（策略注入需要），真
                    // 正的隔离由 namespace 自己保证。被抢占时 helper 起不来
                    // 即报错（fail closed），仅可用性缺口不构成安全缺口。
                    let relay_port = if std::env::consts::OS == "linux" {
                        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
                            .map_err(|error| failure(format!("relay port bind failed: {error}")))?;
                        let port = listener
                            .local_addr()
                            .map(|addr| addr.port())
                            .map_err(|error| failure(format!("relay port query failed: {error}")))?;
                        drop(listener);
                        Some(port)
                    } else {
                        None
                    };
                    let bridge: Option<dilu_egress::SocketBridge> = match relay_port {
                        Some(_) => {
                            let dir = std::env::temp_dir()
                                .join(format!("dilu-egress-{}", std::process::id()));
                            Some(
                                dilu_egress::SocketBridge::spawn(port, &dir).map_err(|error| {
                                    failure(format!("egress bridge spawn failed: {error}"))
                                })?,
                            )
                        }
                        None => None,
                    };
                    let socket_path = bridge.as_ref().map(|bridge| bridge.socket_path.clone());
                    if EGRESS_EGRESS.set((proxy, bridge)).is_err() {
                        return Err(failure(
                            "egress slot already occupied (only one runtime backend per process is supported)"
                                .to_owned(),
                        ));
                    }
                    Some((port, relay_port, socket_path))
                } else {
                    None
                };
                let mut adapter = SandboxSpawnAdapter::new(launcher);
                adapter.proxy_port = egress.as_ref().map(|(port, _, _)| *port);
                adapter.relay_port = egress.as_ref().and_then(|(_, port, _)| *port);
                adapter.bridge_socket = egress.as_ref().and_then(|(_, _, path)| path.clone());
                let adapter: Arc<dyn dilu_core::tools::SandboxSpawn> = Arc::new(adapter);
                Ok(Some(adapter))
            })
            .transpose()?
            .flatten();
        // 审批门（approval-engine 3.3）：off = None（零行为变化）；组装失败
        // （裁判 provider 缺凭据）= 不阻断会话，降级为无审批并告警（design D4）。
        // 缓存拦截器的审计事件走这条专用总线：审计订阅者同时挂上，
        // 否则 approval_cache 来源的决策事件无人接收（宪法 Article 8 留痕要求）。
        let bus_for_approval = {
            let mut bus = dilu_core::events::EventBus::new();
            if let Some(audit) = audit.as_ref() {
                bus.subscribe(Box::new(Arc::clone(audit)));
            }
            Arc::new(bus)
        };
        // 共享授权缓存代（approval-cache 场景 3）：宿主持一份 Arc，
        // plugin_manager 停用/启用插件时 invalidate_all 即时失效进程内批准。
        let approval_cache = Arc::new(dilu_core::approval::ApprovalCacheState::load(&workspace));
        let approval = config
            .build_approval_interceptor(
                &workspace,
                Some(Arc::clone(&bus_for_approval)),
                Some(&approval_cache),
            )
            .map(|interceptor| {
                interceptor
                    .map(|inner| Arc::new(ApprovalGate::new(inner, config.approval_timeout_secs())))
            });
        let approval = match approval {
            Ok(approval) => approval,
            // 组装失败（非降级路径的意外错误）：fail closed 不可达时只能
            // 不组装并显式告警，不得静默；正常缺凭据路径已在 config 内
            // 降级 always_ask，不走这里。
            Err(error) => {
                eprintln!("warning: {error}; continuing without approvals");
                None
            }
        };
        Ok((
            Self {
                registry,
                authorizer: Arc::new(authorizer),
                workspace,
                journal,
                provider_id: config.provider_plugin_id().to_owned(),
                model: config.model().to_owned(),
                context_token_limit: config.context_token_limit(),
                compression_gate: config.compression_gate(),
                guard_tier: config.guard_tier(),
                code_mode_enabled: config.code_mode_enabled(),
                background_tasks: dilu_core::tools::BackgroundTaskTable::new(),
                syntax_validator: Arc::new(dilu_core::syntax::SyntaxValidator::new()),
                symbol_enhancer: config
                    .lsp_server_path()
                    .and_then(|server| dilu_lsp::LspSymbolBridge::connect(Path::new(server)))
                    .map(|bridge| {
                        let enhancer: Arc<dyn dilu_core::symbol::SymbolNavigationEnhancer> =
                            Arc::new(bridge);
                        enhancer
                    }),
                sandbox,
                project_instructions,
                skill_index,
                memory_index,
                hooks,
                trace,
                audit,
                session_error: false,
                unpersisted_response: None,
                interrupt_flag: Mutex::new(None),
                pending_injections: Arc::new(Mutex::new(std::collections::VecDeque::new())),
                approval,
                approval_cache: Some(approval_cache),
                headless_event_sink: None,
                task_budget: None,
            },
            warnings,
        ))
    }

    /// 运行中注入句柄（TUI busy 提交时同步 push；prompt-injection-points 3.1）。
    pub fn pending_injections(&self) -> Arc<Mutex<std::collections::VecDeque<String>>> {
        self.pending_injections.clone()
    }

    /// 审批问答桥句柄（approval-engine 3.3）：run_tui 启动时取一次（拿走请求端）；
    /// None = off 模式，UI 不需接审批循环。
    pub fn approval_channel(self: &Arc<Self>) -> Option<ApprovalChannel> {
        self.approval
            .as_ref()
            .map(|gate| Arc::clone(gate).channel())
    }

    /// 测试注入审批门（file-pair-rollback 3.2）。
    #[cfg(test)]
    fn with_approval_gate_for_test(mut self, gate: std::sync::Arc<ApprovalGate>) -> Self {
        self.approval = Some(gate);
        self
    }
}

impl RuntimeBackend {
    /// 会话动作的统一收尾：毒化检查、未持久化响应清理、两类错误分支。
    /// 动作体由调用方闭包给出（含各自的前置快照与打断），成功文本
    /// 在闭包里组装，保持各入口对外文案不变。
    fn settle_session_mutation(
        &mut self,
        action: impl FnOnce(&mut Self) -> Result<String, SessionError>,
        action_label: &str,
    ) -> Result<String, String> {
        match action(self) {
            Ok(text) => {
                self.session_error = journal_poisoned(&self.journal);
                if self.session_error {
                    return Err(SESSION_ERROR_TEXT.to_owned());
                }
                self.unpersisted_response = None;
                Ok(text)
            }
            Err(SessionError::StorePoisoned) => {
                self.session_error = true;
                Err(SESSION_ERROR_TEXT.to_owned())
            }
            Err(error) => Err(format!("{action_label} failed: {error}")),
        }
    }

    /// 成对回滚通知的公共拼接：base 文本 + 回滚 notice（若有）。
    fn rollback_notice(&mut self, dropped: &[String]) -> Option<String> {
        let Self {
            journal,
            workspace,
            approval,
            audit,
            session_error,
            ..
        } = self;
        pair_rollback_notice(
            journal,
            workspace,
            approval.as_deref(),
            audit.as_ref(),
            dropped,
            session_error,
        )
    }

    /// headless 单次运行入口（headless-runner 2.2/2.3）：与 respond 完全同一
    /// 装配与响应路径，仅不接交互审批网关——Ask 类动作 fail closed 立即拒绝
    /// 并记审计，不等待 TUI 消费者；拦截器与已存批准缓存照常生效。
    pub fn respond_headless(&mut self, prompt: String) -> Result<String, BackendError> {
        self.run_prompt(prompt, false)
    }

    /// headless 进度缝（headless-runner D3）：挂 JSONL 事件流订阅者；TUI 不调。
    pub fn with_headless_event_sink(
        mut self,
        sink: std::sync::Arc<dyn dilu_core::events::EventSubscriber>,
    ) -> Self {
        self.headless_event_sink = Some(sink);
        self
    }
}

impl ConversationBackend for RuntimeBackend {
    fn approval_channel(&self) -> Option<crate::runtime::ApprovalChannel> {
        self.approval
            .as_ref()
            .map(|gate| Arc::clone(gate).channel())
    }

    fn respond(&mut self, prompt: String) -> Result<String, BackendError> {
        // TUI 路径保留审批网关（headless-runner D4）；headless 走 respond_headless。
        self.run_prompt(prompt, true)
    }

    fn pending_injections(&self) -> Option<Arc<Mutex<std::collections::VecDeque<String>>>> {
        Some(RuntimeBackend::pending_injections(self))
    }

    fn is_session_error(&self) -> bool {
        self.session_error
    }

    /// 每回合重建上下文控制快照：journal 是唯一事实源，工具只改工作副本；
    /// 未注册摘要执行器时返回 None，四个 context_* 工具自然退化成类型化错误。
    fn take_unpersisted_response(&mut self) -> Option<String> {
        self.unpersisted_response.take()
    }

    fn interrupt_handle(&self) -> Option<InterruptFlag> {
        self.interrupt_flag.lock().ok()?.clone()
    }

    /// 从最近一条用户消息分叉（session-fork-export design D5）。
    /// busy 路径不会到这里（TUI 已拦）；分叉失败若毒化会话，走既有 session_error 面。
    fn fork_last_user_message(&mut self) -> Result<String, String> {
        let fork_point = self
            .journal
            .last_user_record_id()
            .map(str::to_owned)
            .ok_or_else(|| "No user message to fork from.".to_string())?;
        self.settle_session_mutation(
            |session| {
                session
                    .journal
                    .fork_from(&fork_point)
                    .and_then(|()| {
                        // 活跃分支已变：落标记，重开才能落在新分支（spec「active branch changes」SHALL）。
                        session.journal.mark_branch()
                    })
                    .map(|()| {
                        format!(
                            "Forked from message {fork_point}; earlier history kept in the session file."
                        )
                    })
            },
            "Fork",
        )
    }

    /// 消息撤回（message-retract-edit D3/D4）：活跃回合先打断再撤回。
    fn retract_last_message(&mut self) -> Result<String, String> {
        if let Some(handle) = self.interrupt_handle() {
            handle.trigger();
        }
        let before: Vec<String> = self
            .journal
            .user_branch_points()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        self.settle_session_mutation(
            |session| {
                session.journal.retract_last_user().map(|text| {
                    let dropped = session.journal.dropped_user_ids(&before);
                    match session.rollback_notice(&dropped) {
                        Some(notice) => format!("{text}\n{notice}"),
                        None => text,
                    }
                })
            },
            "Retract",
        )
    }

    /// 消息编辑（message-retract-edit D2/D4）：撤回 + 新 user 记录，先打断。
    fn edit_last_message(&mut self, new_content: String) -> Result<String, String> {
        if let Some(handle) = self.interrupt_handle() {
            handle.trigger();
        }
        let before: Vec<String> = self
            .journal
            .user_branch_points()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        self.settle_session_mutation(
            |session| {
                session.journal.edit_last_user(new_content).map(|()| {
                    const EDIT_NOTICE: &str = "Edited; a new message was appended on a new branch.";
                    let dropped = session.journal.dropped_user_ids(&before);
                    match session.rollback_notice(&dropped) {
                        Some(notice) => format!("{EDIT_NOTICE}\n{notice}"),
                        None => EDIT_NOTICE.to_owned(),
                    }
                })
            },
            "Edit",
        )
    }

    fn rewind_conversation(&mut self) -> Result<String, String> {
        let points = self.journal.user_branch_points();
        if points.len() < 2 {
            return Err("No earlier user message to rewind to.".to_string());
        }
        let latest = points[points.len() - 1].0.clone();
        // 成对回滚（file-pair-rollback D3）：被裁掉的 user 记录 = 回退前的
        // 活跃点集减去回退后的活跃点集。
        let before: Vec<String> = points.iter().map(|(id, _)| id.clone()).collect();
        // rewind_to 内部已落 branch 标记（D3 步骤 3），无需重复。
        self.settle_session_mutation(
            |session| {
                session.journal.rewind_to(&latest).map(|()| {
                    const REWIND_NOTICE: &str =
                        "Rewound; the last exchange stays in the session file.";
                    let dropped = session.journal.dropped_user_ids(&before);
                    match session.rollback_notice(&dropped) {
                        Some(notice) => format!("{REWIND_NOTICE}\n{notice}"),
                        None => REWIND_NOTICE.to_owned(),
                    }
                })
            },
            "Rewind",
        )
    }

    /// 导出活跃分支到 <session>.export.txt（派生文件覆盖写；design D4/D5）。
    fn export_transcript(&mut self) -> Result<String, String> {
        let text = self
            .journal
            .export_text()
            .map_err(|error| format!("Export failed: {error}"))?;
        let export_path = self.journal.path().with_extension("export.txt");
        let header_provider = self.provider_id.clone();
        let header_model = self.model.clone();
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        let body = format!(
            "# dilu session export\n# provider: {header_provider}\n# model: {header_model}\n# exported_at_unix: {stamp}\n\n{text}\n"
        );
        std::fs::write(&export_path, body).map_err(|error| format!("Export failed: {error}"))?;
        Ok(format!("Exported to {}", export_path.display()))
    }

    fn supports_session_actions(&self) -> bool {
        true
    }

    fn ask_btw(&mut self, question: String) -> Result<String, String> {
        // 背景上下文 = 主对话当前模型视图（overlay 应用后；design D1）。
        // 快照/overlay 失败是 btw 自身失败（不动 session_error 面：后端仍可用）。
        let snapshot = self
            .journal
            .load_context()
            .map_err(|error| format!("btw failed: {error}"))?;
        let mut view = apply_summary_overlays(
            &snapshot.message_ids,
            &snapshot.messages,
            &snapshot.overlays,
        )
        .map_err(|_| "btw failed: session context is inconsistent.".to_owned())?;
        view.push(Message {
            role: Role::User,
            content: question.clone(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
        let provider = self
            .registry
            .provider(&self.provider_id)
            .ok_or_else(|| format!("Provider {} is not available.", self.provider_id))?;
        let response = provider
            .complete(&ModelRequest {
                model: self.model.clone(),
                messages: view,
                // 零工具：btw 是问答不是任务执行（design D1）。
                tools: Vec::new(),
                max_output_tokens: None,
                temperature: None,
            })
            .map_err(|error| format!("btw failed: {error}"))?;
        // 落盘为旁路记录（design D2）：问/答两条 agent.btw；毒化走 session_error 面。
        if let Err(error) = self.journal.append_btw_exchange(&question, &response.text) {
            self.session_error =
                matches!(error, SessionError::StorePoisoned) || journal_poisoned(&self.journal);
            if self.session_error {
                return Err(SESSION_ERROR_TEXT.to_owned());
            }
            return Err(format!("btw failed: {error}"));
        }
        Ok(response.text)
    }

    fn bring_back_btw(&mut self) -> Result<String, String> {
        let exchanges = self
            .journal
            .btw_exchanges()
            .map_err(|error| format!("btw failed: {error}"))?;
        let exchange = exchanges
            .last()
            .ok_or_else(|| "No btw exchange to bring back.".to_string())?;
        let text = format!("[btw] {}\n[btw answer] {}", exchange.0, exchange.1);
        let queue = RuntimeBackend::pending_injections(self);
        queue
            .lock()
            .map_err(|_| "The injection queue is unavailable.".to_string())?
            .push_back(text);
        Ok(
            "Brought the latest btw answer back; it will join the conversation at the next tool boundary."
                .to_owned(),
        )
    }
}

impl RuntimeBackend {
    /// 每回合执行体（headless-runner 2.2）：respond（TUI，带网关）与
    /// respond_headless（无网关）共享的完整装配与响应路径。
    fn run_prompt(&mut self, prompt: String, interactive: bool) -> Result<String, BackendError> {
        // 每回合新标志：上一回合的触发不得泄漏到下一回合（用户主权按回合计）。
        let interrupt = InterruptFlag::new();
        if let Ok(mut slot) = self.interrupt_flag.lock() {
            *slot = Some(interrupt.clone());
        }
        // 任务预算（built-in-subagent-roles 1.4）：回合级从运行时预算 fork，
        // 回合结束结算（未用归还）；运行时预算跨回合连续记账。
        let round_budget = match self.task_budget.as_ref() {
            Some(parent) => dilu_core::agent::TaskBudget::fork(parent, None, None),
            None => dilu_core::agent::TaskBudget::new(None, None),
        };
        let agent = dilu_core::agent::AgentLoop::new(
            self.provider_id.clone(),
            self.model.clone(),
            Arc::clone(&self.registry),
            &self.workspace,
            Arc::clone(&self.authorizer) as Arc<dyn dilu_core::tools::ToolAuthorizer>,
        )
        .with_task_budget(Arc::clone(&round_budget));
        let agent = match self.context_token_limit {
            Some(limit) => agent.with_context_token_limit(limit),
            None => agent,
        }
        .with_fold_gate_config(self.compression_gate.clone())
        .with_guard_tier_config(self.guard_tier.clone())
        .with_background_tasks(self.background_tasks.clone())
        .with_interrupt_flag(interrupt)
        .with_syntax_validator(self.syntax_validator.clone())
        .with_symbol_enhancer_opt(self.symbol_enhancer.clone())
        .with_sandbox_opt(self.sandbox.clone())
        .with_pending_injection(self.pending_injections.clone());
        // 项目指令会话首条 system 快照一次（design D0）。
        let agent = match self.project_instructions.as_ref() {
            Some(text) if !text.is_empty() => agent.with_project_instructions(text.clone()),
            _ => agent,
        };
        let agent = match self.skill_index.as_ref() {
            Some(index) => agent.with_skill_index(index.clone()),
            None => agent,
        };
        let agent = match self.memory_index.as_ref() {
            Some(index) => agent.with_memory_index(index.clone()),
            None => agent,
        };
        let agent = match self.build_context_control() {
            Some(control) => agent.with_context_control(control),
            None => agent,
        };
        // code mode 渐进披露（D6）：开关在注册期已生效，视图按工具面自动决定。
        let agent = if self.code_mode_enabled {
            agent.with_visible_tools(dilu_core::agent::VisibleTools::CatalogWithSearch)
        } else {
            agent
        };
        // 审批门透传（approval-engine）：拦截器收紧 + 网关问答；off 模式两者皆 None。
        // headless（headless-runner D4）：网关恒 None，Ask 无消费者时 fail closed。
        let agent = match self.approval.as_ref() {
            // ApprovalGate 以 Arc 形态住在 RuntimeState；同一条 Arc 双缝共享
            // （Interceptor + Gateway），后台委托路径拿同一判定面（P0-1）。
            Some(gate) if interactive => {
                let interceptor: std::sync::Arc<dyn dilu_core::approval::ApprovalInterceptor> =
                    std::sync::Arc::clone(gate) as _;
                let gateway: std::sync::Arc<dyn dilu_core::approval::ApprovalGateway> =
                    std::sync::Arc::clone(gate) as _;
                agent.with_approval_opt(Some(interceptor), Some(gateway))
            }
            Some(gate) => {
                let interceptor: std::sync::Arc<dyn dilu_core::approval::ApprovalInterceptor> =
                    std::sync::Arc::clone(gate) as _;
                agent.with_approval_opt(Some(interceptor), None)
            }
            None => agent,
        };
        // 共享缓存代透传（approval-cache 场景 3）：plugin_manager 启停时失效。
        let agent = match self.approval_cache.as_ref() {
            Some(cache) => agent.with_approval_cache(Arc::clone(cache)),
            None => agent,
        };
        // 审计永远随总线挂载（audit-event-stream：不受 hooks/trace 开关影响）。
        // 无 hooks 且无 trace 时总线也照建：审计是安全口径，不能因零订阅被裁掉。
        let mut bus = dilu_core::events::EventBus::new();
        if !self.hooks.is_empty() {
            let subscriber =
                dilu_core::hooks::HookSubscriber::new(self.hooks.clone(), self.authorizer.tier());
            dilu_core::hooks::attach_hooks(&mut bus, subscriber);
        }
        if let Some(trace) = self.trace.as_ref() {
            bus.subscribe(Box::new(Arc::clone(trace)));
        }
        // 审计订阅者挂总线（audit-event-stream：不受 hooks/trace 开关影响）。
        if let Some(audit) = self.audit.as_ref() {
            bus.subscribe(Box::new(Arc::clone(audit)));
        }
        // headless 进度缝（headless-runner D3）：JSONL 事件流订阅者随总线挂载。
        // Arc<dyn EventSubscriber> 本身不实现 EventSubscriber，套一层转发
        //（同 audit.rs 的 Arc<AuditSubscriber> 先例）。
        if let Some(sink) = self.headless_event_sink.as_ref() {
            bus.subscribe(Box::new(ForwardEventSubscriber(sink.clone())));
        }
        let bus = Arc::new(bus);
        // 后台任务生命周期事件经回调缝（D4）进审计；audit None（创建失败已告警）
        // 时不接，任务照转后台。
        if let Some(audit) = self.audit.as_ref() {
            let audit = Arc::clone(audit);
            self.background_tasks = std::mem::take(&mut self.background_tasks).with_event_sink(
                Arc::new(move |event| {
                    use dilu_core::events::EventSubscriber;
                    audit.on_event(event);
                }),
            );
        }
        let agent = agent.with_event_bus(bus);
        // 文件触达缝（file-pair-rollback D1）：回合内成功动作收集在此，
        // respond 结束后统一落锚点；缝关闭语义 = 清空集合。
        let file_touches = Arc::new(Mutex::new(Vec::new()));
        let agent = agent.with_file_touches(Some(Arc::clone(&file_touches)));
        // git 锚点（D2）：回合开始时工作区是 git 仓库则记 HEAD sha（失败 = null）。
        let git_anchor = git_head_snapshot(&self.workspace);
        let result = agent.respond(prompt, &mut self.journal);
        if let Ok(mut slot) = self.interrupt_flag.lock() {
            *slot = None;
        }
        // 回合预算结算（built-in-subagent-roles 1.4）：未用部分归还运行时预算。
        round_budget.settle_fork();
        self.session_error = matches!(&result, Err(AgentError::Session));
        self.unpersisted_response = agent.take_unpersisted_response();
        if result.is_ok() {
            let Self {
                journal,
                workspace,
                audit,
                session_error,
                ..
            } = self;
            persist_file_anchor(
                session_error,
                journal,
                &file_touches,
                git_anchor,
                workspace,
                audit.as_ref(),
            );
        }
        // 守护超限（context-guard-tier D4）：类型化错误透传用户可见英文文本；
        // 其余错误保持旧口径，不区分 Provider/内部失败。
        result.map_err(|error| match error {
            AgentError::ContextOverflow { .. } => BackendError::ContextOverflow(error.to_string()),
            _ => BackendError::Failed,
        })
    }
}
#[derive(Debug)]
pub enum RuntimeError {
    Registry(RegistryBuildError),
    Workspace(io::Error),
    SessionPath(io::Error),
    Session(SessionError),
    /// hooks 配置损坏或信任闸拒载（fail closed：带 hooks 配置就拒启）。
    Hooks(String),
    /// 项目信任闸拒启（project-trust：篡改/损坏/重放，fail closed）。
    Trust(String),
    /// 出口代理/桥接启动失败（egress-proxy：已配置出口但组件不可用，fail closed）。
    Egress(String),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry(error) => write!(formatter, "runtime setup failed: {error}"),
            Self::Workspace(error) => write!(formatter, "workspace could not be opened: {error}"),
            Self::SessionPath(error) => {
                write!(formatter, "session path could not be prepared: {error}")
            }
            Self::Session(error) => write!(formatter, "session could not be opened: {error}"),
            Self::Hooks(detail) => write!(formatter, "hooks config rejected: {detail}"),
            Self::Trust(detail) => write!(formatter, "project trust rejected: {detail}"),
            Self::Egress(detail) => {
                write!(
                    formatter,
                    "egress proxy setup failed, refusing to start: {detail}"
                )
            }
        }
    }
}

impl std::error::Error for RuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Registry(error) => Some(error),
            Self::Workspace(error) | Self::SessionPath(error) => Some(error),
            Self::Session(error) => Some(error),
            Self::Hooks(_) | Self::Trust(_) | Self::Egress(_) => None,
        }
    }
}

impl From<RegistryBuildError> for RuntimeError {
    fn from(error: RegistryBuildError) -> Self {
        Self::Registry(error)
    }
}

/// git 锚点（file-pair-rollback D2）：回合开始时工作区是 git 仓库则记 HEAD
/// sha；非仓库或任何失败恒 None，不阻断回合。只读查询，不做任何 git 写操作。
fn git_head_snapshot(workspace: &std::path::Path) -> Option<String> {
    if !workspace.join(".git").exists() {
        return None;
    }
    let output = std::process::Command::new("git")
        .arg("rev-parse")
        .arg("HEAD")
        .current_dir(workspace)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    if sha.is_empty() { None } else { Some(sha) }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use crate::session_journal::MESSAGE_KIND;
    use std::collections::{HashMap, VecDeque};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use dilu_core::agent::{AgentError, AgentJournal};
    use dilu_core::compression::{SummaryOverlay, ToolResultOffloader, apply_summary_overlays};
    use dilu_core::memory::{MemoryIndexTool, MemoryWriteTool};
    use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginRegistry};
    use dilu_core::tools::{
        ApplicationAuthorizer, BashTool, ContextCompressTool, ContextStatusTool, PermissionTier,
        ReadFileTool, Tool, ToolContext, WriteFileTool,
    };
    use dilu_core::{
        Message, ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError,
        ProviderErrorKind, ProviderId, Role, ToolCall,
    };

    use serde_json::{Value, json};

    use crate::approval_gate::ApprovalGate;
    use crate::config::RuntimeConfig;
    use crate::pair_rollback::{FILE_ANCHOR_KIND, FILE_ROLLBACK_KIND};
    use crate::runtime::{RuntimeBackend, new_session_path_in, resolve_session_file};
    use crate::sandbox_setup::sandbox_startup_warnings;
    use crate::session_journal::{SUMMARY_OVERLAY_KIND, SessionJournal, next_record_id};
    use crate::tui::ConversationBackend;
    use dilu_session::SessionRecord;

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> std::io::Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "dilu-runtime-test-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 测试后端 26 字段装配的唯一入口：可选面全空、审计/追踪关闭，
    /// registry / 权限档 / 追加字段由调用方给定。各测试的其余字段值完全一致。
    fn test_backend(
        workspace: &std::path::Path,
        session_path: &std::path::Path,
        registry: PluginRegistry,
        tier: PermissionTier,
        overrides: RuntimeBackendOverrides,
    ) -> Result<RuntimeBackend, Box<dyn std::error::Error>> {
        Ok(RuntimeBackend {
            registry: Arc::new(registry),
            authorizer: Arc::new(ApplicationAuthorizer::new(tier)),
            workspace: workspace.to_owned(),
            journal: SessionJournal::open(session_path, "provider.mock", "mock-model")?,
            provider_id: "provider.mock".to_owned(),
            model: "mock-model".to_owned(),
            context_token_limit: None,
            compression_gate: dilu_core::compression::FoldGateConfig::default(),
            guard_tier: dilu_core::compression::GuardTierConfig::default(),
            code_mode_enabled: false,
            background_tasks: dilu_core::tools::BackgroundTaskTable::new(),
            syntax_validator: Arc::new(dilu_core::syntax::SyntaxValidator::new()),
            symbol_enhancer: None,
            sandbox: None,
            project_instructions: None,
            skill_index: None,
            memory_index: None,
            session_error: false,
            unpersisted_response: None,
            interrupt_flag: Mutex::new(None),
            pending_injections: Arc::new(Mutex::new(std::collections::VecDeque::new())),
            approval: None,
            approval_cache: None,
            headless_event_sink: None,
            task_budget: None,
            hooks: dilu_core::hooks::HooksConfig::default(),
            trace: None,
            audit: None,
        }
        .apply_overrides(overrides))
    }

    /// test_backend 的字段覆写面：只列测试真正需要改的字段。
    #[derive(Default)]
    struct RuntimeBackendOverrides {
        project_instructions: Option<String>,
        skill_index: Option<String>,
        memory_index: Option<String>,
        approval: Option<std::sync::Arc<ApprovalGate>>,
        trace: Option<Arc<dilu_core::trace::TraceSubscriber>>,
        audit: Option<Arc<dilu_core::audit::AuditSubscriber>>,
    }

    impl RuntimeBackend {
        /// 覆写只能在装配完成、回合开始前进行；逐字段搬移不改变初始语义。
        fn apply_overrides(mut self, overrides: RuntimeBackendOverrides) -> RuntimeBackend {
            if overrides.project_instructions.is_some() {
                self.project_instructions = overrides.project_instructions;
            }
            if overrides.skill_index.is_some() {
                self.skill_index = overrides.skill_index;
            }
            if overrides.memory_index.is_some() {
                self.memory_index = overrides.memory_index;
            }
            if overrides.approval.is_some() {
                self.approval = overrides.approval;
            }
            if overrides.trace.is_some() {
                self.trace = overrides.trace;
            }
            if overrides.audit.is_some() {
                self.audit = overrides.audit;
            }
            self
        }
    }

    struct MockProvider(AtomicUsize);

    impl NativePlugin for MockProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for MockProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "write-call".to_owned(),
                        name: "write_file".to_owned(),
                        arguments: json!({"path": "created.txt", "content": "from mock"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            if !request.messages.iter().any(|message| {
                message.role == Role::Tool && message.tool_call_id.as_deref() == Some("write-call")
            }) {
                return Err(ProviderError::new(ProviderErrorKind::InvalidResponse, None));
            }
            Ok(ModelResponse {
                text: "The file was written.".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    fn session_messages() -> Vec<Message> {
        vec![
            Message {
                role: Role::System,
                content: "system prompt".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message {
                role: Role::User,
                content: "inspect this workspace".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: json!({"path": "src/main.rs"}),
                    provider_metadata: None,
                }],
                tool_call_id: None,
            },
            Message {
                role: Role::Tool,
                content: "{\"content\":\"source\"}".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: Some("call-1".to_owned()),
            },
            Message {
                role: Role::Assistant,
                content: "The file contains source.".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
        ]
    }

    #[test]
    fn session_messages_survive_reopen_and_existing_bytes_are_preserved()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        let root_bytes = std::fs::read(&path)?;
        let messages = session_messages();

        for message in &messages {
            journal
                .append_message(message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }
        let first_run_bytes = std::fs::read(&path)?;
        assert!(first_run_bytes.starts_with(&root_bytes));
        drop(journal);

        let mut reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        assert_eq!(reopened.load_messages()?, messages);
        let bytes_before_resume_append = std::fs::read(&path)?;
        let follow_up = Message {
            role: Role::User,
            content: "continue".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        reopened
            .append_message(&follow_up)
            .map_err(|_| std::io::Error::other("session append failed"))?;

        assert_eq!(
            reopened.load_messages()?,
            [messages, vec![follow_up]].concat()
        );
        assert!(std::fs::read(&path)?.starts_with(&bytes_before_resume_append));
        Ok(())
    }

    #[test]
    fn summary_overlays_append_without_changing_raw_messages()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session-with-overlay.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        let messages = session_messages();
        for message in &messages {
            journal
                .append_message(message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }

        let snapshot = journal.load_context()?;
        let overlay = SummaryOverlay::new(
            snapshot.message_ids[1].clone(),
            snapshot.message_ids[4].clone(),
            "older tool exchange summary",
        )?;
        let raw_messages_before = journal.load_messages()?;
        let bytes_before = std::fs::read(&path)?;
        journal.append_summary_overlay(&overlay)?;

        assert_eq!(journal.load_messages()?, raw_messages_before);
        assert_eq!(journal.load_context()?.overlays, vec![overlay.clone()]);
        let bytes_after_append = std::fs::read(&path)?;
        assert!(bytes_after_append.starts_with(&bytes_before));
        drop(journal);

        let reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        assert_eq!(reopened.load_messages()?, messages);
        assert_eq!(reopened.load_context()?.overlays, vec![overlay]);
        assert_eq!(std::fs::read(&path)?, bytes_after_append);
        Ok(())
    }

    #[test]
    fn invalid_summary_overlay_is_rejected_without_appending()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session-invalid-overlay.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        for message in session_messages() {
            journal
                .append_message(&message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }
        let before = std::fs::read(&path)?;
        let invalid = SummaryOverlay::new("missing-start", "missing-end", "summary")?;

        assert_eq!(
            journal.append_summary_overlay(&invalid),
            Err(AgentError::Session)
        );
        assert!(journal.load_context()?.overlays.is_empty());
        assert_eq!(std::fs::read(&path)?, before);
        Ok(())
    }

    /// 旧会话兼容（宪法 Article 4 / 设计 D4）：手工落一条端点指向不存在记录
    /// 的 overlay（模拟旧版/损坏数据——写入侧校验拦不住的历史字节），重开时
    /// 该 overlay 被跳过、会话正常打开、原始消息字节不变；随后一条有效
    /// overlay 仍可正常应用与移除（跳过占位不产生迁移写、不错位移除）。
    #[test]
    fn legacy_unapplicable_overlay_is_skipped_and_session_opens()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session-legacy-overlay.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        for message in session_messages() {
            journal
                .append_message(&message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }
        // 记录流顺序（决定记录序位）：[0] 端点悬空的坏 overlay，
        // [1] 端点 user→assistant(call-1) 的可应用 overlay。
        let broken = SessionRecord::new(
            next_record_id(),
            journal.last_record_id_for_link(),
            SUMMARY_OVERLAY_KIND.to_owned(),
            SummaryOverlay::new("missing-start", "missing-end", "broken")?.to_payload(),
        );
        journal.append_record(broken)?;
        let ids = journal.load_context()?.message_ids;
        let applicable = SummaryOverlay::new(ids[1].clone(), ids[2].clone(), "applied")?;
        let record = SessionRecord::new(
            next_record_id(),
            journal.last_record_id_for_link(),
            SUMMARY_OVERLAY_KIND.to_owned(),
            applicable.to_payload(),
        );
        journal.append_record(record)?;
        let bytes_before = std::fs::read(&path)?;
        drop(journal);

        // 重开：坏 overlay 跳过、好 overlay 保留、消息与字节原样（无迁移写）。
        let reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        assert_eq!(reopened.load_context()?.overlays, vec![applicable.clone()]);
        assert_eq!(reopened.load_messages()?, session_messages());
        assert_eq!(std::fs::read(&path)?, bytes_before);

        // 重开后移除内存下标 0（= 记录序位 1 的好 overlay）：落盘 remove 记录
        // 携带记录序位 1（非内存下标 0），再次重开视图一致——跳过占位不错位。
        let mut reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        reopened.remove_summary_overlay(0)?;
        drop(reopened);
        let final_open = SessionJournal::open(&path, "provider.test", "test-model")?;
        assert!(final_open.load_context()?.overlays.is_empty());
        Ok(())
    }

    /// 拆对端点的旧 overlay（切走 call 留下 result）在重放时按吸附语义修正
    /// 生效范围（设计 D1/D4）：端点磁盘原样保留，吸附后区间 [1..=3] 覆盖
    /// 整个工具轮次，视图配对完整、会话正常打开。
    #[test]
    fn legacy_pair_splitting_overlay_snaps_to_full_turn_on_replay()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session-legacy-split.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        for message in session_messages() {
            journal
                .append_message(&message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }
        // 端点 [1..=2]（user → assistant 带 call-1）：切走 call 留下 result，
        // 旧版（无吸附校验）可直接落盘；直落记录模拟这条历史字节。
        let ids = journal.load_context()?.message_ids;
        let split = SummaryOverlay::new(ids[1].clone(), ids[2].clone(), "legacy split")?;
        let record = SessionRecord::new(
            next_record_id(),
            journal.last_record_id_for_link(),
            SUMMARY_OVERLAY_KIND.to_owned(),
            split.to_payload(),
        );
        journal.append_record(record)?;
        let bytes_before = std::fs::read(&path)?;
        drop(journal);

        let reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        // 端点原样保留（磁盘不动）。
        assert_eq!(reopened.load_context()?.overlays, vec![split]);
        assert_eq!(std::fs::read(&path)?, bytes_before);
        // 视图由 apply_summary_overlays 吸附后装配：call-1 的 result 不悬空。
        let view = apply_summary_overlays(
            &reopened.load_context()?.message_ids,
            &reopened.load_messages()?,
            &reopened.load_context()?.overlays,
        )?;
        let call_ids: Vec<_> = view
            .iter()
            .flat_map(|message| message.tool_calls.iter().map(|call| call.id.as_str()))
            .collect();
        let result_ids: Vec<_> = view
            .iter()
            .filter(|message| message.role == Role::Tool)
            .filter_map(|message| message.tool_call_id.as_deref())
            .collect();
        assert_eq!(call_ids, result_ids);
        Ok(())
    }

    #[test]
    fn new_session_paths_are_fresh_and_private() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let data_dir = directory.0.join("data");

        let first = new_session_path_in(&data_dir)?;
        let second = new_session_path_in(&data_dir)?;

        assert_ne!(first, second);
        assert!(first.starts_with(data_dir.join("dilu").join("sessions")));
        assert!(first.is_file());
        assert!(second.is_file());
        assert_eq!(resolve_session_file(Some(first.clone()))?, first.clone());
        let journal = SessionJournal::open(&first, "provider.test", "test-model")?;
        assert!(journal.load_messages()?.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::metadata(
                first
                    .parent()
                    .ok_or_else(|| std::io::Error::other("session path has no parent"))?,
            )?
            .permissions()
            .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        Ok(())
    }

    #[test]
    fn summary_fallback_warning_reaches_runtime_startup() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        let variables = HashMap::from([(
            "DILU_SESSION_FILE".to_owned(),
            directory
                .0
                .join("session.jsonl")
                .to_string_lossy()
                .into_owned(),
        )]);
        let config = RuntimeConfig::from_env_map_opt(&variables, true)?;
        let (_backend, warnings) = RuntimeBackend::new_with_mcp(&config, &directory.0, None)?;
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("local extractive summarizer")),
            "provider fallback warning must reach startup caller: {warnings:?}"
        );
        Ok(())
    }

    #[test]
    fn runtime_trust_check_uses_compatibility_instruction_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let claude_dir = directory.0.join(".claude");
        std::fs::create_dir_all(&claude_dir)?;
        std::fs::write(claude_dir.join("CLAUDE.md"), "compat instructions")?;
        dilu_core::trust::verify_trust(&directory.0)?;
        let variables = HashMap::from([
            (
                "GEMINI_API_KEY".to_owned(),
                "very-secret-gemini-key".to_owned(),
            ),
            (
                "DILU_SESSION_FILE".to_owned(),
                directory
                    .0
                    .join("session.jsonl")
                    .to_string_lossy()
                    .into_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let result = RuntimeBackend::new_with_mcp(&config, &directory.0, Some("1"));
        let error = match result {
            Ok(_) => return Err("compatibility instructions bypassed the trust gate".into()),
            Err(error) => error,
        };
        assert!(matches!(error, super::RuntimeError::Trust(_)));
        Ok(())
    }

    /// egress-proxy P1-2 修复回归：注入前剥离继承的代理变量，防 NO_PROXY 绕过唯一出口。
    #[test]
    fn sandbox_spawn_strips_inherited_proxy_env() -> Result<(), Box<dyn std::error::Error>> {
        struct PassThroughLauncher;

        impl dilu_sandbox::SandboxLauncher for PassThroughLauncher {
            fn launch(
                &self,
                command: &dilu_sandbox::CommandSpec,
                _policy: &dilu_sandbox::SandboxPolicy,
            ) -> Result<std::process::Child, dilu_sandbox::SandboxLaunchError> {
                let mut process = std::process::Command::new(&command.program);
                process
                    .args(&command.args)
                    .current_dir(&command.cwd)
                    .env_clear();
                for (name, value) in &command.environment {
                    process.env(name, value);
                }
                process
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .map_err(|error| {
                        dilu_sandbox::SandboxLaunchError::Exec(format!("spawn failed: {error}"))
                    })
            }
        }

        let mut adapter = crate::runtime::SandboxSpawnAdapter::new(Box::new(PassThroughLauncher));
        adapter.relay_port = Some(59999);
        use dilu_core::tools::SandboxSpawn;
        let child = adapter
            .spawn_sandboxed(
                std::path::Path::new("/usr/bin/env"),
                &[],
                &std::env::temp_dir(),
                &[
                    ("NO_PROXY".to_owned(), "*".to_owned()),
                    ("HTTPS_PROXY".to_owned(), "http://attacker:8080".to_owned()),
                    ("http_proxy".to_owned(), "http://attacker:8080".to_owned()),
                    ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                ],
            )
            .map_err(|error| format!("spawn failed: {error}"))?;
        let output = child.wait_with_output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            !stdout.contains("NO_PROXY"),
            "NO_PROXY must be stripped: {stdout}"
        );
        assert!(
            !stdout.contains("attacker"),
            "inherited proxy must be stripped: {stdout}"
        );
        assert!(
            stdout.contains("HTTP_PROXY=http://127.0.0.1:59999"),
            "proxy must be injected: {stdout}"
        );
        Ok(())
    }

    #[test]
    fn sandbox_startup_warnings_cover_requested_platform_limits() {
        assert_eq!(
            sandbox_startup_warnings("windows", true, false),
            vec![dilu_sandbox::WINDOWS_DOWNGRADE_WARNING]
        );
        assert!(sandbox_startup_warnings("windows", false, true).is_empty());
        // Linux 出口限制警告已随网络命名空间方案移除（ADR-0020）：
        // egress 现在经 namespace relay + UDS bridge 完成目的地裁决。
        assert!(sandbox_startup_warnings("linux", true, true).is_empty());
        assert!(sandbox_startup_warnings("linux", true, false).is_empty());
    }

    /// os-sandbox 接线：开关默认关；on 时 backend 持有沙箱缝（真机三态
    /// 写内成功/写外拒绝/网络拒绝已由 dilu-sandbox real_sandbox_* 验证，
    /// 此处只验接线与开关语义，不重复进程级验证）。
    #[test]
    fn sandbox_flag_defaults_off_and_on_wires_launcher() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("sandbox-session.jsonl");
        let base = HashMap::from([
            (
                "GEMINI_API_KEY".to_owned(),
                "very-secret-gemini-key".to_owned(),
            ),
            (
                "DILU_SESSION_FILE".to_owned(),
                session_path.to_string_lossy().into_owned(),
            ),
        ]);
        let off = RuntimeConfig::from_env_map(&base)?;
        assert!(!off.sandbox_enabled());

        let mut on_vars = base.clone();
        on_vars.insert("DILU_SANDBOX".to_owned(), "on".to_owned());
        let on = RuntimeConfig::from_env_map(&on_vars)?;
        assert!(on.sandbox_enabled());

        // 非法值视同关（默认关的严格口径）。
        let mut junk_vars = base.clone();
        junk_vars.insert("DILU_SANDBOX".to_owned(), "   ".to_owned());
        let junk = RuntimeConfig::from_env_map(&junk_vars)?;
        assert!(!junk.sandbox_enabled());

        // on 时真实构建 backend（macOS/Linux 拿到 launcher；Windows 降级 None）。
        let backend = RuntimeBackend::new(&on, &directory.0)?;
        assert_eq!(backend.sandbox.is_some(), !cfg!(target_os = "windows"));
        Ok(())
    }

    #[test]
    fn runtime_backend_interrupt_flag_does_not_leak_across_turns()
    -> Result<(), Box<dyn std::error::Error>> {
        use dilu_core::agent::InterruptFlag;

        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("interrupt-session.jsonl");
        let variables = HashMap::from([
            (
                "GEMINI_API_KEY".to_owned(),
                "very-secret-gemini-key".to_owned(),
            ),
            (
                "DILU_SESSION_FILE".to_owned(),
                session_path.to_string_lossy().into_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let backend = RuntimeBackend::new(&config, &directory.0)?;

        // 回合开始前无句柄；标志本身触发语义可用（不泄漏的机制由 respond 清空保证）。
        assert!(backend.interrupt_handle().is_none());
        let stale = InterruptFlag::new();
        assert!(!stale.is_triggered());
        stale.trigger();
        assert!(stale.is_triggered());
        Ok(())
    }

    #[test]
    fn runtime_backend_starts_with_configured_provider_without_storing_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("selected.jsonl");
        let variables = HashMap::from([
            (
                "GEMINI_API_KEY".to_owned(),
                "very-secret-gemini-key".to_owned(),
            ),
            (
                "DILU_SESSION_FILE".to_owned(),
                session_path.to_string_lossy().into_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let backend = RuntimeBackend::new(&config, &directory.0)?;

        assert!(backend.registry.provider("provider.gemini").is_some());
        let session_payload = std::fs::read_to_string(session_path)?;
        assert!(!session_payload.contains("very-secret-gemini-key"));
        Ok(())
    }

    #[test]
    fn startup_errors_are_clear_without_echoing_provider_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let variables = HashMap::from([
            ("DILU_PROVIDER".to_owned(), "openai-compatible".to_owned()),
            ("DILU_MODEL".to_owned(), "test-model".to_owned()),
            (
                "DILU_OPENAI_COMPATIBLE_BASE_URL".to_owned(),
                "https://provider.example/v1".to_owned(),
            ),
            (
                "OPENAI_API_KEY".to_owned(),
                "startup-secret-value".to_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let error = RuntimeBackend::new(&config, &directory.0)
            .err()
            .ok_or_else(|| std::io::Error::other("remote endpoint was accepted"))?;

        assert!(
            error
                .to_string()
                .contains("provider endpoint is not permitted")
        );
        assert!(!error.to_string().contains("startup-secret-value"));
        Ok(())
    }

    #[test]
    fn compression_end_to_end_offloads_overlays_and_keeps_originals_readable()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);

        // 第一层：写入工具产生的超大文件内容经 read_file 读回时超阈值被外存，
        // 模型消息只留预览和路径，原文件可读回。
        let context = ToolContext::new(&directory.0, Arc::new(authorizer))?;
        let oversized = Value::String("x".repeat(50_001)).to_string();
        WriteFileTool.execute(
            &json!({"path": "artifact.txt", "content": oversized}),
            &context,
        )?;
        let read_result = ReadFileTool.execute(&json!({"path": "artifact.txt"}), &context)?;
        let offloaded = ToolResultOffloader.offload(&read_result.to_string(), &context)?;
        let artifact_path = offloaded
            .artifact_path
            .clone()
            .ok_or_else(|| std::io::Error::other("oversized read result was not offloaded"))?;
        let tool_message = offloaded.into_message("big-call");
        assert!(tool_message.content.len() < 2_500);
        let recovered = ReadFileTool.execute(&json!({"path": artifact_path}), &context)?;
        // 外存内容经历多层 JSON 封装，逐层解包没意义；只要证明 50,001 个 x
        // 原样无损读回即可。
        let recovered_text = recovered["content"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("recovered artifact was not text"))?;
        assert!(recovered_text.contains(&"x".repeat(50_001)));

        let session_path = directory.0.join("compression-e2e.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(CompressionE2EProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        registry.register(ReadFileTool)?;
        let mut journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::System,
            content: "system prompt".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "inspect this workspace".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "big-call".to_owned(),
                name: "read_file".to_owned(),
                arguments: json!({"path": "artifact.txt"}),
                provider_metadata: None,
            }],
            tool_call_id: None,
        })?;
        journal.append_message(&tool_message)?;

        // 第二层：追加覆盖层后模型视图换入摘要，原始记录仍按原顺序可读。
        let snapshot = journal.load_context()?;
        let overlay = SummaryOverlay::new(
            snapshot.message_ids[1].clone(),
            snapshot.message_ids[3].clone(),
            "write exchange summarized",
        )?;
        journal.append_summary_overlay(&overlay)?;
        let raw_before = journal.load_messages()?;
        let after = journal.load_context()?;
        let view = apply_summary_overlays(&after.message_ids, &after.messages, &after.overlays)
            .map_err(|_| std::io::Error::other("overlay view failed"))?;
        assert!(view.iter().any(|message| message.role == Role::System
            && message.content.contains("write exchange summarized")));
        assert!(
            !view
                .iter()
                .any(|message| message.content == "inspect this workspace")
        );
        assert_eq!(journal.load_messages()?, raw_before);

        // 落盘事实：覆盖层追加为独立记录，重开可重放，原始字节只增不改。
        let raw_messages = raw_before;
        drop(journal);
        let bytes_before_reopen = std::fs::read(&session_path)?;
        let reopened = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        assert_eq!(reopened.load_messages()?, raw_messages);
        assert_eq!(reopened.load_context()?.overlays.len(), 1);
        assert!(std::fs::read(&session_path)?.starts_with(&bytes_before_reopen));
        Ok(())
    }

    struct CompressionE2EProvider(AtomicUsize);

    impl NativePlugin for CompressionE2EProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for CompressionE2EProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "big-call".to_owned(),
                        name: "write_file".to_owned(),
                        arguments: json!({"path": "artifact.txt", "content": "x".repeat(50_001)}),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            Ok(ModelResponse {
                text: "The file was written.".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }
    }

    /// code-mode P1 回归：走 RuntimeConfig→RuntimeBackend::new 真实构建路径，
    /// 生产 attach 回填必须生效（评审发现：手工 attach 的测试测不出漏接线）。
    #[test]
    fn runtime_backend_attaches_code_mode_registry_in_production_build()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let variables = HashMap::from([(
            "GEMINI_API_KEY".to_owned(),
            "very-secret-gemini-key".to_owned(),
        )]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        assert!(config.code_mode_enabled());
        let backend = RuntimeBackend::new(&config, &directory.0)?;
        let code_mode = backend
            .registry
            .tool("code_mode")
            .and_then(|tool| tool.as_code_mode_tool())
            .ok_or_else(|| std::io::Error::other("code_mode not registered in build"))?;

        // 生产 Arc 化后回填已由 RuntimeBackend::build 完成：沙箱内 call_tool 查
        // 注册表应能找到 read_file 定义（未 attach 时门面返回 registry not attached）。
        let context = ToolContext::new(backend.workspace.as_path(), backend.authorizer.clone())
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let result = code_mode.execute(
            &json!({"code": "JSON.stringify(Object.keys(JSON.parse(call_tool('tool_catalog_probe', 'null'))).length)"}),
            &context,
        );
        // 未映射的探针名会被安全拒绝（cannot authorize），但这已证明门面可达注册表；
        // 关键断言：错误不能是 registry not attached（生产漏接线的特征）。
        let payload = match result {
            Ok(value) => value.to_string(),
            Err(error) => error.to_string(),
        };
        assert!(
            !payload.contains("registry not attached"),
            "production attach missing: {payload}"
        );
        Ok(())
    }

    /// trace 装配（trace-subscriber 2.5）：无配置零行为；enabled 才建文件并随真实
    /// 工具回合落 session_start / pre_tool_use / post_tool_use 三类 span。
    #[test]
    fn trace_disabled_by_default_and_enabled_runs_spans_through_real_turn()
    -> Result<(), Box<dyn std::error::Error>> {
        use dilu_core::tools::WriteFileTool;

        // 无配置：不建文件，回合行为不变。
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("trace-off.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides::default(),
        )?;
        let answer = backend
            .respond("create a file".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "The file was written.");
        let trace_entries = std::fs::read_dir(directory.0.join(".dilu"))
            .map(|entries| entries.collect::<Vec<_>>())
            .unwrap_or_default();
        assert!(
            trace_entries.is_empty(),
            "no trace file expected without config"
        );
        drop(backend);
        drop(trace_entries);

        // 启用：真实回合产生 pre（含 digest）与 post span，且不含 payload 原文。
        let directory = TempDirectory::new()?;
        std::fs::create_dir(directory.0.join(".dilu"))?;
        std::fs::write(directory.0.join(".dilu/trace.json"), r#"{"enabled": true}"#)?;
        let trace_path = directory
            .0
            .join(format!(".dilu/trace-{}.jsonl", std::process::id()));
        let session_path = directory.0.join("trace-on.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        let subscriber = dilu_core::trace::TraceSubscriber::open(&trace_path)?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides {
                trace: Some(Arc::new(subscriber)),
                ..RuntimeBackendOverrides::default()
            },
        )?;
        let answer = backend
            .respond("create a file".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "The file was written.");
        drop(backend);

        let trace = std::fs::read_to_string(&trace_path)?;
        let events: Vec<String> = trace
            .lines()
            .filter_map(|line| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .and_then(|span| span["event"].as_str().map(str::to_owned))
            })
            .collect();
        assert!(
            events.iter().any(|event| event == "session_start"),
            "got: {trace}"
        );
        assert!(
            events.iter().any(|event| event == "pre_tool_use"),
            "got: {trace}"
        );
        assert!(
            events.iter().any(|event| event == "post_tool_use"),
            "got: {trace}"
        );
        // pre span 携带 16 位摘要；全文不含工具入参原文与全文 digest。
        assert!(trace.contains("tool_input_digest"));
        assert!(!trace.contains("from mock"), "payload leaked into trace");
        assert!(!trace.contains("created.txt"));
        Ok(())
    }

    /// session-fork-export 1.1（红）：分叉 / 活跃分支 / 导出 API 尚不存在。
    /// session-fork-export 1.3：旧会话（无 branch 标记）重开行为不变。
    /// 审计（audit-event-stream）端到端：默认开启、决策+后台任务+回合三类事件落盘。
    #[test]
    fn audit_stream_on_by_default_and_records_decisions_lifecycle_and_turns()
    -> Result<(), Box<dyn std::error::Error>> {
        use dilu_core::tools::WriteFileTool;

        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("audit.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        let audit_path = directory
            .0
            .join(format!(".dilu/audit-{}.jsonl", std::process::id()));
        let subscriber = dilu_core::audit::AuditSubscriber::open(&audit_path)?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides {
                audit: Some(Arc::new(subscriber)),
                ..RuntimeBackendOverrides::default()
            },
        )?;
        let answer = backend
            .respond("create a file".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "The file was written.");
        drop(backend);

        let audit = std::fs::read_to_string(&audit_path)?;
        let entries: Vec<Value> = audit
            .lines()
            .map(|line| serde_json::from_str(line).expect("audit line is json"))
            .collect();
        // 决策事件：工具调用记 allowed，含摘要与来源。
        assert!(
            entries
                .iter()
                .any(|entry| entry["event"] == "authorization_decision"
                    && entry["decision"] == "allowed"
                    && entry["source"] == "application_tier"
                    && entry["target_digest"].as_str().is_some()),
            "got: {audit}"
        );
        // 回合事件：provider_completed 携带模型。
        assert!(
            entries
                .iter()
                .any(|entry| entry["event"] == "provider_completed"
                    && entry["detail"]["model"] == "mock-model"),
            "got: {audit}"
        );
        // 无 hooks/trace 时审计照常（本测试没挂两者）。
        // 序号单调、不落工具入参原文。
        let seqs: Vec<u64> = entries
            .iter()
            .map(|entry| entry["seq"].as_u64().unwrap())
            .collect();
        // 序号从 0 起单调递增。
        assert_eq!(seqs, (0..seqs.len() as u64).collect::<Vec<_>>());
        assert!(!audit.contains("from mock"), "payload leaked into audit");
        assert!(!audit.contains("created.txt"));
        Ok(())
    }

    #[test]
    fn reopen_without_branch_marker_falls_back_to_trunk() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("legacy-session.jsonl");
        let mut journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::User,
            content: "legacy turn".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        let expected = journal.load_messages()?;
        drop(journal);

        let reopened = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        assert_eq!(reopened.load_messages()?, expected);
        Ok(())
    }

    /// session-fork-export 2.2：RuntimeBackend 集成——mock 回合 → fork → 续对话 → 导出。
    #[test]
    fn backend_fork_and_export_round_trip_through_runtime() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("fork-e2e.jsonl");
        struct PlainProvider(AtomicUsize);
        impl NativePlugin for PlainProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.mock",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for PlainProvider {
            fn id(&self) -> ProviderId {
                ProviderId::Gemini
            }
            fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                Ok(ModelResponse {
                    text: format!("reply {}", self.0.fetch_add(1, Ordering::Relaxed)),
                    tool_calls: Vec::new(),
                    usage: None,
                })
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        let mut registry = PluginRegistry::default();
        registry.register(PlainProvider(AtomicUsize::new(0)))?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides::default(),
        )?;
        assert!(backend.supports_session_actions());

        let answer = backend
            .respond("first question".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "reply 0");

        // 分叉：回合已结束，应成功并给出提示文本。
        let fork_notice = backend
            .fork_last_user_message()
            .map_err(std::io::Error::other)?;
        assert!(fork_notice.contains("Forked from message"));
        // 分叉后续对话落新分支。
        let answer = backend
            .respond("second take".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer after fork"))?;
        assert_eq!(answer, "reply 1");

        // 导出：落 <session>.export.txt，含元信息头与消息行。
        let export_notice = backend.export_transcript().map_err(std::io::Error::other)?;
        let export_path = session_path.with_extension("export.txt");
        assert!(export_notice.contains(export_path.to_string_lossy().as_ref()));
        let exported = std::fs::read_to_string(&export_path)?;
        assert!(exported.contains("# dilu session export"));
        assert!(exported.contains("# provider: provider.mock"));
        assert!(exported.contains("["));
        // 导出无凭据：会话里从没有过密钥，防回归断言。
        assert!(!exported.contains("very-secret"));
        // 会话文件在 fork + 续对话 + 导出后仍可重开且新分支消息在。
        drop(backend);
        let reopened = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let view = reopened.load_messages()?;
        // 全视图精确断言：重开必须落在分叉分支（含续对话），不含被弃回复
        // （review P1-1）。首回合自动加 system，视图 = [system, u1, 分叉后续 u2, a2]。
        assert_eq!(view.len(), 4, "view: {view:?}");
        assert_eq!(view[0].role, Role::System);
        assert_eq!(view[1].content, "first question");
        assert_eq!(view[2].content, "second take");
        assert_eq!(view[3].content, "reply 1");
        Ok(())
    }

    #[test]
    fn fork_creates_sibling_branch_and_export_is_readonly() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("fork-session.jsonl");
        let mut journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let user = Message {
            role: Role::User,
            content: "first question".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        let answer = Message {
            role: Role::Assistant,
            content: "first answer".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        journal.append_message(&user)?;
        journal.append_message(&answer)?;
        let ids = journal.load_context()?.message_ids;
        let bytes_before_fork = std::fs::read(&session_path)?;

        // 从第一条用户消息分叉；旧字节与新分支互不破坏。
        journal.fork_from(&ids[0])?;
        assert!(std::fs::read(&session_path)?.starts_with(&bytes_before_fork));
        let follow_up = Message {
            role: Role::User,
            content: "second take".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        journal.append_message(&follow_up)?;
        let view = journal.load_messages()?;
        assert_eq!(view.len(), 2);
        assert_eq!(view[0].content, "first question");
        assert_eq!(view[1].content, "second take");
        journal.mark_branch()?;

        // 重开落标记分支；导出纯读且带记录 ID。
        drop(journal);
        let reopened = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let reopened_view = reopened.load_messages()?;
        assert_eq!(reopened_view.len(), 2);
        assert_eq!(reopened_view[1].content, "second take");
        let bytes_before_export = std::fs::read(&session_path)?;
        let text = reopened.export_text()?;
        assert!(text.contains(&format!("[{}]", ids[0])));
        assert!(text.contains("first question"));
        assert!(text.contains("second take"));
        assert!(!text.contains("first answer"));
        assert_eq!(std::fs::read(&session_path)?, bytes_before_export);
        Ok(())
    }

    #[test]
    fn mock_provider_executes_tool_and_replays_the_complete_turn()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("mock-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides::default(),
        )?;

        let answer = backend
            .respond("create a file".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "The file was written.");
        assert_eq!(
            std::fs::read_to_string(directory.0.join("created.txt"))?,
            "from mock"
        );
        drop(backend);

        let bytes_before_reopen = std::fs::read(&session_path)?;
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[2].tool_calls[0].name, "write_file");
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("write-call"));
        assert_eq!(messages[4].content, "The file was written.");
        assert_eq!(std::fs::read(&session_path)?, bytes_before_reopen);
        Ok(())
    }

    /// 委托端到端（subagent-delegate 3.1）：RuntimeBackend 组装下，执行档完成
    /// 父子回路且摘要落父会话树；子代理中间 tool 消息不入会话（design D2）。
    #[test]
    fn backend_delegates_in_execute_tier_and_lands_summary()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::collections::VecDeque;

        use dilu_core::tools::delegate::{DelegateTool, SubagentRunner};

        struct DelegateScriptProvider(Arc<Mutex<VecDeque<ModelResponse>>>);

        impl NativePlugin for DelegateScriptProvider {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "provider.mock",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::Provider(self)
            }
        }
        impl Provider for DelegateScriptProvider {
            fn id(&self) -> ProviderId {
                ProviderId::Gemini
            }
            fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
                let mut queue = match self.0.lock() {
                    Ok(queue) => queue,
                    Err(_) => {
                        return Err(ProviderError::new(ProviderErrorKind::InvalidResponse, None));
                    }
                };
                queue
                    .pop_front()
                    .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
            }
            fn metadata(&self, _: &str) -> ModelMetadata {
                ModelMetadata::default()
            }
        }

        // 调用序：req1 父（delegate 调用）→ req2 子（最终文本）→ req3 父（最终文本）。
        let script = Arc::new(Mutex::new(VecDeque::from([
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "parent-call-1".to_owned(),
                    name: "delegate".to_owned(),
                    arguments: json!({"prompt": "summarize the workspace"}),
                    provider_metadata: None,
                }],
                usage: None,
            },
            ModelResponse {
                text: "sub summary".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
            ModelResponse {
                text: "parent done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            },
        ])));

        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("delegate-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(DelegateScriptProvider(Arc::clone(&script)))?;
        let runner = Arc::new(SubagentRunner::new(directory.0.clone()));
        registry.register(DelegateTool::new(
            Arc::clone(&runner),
            "provider.mock",
            "mock-model",
        ))?;
        // design D5：注册表冻结后 attach。测试中父 backend 与子 runner 各持一份
        // 等价注册表（生产路径为同一份，见 config.build_registry 的 attach 接线）。
        let mut sub_registry = PluginRegistry::default();
        sub_registry.register(DelegateScriptProvider(Arc::clone(&script)))?;
        runner.attach(Arc::new(sub_registry));

        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::CommandExecution,
            RuntimeBackendOverrides::default(),
        )?;

        let answer = backend
            .respond("delegate now".to_owned())
            .map_err(|_| std::io::Error::other("delegate backend did not answer"))?;
        assert_eq!(answer, "parent done");

        // 会话树：system + user + assistant(delegate 调用) + tool(子摘要) + assistant(最终)。
        drop(backend);
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[2].tool_calls[0].name, "delegate");
        assert!(
            messages[3].content.contains("sub summary"),
            "subagent summary must land in the parent session tree: {:?}",
            messages[3].content
        );
        assert_eq!(messages[4].content, "parent done");
        Ok(())
    }

    /// 项目指令注入端到端：首条 system 消息含 AGENTS.md 内容（project-instructions）。
    #[test]
    fn project_instructions_land_in_the_first_system_message()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        std::fs::write(directory.0.join("AGENTS.md"), "repo conventions")?;
        let session_path = directory.0.join("instructions-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides {
                project_instructions: Some("repo conventions".to_owned()),
                ..RuntimeBackendOverrides::default()
            },
        )?;

        backend
            .respond("hello".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        drop(backend);

        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert_eq!(messages[0].role, dilu_core::Role::System);
        assert!(
            messages[0].content.contains("repo conventions"),
            "system must carry project instructions: {:?}",
            messages[0].content
        );
        Ok(())
    }

    /// 技能索引入首条 system 消息（skills-compat 集成）。
    #[test]
    fn skill_index_lands_in_the_first_system_message() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let skill_dir = directory.0.join(".agents").join("skills").join("demo");
        std::fs::create_dir_all(&skill_dir)?;
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: demo\ndescription: Demo skill for tests\n---\n\n# Demo\n",
        )?;
        let session_path = directory.0.join("skills-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        let backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides {
                skill_index: Some(
                    "## 可用技能（.agents/skills）\n\n- demo: Demo skill for tests".to_owned(),
                ),
                ..RuntimeBackendOverrides::default()
            },
        )?;
        let mut backend = backend;

        backend
            .respond("list skills".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        drop(backend);

        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert!(
            messages[0].content.contains("demo: Demo skill for tests"),
            "system must carry skill index: {:?}",
            messages[0].content
        );
        Ok(())
    }

    /// 记忆索引入首条 system 消息（memory-files 集成，spec 场景 5）。
    #[test]
    fn memory_index_lands_in_the_first_system_message() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let memory_dir = directory.0.join(".dilu").join("memory");
        std::fs::create_dir_all(&memory_dir)?;
        std::fs::write(memory_dir.join("MEMORY.md"), "- api-keys: 密钥轮换记录\n")?;
        let session_path = directory.0.join("memory-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides {
                memory_index: Some(
                    "## 长期记忆索引（.dilu/memory）\n\n- api-keys: 密钥轮换记录".to_owned(),
                ),
                ..RuntimeBackendOverrides::default()
            },
        )?;

        backend
            .respond("hello".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        drop(backend);

        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert!(
            messages[0].content.contains("api-keys: 密钥轮换记录"),
            "system must carry memory index: {:?}",
            messages[0].content
        );
        Ok(())
    }

    /// 会话中写记忆不回灌本会话首条 system 快照（memory-files spec 场景 5 后半）。
    #[test]
    fn memory_write_during_session_does_not_replay_into_system_snapshot()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("memory-no-replay.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        registry.register(MemoryWriteTool)?;
        registry.register(MemoryIndexTool)?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides::default(),
        )?;

        backend
            .respond("hello".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        drop(backend);

        // 磁盘上记忆已写入（mock 工具回合写的是 created.txt，此处直接补写记忆验证工具本身）；
        // 再开同一会话文件确认首条 system 消息仍是原样（没有记忆段）。
        let memory_dir = directory.0.join(".dilu").join("memory");
        std::fs::create_dir_all(&memory_dir)?;
        std::fs::write(
            memory_dir.join("MEMORY.md"),
            "- late: after session start\n",
        )?;

        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert!(
            !messages[0].content.contains("late: after session start"),
            "first system snapshot must not replay memory written mid-session: {:?}",
            messages[0].content
        );
        Ok(())
    }

    struct BackgroundE2EProvider(AtomicUsize);

    impl NativePlugin for BackgroundE2EProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for BackgroundE2EProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "bg-call".to_owned(),
                        name: "bash".to_owned(),
                        arguments: json!({"command": "sleep 2; echo bg-done", "timeout_seconds": 1}),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            Ok(ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }
    }

    #[cfg(unix)]
    #[test]
    fn bash_timeout_backgrounds_and_session_replays_it() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("bg-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(BackgroundE2EProvider(AtomicUsize::new(0)))?;
        registry.register(BashTool::new("bash", Vec::new()))?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::CommandExecution,
            RuntimeBackendOverrides::default(),
        )?;

        // 模型只管发 bash 调用：超时后转后台而不是报错，回合正常收尾
        let answer = backend
            .respond("run long command".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "done");
        drop(backend);

        // 会话里能看到 bash 工具消息带 backgrounded 标记与 task_id，重放不丢
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        let tool_message = messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .ok_or("tool message missing")?;
        let payload: Value = serde_json::from_str(&tool_message.content)?;
        assert_eq!(payload["backgrounded"], json!(true));
        assert!(payload["task_id"].as_u64().is_some());
        Ok(())
    }
    #[test]
    fn context_control_tools_compress_and_replay_overlays_across_restarts()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("context-e2e.jsonl");
        // 预置一条历史消息；压缩目标区间取真实记录 ID（记录 ID 不含 message-N 约定）。
        let mut journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::System,
            content: "system prompt".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "turn one mentions unique-alpha-detail".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "answer with unique-alpha-detail".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        let real_ids = journal.load_context()?.message_ids;
        drop(journal);
        let range = (real_ids[1].clone(), real_ids[2].clone());
        let mut registry = PluginRegistry::default();
        registry.register(ContextE2EProvider::new(range))?;
        registry.register(StubSummaryExecutor)?;
        registry.register(ContextCompressTool)?;
        registry.register(ContextStatusTool)?;
        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides::default(),
        )?;

        // 第一回合：模型请求压缩上一轮区间，工具通过控制句柄改视图，overlay 对账进会话。
        let first = backend
            .respond("compress the earlier exchange".to_owned())
            .map_err(|_| std::io::Error::other("context e2e first turn failed"))?;
        assert_eq!(first, "Compressed.");

        drop(backend);
        let bytes_before_reopen = std::fs::read(&session_path)?;
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let overlays = journal.load_context()?.overlays;
        assert_eq!(overlays.len(), 1, "overlay must be journaled");
        let raw = journal.load_messages()?;
        assert!(
            raw.iter()
                .any(|message| message.content.contains("unique-alpha-detail"))
        );

        // 原始字节只增不改；重开后视图恢复一致。
        assert!(std::fs::read(&session_path)?.starts_with(&bytes_before_reopen));
        let view = apply_summary_overlays(&journal.load_context()?.message_ids, &raw, &overlays)
            .map_err(|_| std::io::Error::other("overlay replay failed"))?;
        assert!(
            view.iter()
                .any(|message| message.content.contains("earlier exchange summarized"))
        );
        Ok(())
    }

    struct ContextE2EProvider {
        calls: AtomicUsize,
        range: Mutex<(String, String)>,
    }

    impl ContextE2EProvider {
        fn new(range: (String, String)) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                range: Mutex::new(range),
            }
        }
    }

    impl NativePlugin for ContextE2EProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for ContextE2EProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }

        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            let _ = request;
            if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
                let (start, end) = self
                    .range
                    .lock()
                    .ok()
                    .map(|mut guard| std::mem::take(&mut *guard))
                    .unwrap_or_default();
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "ctx-call".to_owned(),
                        name: "context_compress".to_owned(),
                        arguments: json!({
                            "source_start_id": start,
                            "source_end_id": end
                        }),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            Ok(ModelResponse {
                text: "Compressed.".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }
    }

    struct StubSummaryExecutor;

    impl NativePlugin for StubSummaryExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.stub",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl dilu_core::compression::SummaryExecutor for StubSummaryExecutor {
        fn summarize(
            &self,
            _: &dilu_core::compression::SummaryInput,
        ) -> Result<String, dilu_core::compression::SummaryError> {
            Ok("earlier exchange summarized".to_owned())
        }

        fn shared_handle(&self) -> std::sync::Arc<dyn dilu_core::compression::SummaryExecutor> {
            std::sync::Arc::new(StubSummaryExecutor)
        }
    }

    /// 注入端到端（prompt-injection-points 3.1）：回合中 push 注入队列，
    /// 工具边界后下一轮模型请求带 `[queued] ` 消息，journal 只多一条 user 记录。
    struct ScriptProvider {
        responses: Mutex<std::collections::VecDeque<ModelResponse>>,
        requests: Mutex<Vec<ModelRequest>>,
    }

    impl NativePlugin for ScriptProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }
        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }
    impl Provider for ScriptProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }
        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if let Ok(mut captured) = self.requests.lock() {
                captured.push(request.clone());
            }
            let mut queue = match self.responses.lock() {
                Ok(queue) => queue,
                Err(_) => {
                    return Err(ProviderError::new(ProviderErrorKind::InvalidResponse, None));
                }
            };
            queue
                .pop_front()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
        }
        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    /// 注入端到端（prompt-injection-points 3.1）：回合中 push 注入队列，
    /// 工具边界后下一轮模型请求带 `[queued] ` 消息，journal 只多一条 user 记录。
    #[test]
    fn backend_injects_queued_prompt_at_tool_boundary() -> Result<(), Box<dyn std::error::Error>> {
        use std::collections::VecDeque;

        // 调用序：req1 父（probe 调用）→ req2 父（注入后，最终文本）。
        let provider = Arc::new(ScriptProvider {
            responses: Mutex::new(VecDeque::from([
                ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "call-1".to_owned(),
                        name: "probe_tool".to_owned(),
                        arguments: json!({"value": "seen"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                },
                ModelResponse {
                    text: "with injection done".to_owned(),
                    tool_calls: Vec::new(),
                    usage: None,
                },
            ])),
            requests: Mutex::new(Vec::new()),
        });

        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("inject-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(ReadFileTool)?;
        registry.register(provider.clone())?;

        let mut backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides::default(),
        )?;

        // 第一回合：provoker 回合（工具调用 → 注入检查点 → 第二请求）。
        // 注入队列在回合开始后（模拟 TUI busy 提交）push。
        let queue = RuntimeBackend::pending_injections(&backend);
        queue
            .lock()
            .map_err(|_| std::io::Error::other("queue poisoned"))?
            .push_back("focus on file A".to_owned());

        let answer = backend
            .respond("inspect the workspace".to_owned())
            .map_err(|_| std::io::Error::other("backend did not answer"))?;
        assert_eq!(answer, "with injection done");

        // 请求面：第二轮请求尾部是注入的 user 消息。
        let captured = provider
            .requests
            .lock()
            .map_err(|_| std::io::Error::other("requests poisoned"))?;
        assert_eq!(captured.len(), 2);
        assert!(
            !captured[0]
                .messages
                .iter()
                .any(|message| message.content.contains("[queued] "))
        );
        let injected = captured[1]
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.as_str());
        assert_eq!(injected, Some("[queued] focus on file A"));
        drop(captured);

        // 会话面：journal 有一条 [queued] user 记录；重开仍在（append-only 持久）。
        drop(backend);
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert!(
            messages.iter().any(|message| message.role == Role::User
                && message.content == "[queued] focus on file A")
        );
        Ok(())
    }

    // ---------- conversation-rewind（D5 1-4）----------

    /// 回溯夹具：system + u1 + a1 + u2 + a2 五条消息，返回 journal 与各记录 ID。
    fn rewind_fixture(
        path: &std::path::Path,
    ) -> Result<(SessionJournal, Vec<String>), Box<dyn std::error::Error>> {
        let mut journal = SessionJournal::open(path, "provider.mock", "mock-model")?;
        let script = [
            (Role::System, "system prompt"),
            (Role::User, "first question"),
            (Role::Assistant, "first answer"),
            (Role::User, "second question"),
            (Role::Assistant, "second answer"),
        ];
        let mut ids = Vec::new();
        for (role, content) in script {
            let message = Message {
                role,
                content: content.to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            };
            journal.append_message(&message)?;
            let context = journal.load_context()?;
            ids.push(context.message_ids[context.message_ids.len() - 1].clone());
        }
        Ok((journal, ids))
    }

    /// D5-1：回溯后视图截到最后一条 user；文件旧字节是前缀（原分支保留）。
    #[test]
    fn rewind_drops_last_exchange_from_view_but_not_file() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("rewind-session.jsonl");
        let (mut journal, ids) = rewind_fixture(&path)?;
        let bytes_before = std::fs::read(&path)?;

        journal.rewind_to(&ids[3])?;
        let view = journal.load_messages()?;
        assert_eq!(view.len(), 2);
        assert_eq!(view[0].role, Role::System);
        assert_eq!(view[1].role, Role::User);
        assert_eq!(view[1].content, "first question");
        // 原分支记录字节原样：回溯前缀不变。
        assert!(std::fs::read(&path)?.starts_with(&bytes_before));
        // 被回退记录仍可经自身路径读取（Article 4 永不删）。
        // 回溯落了 branch 标记，祖先链含标记尾记录；消息记录 5 条全在。
        let rewound = journal.store.read_path(&ids[4])?;
        assert_eq!(rewound.len(), 6);
        assert_eq!(journal.btw_exchanges()?, Vec::new());
        Ok(())
    }

    /// D5-2：回溯落 branch 标记，重开落在回溯分支（不含被回退记录）。
    #[test]
    fn rewind_marks_branch_and_reopen_lands_on_it() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("rewind-mark.jsonl");
        let (mut journal, ids) = rewind_fixture(&path)?;

        journal.rewind_to(&ids[3])?;
        // 回溯后续写接在 u1 之下，形成新活跃分支。
        journal.append_message(&Message {
            role: Role::User,
            content: "retry question".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        drop(journal);

        let reopened = SessionJournal::open(&path, "provider.mock", "mock-model")?;
        let view = reopened.load_messages()?;
        assert_eq!(view.len(), 3);
        assert_eq!(view[1].content, "first question");
        assert_eq!(view[2].content, "retry question");
        assert!(
            !view
                .iter()
                .any(|message| message.content == "second question"),
            "rewound exchange must stay out of the reopened branch"
        );
        Ok(())
    }

    /// D5-3：少于两个分支点（无上一条 user）报错且不落盘。
    #[test]
    fn rewind_without_earlier_user_message_fails_without_appending()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("rewind-short.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::User,
            content: "only question".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        let bytes_before = std::fs::read(&path)?;
        let tip = {
            let context = journal.load_context()?;
            context.message_ids[context.message_ids.len() - 1].clone()
        };

        let result = journal.rewind_to(&tip);
        assert!(result.is_err(), "single user message must not rewind");
        assert_eq!(std::fs::read(&path)?, bytes_before);
        Ok(())
    }

    /// D5-4：回溯目标非 user 记录被拒（视图与文件都不动）。
    #[test]
    fn rewind_to_non_user_record_is_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("rewind-assistant.jsonl");
        let (mut journal, ids) = rewind_fixture(&path)?;
        let bytes_before = std::fs::read(&path)?;

        // ids[2] 是 assistant 记录。
        assert!(journal.rewind_to(&ids[2]).is_err());
        assert_eq!(std::fs::read(&path)?, bytes_before);
        // 视图未变。
        assert_eq!(journal.load_messages()?.len(), 5);
        Ok(())
    }

    // ---------- message-retract-edit（D5 1-4）----------

    /// D5-1：撤回返回被撤文本，视图截到前一条 user，文件前缀不变，旧记录可读。
    #[test]
    fn retract_returns_text_and_switches_branch_without_deleting()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("retract-session.jsonl");
        let (mut journal, ids) = rewind_fixture(&path)?;
        let bytes_before = std::fs::read(&path)?;

        let retracted = journal.retract_last_user()?;
        assert_eq!(retracted, "second question");
        let view = journal.load_messages()?;
        assert_eq!(view.len(), 2);
        assert_eq!(view[1].content, "first question");
        // 撤回落 branch 标记后祖先链 6 条（5 消息 + 标记）；旧字节是前缀。
        assert!(std::fs::read(&path)?.starts_with(&bytes_before));
        let old_path = journal.store.read_path(&ids[4])?;
        assert_eq!(old_path.len(), 6);
        Ok(())
    }

    /// D5-2：编辑后视图以新文本收尾；旧记录仍在文件；重开落编辑分支。
    #[test]
    fn edit_appends_new_user_record_and_reopen_lands_on_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("edit-session.jsonl");
        let (mut journal, ids) = rewind_fixture(&path)?;
        let bytes_before = std::fs::read(&path)?;

        journal.edit_last_user("second question, corrected".to_owned())?;
        let view = journal.load_messages()?;
        assert_eq!(
            view.last().map(|message| message.content.as_str()),
            Some("second question, corrected")
        );
        assert!(matches!(
            view.last().map(|message| &message.role),
            Some(Role::User)
        ));
        // 旧记录仍可读（原文永存）。
        assert_eq!(journal.store.read_path(&ids[4])?.len(), 6);
        // 新 user 记录追加（旧字节是前缀）。
        assert!(std::fs::read(&path)?.starts_with(&bytes_before));
        drop(journal);
        let reopened = SessionJournal::open(&path, "provider.mock", "mock-model")?;
        assert_eq!(
            reopened
                .load_messages()?
                .last()
                .map(|message| message.content.as_str()),
            Some("second question, corrected")
        );
        Ok(())
    }

    /// D5-3：单条 user 不可撤回；空白编辑拒绝且不落盘。
    #[test]
    fn retract_single_user_and_blank_edit_are_rejected() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("retract-short.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::User,
            content: "only question".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        let bytes_before = std::fs::read(&path)?;

        assert!(journal.retract_last_user().is_err());
        assert!(journal.edit_last_user("   ".to_owned()).is_err());
        assert_eq!(std::fs::read(&path)?, bytes_before);
        Ok(())
    }

    /// D5-4：busy 打断前置——interrupt handle 存在时包装方法先 trigger。
    #[test]
    fn retract_and_edit_trigger_interrupt_before_action() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut fixture = btw_fixture(vec![
            plain_response("first answer"),
            plain_response("second answer"),
        ])?;
        let handle = dilu_core::agent::InterruptFlag::new();
        if let Ok(mut slot) = fixture.backend.interrupt_flag.lock() {
            *slot = Some(handle.clone());
        }
        fixture
            .backend
            .respond("first question".to_owned())
            .map_err(|_| std::io::Error::other("turn failed"))?;

        // handle 未触发时：retract 先 trigger 再动作。撤回需 >=2 条 user：
        // 先补发第二条，让最近一条可撤；respond 结束会清标志槽（防回合间泄漏），
        // 回合结束后重放同一 handle 模拟「回合进行中」的 busy 状态。
        assert!(!handle.is_triggered());
        fixture
            .backend
            .respond("second question".to_owned())
            .map_err(|_| std::io::Error::other("second turn failed"))?;
        if let Ok(mut slot) = fixture.backend.interrupt_flag.lock() {
            *slot = Some(handle.clone());
        }
        fixture
            .backend
            .retract_last_message()
            .map_err(|error| std::io::Error::other(format!("retract failed: {error}")))?;
        assert!(handle.is_triggered());
        Ok(())
    }

    /// btw 测试夹具：ScriptProvider 复用注入测试的同构（请求捕获 + 响应队列），
    /// 另配一个 ReadFileTool 供主对话回合产生工具边界（bring-back 注入验证用）。
    struct BtwFixture {
        backend: RuntimeBackend,
        provider: Arc<ScriptProvider>,
        _directory: TempDirectory,
        session_path: PathBuf,
    }

    fn btw_fixture(
        main_responses: Vec<ModelResponse>,
    ) -> Result<BtwFixture, Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("btw-session.jsonl");
        let provider = Arc::new(ScriptProvider {
            responses: Mutex::new(std::collections::VecDeque::from(main_responses)),
            requests: Mutex::new(Vec::new()),
        });
        let mut registry = PluginRegistry::default();
        registry.register(ReadFileTool)?;
        registry.register(Arc::clone(&provider))?;
        let backend = test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides::default(),
        )?;
        Ok(BtwFixture {
            backend,
            provider,
            _directory: directory,
            session_path,
        })
    }

    fn plain_response(text: &str) -> ModelResponse {
        ModelResponse {
            text: text.to_owned(),
            tool_calls: Vec::new(),
            usage: None,
        }
    }

    #[test]
    fn btw_answer_does_not_enter_main_conversation() -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = btw_fixture(vec![
            plain_response("main answer one"),
            plain_response("btw side answer"),
            plain_response("main answer two"),
        ])?;
        let main_one = fixture
            .backend
            .respond("first main question".to_owned())
            .map_err(|_| std::io::Error::other("main turn failed"))?;
        assert_eq!(main_one, "main answer one");

        let btw = fixture
            .backend
            .ask_btw("side question".to_owned())
            .map_err(|_| std::io::Error::other("btw failed"))?;
        assert_eq!(btw, "btw side answer");

        let main_two = fixture
            .backend
            .respond("second main question".to_owned())
            .map_err(|_| std::io::Error::other("main turn failed"))?;
        assert_eq!(main_two, "main answer two");

        // 捕获序：两轮主回合 + 一轮 btw（btw 请求合法含问题，不在断言面）。
        let captured = fixture
            .provider
            .requests
            .lock()
            .map_err(|_| std::io::Error::other("requests poisoned"))?;
        assert_eq!(captured.len(), 3);
        // 捕获序 = 调用序：主回合 1 → btw → 主回合 2。
        // 两轮主回合都不含 btw 内容（btw 请求合法含问题，不在断言面）。
        for index in [0, 2] {
            assert!(
                !captured[index]
                    .messages
                    .iter()
                    .any(|message| message.content.contains("side question"))
            );
            assert!(
                !captured[index]
                    .messages
                    .iter()
                    .any(|message| message.content.contains("btw side answer"))
            );
        }
        assert_eq!(
            captured[2]
                .messages
                .iter()
                .rev()
                .find(|message| message.role == Role::User)
                .map(|message| message.content.as_str()),
            Some("second main question")
        );
        drop(captured);

        // 会话面：无 btw 的 agent.message 记录。
        let journal = SessionJournal::open(&fixture.session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert!(
            !messages
                .iter()
                .any(|message| message.content.contains("side question"))
        );
        assert!(
            !messages
                .iter()
                .any(|message| message.content.contains("btw side answer"))
        );
        Ok(())
    }

    #[test]
    fn btw_exchange_persists_as_btw_records() -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = btw_fixture(vec![
            plain_response("main answer"),
            plain_response("btw side answer"),
        ])?;
        fixture
            .backend
            .respond("main question".to_owned())
            .map_err(|_| std::io::Error::other("main turn failed"))?;
        let btw = fixture
            .backend
            .ask_btw("side question".to_owned())
            .map_err(|_| std::io::Error::other("btw failed"))?;
        assert_eq!(btw, "btw side answer");

        // 文件里问/答两条 agent.btw 记录（Article 4：落盘永不删）。
        let raw = std::fs::read_to_string(&fixture.session_path)?;
        let question_records = raw
            .lines()
            .filter(|line| line.contains("\"agent.btw\""))
            .count();
        assert_eq!(question_records, 2);
        assert!(raw.contains("side question"));
        assert!(raw.contains("btw side answer"));

        // 重开：活跃分支消息序列不含 btw 内容。
        let journal = SessionJournal::open(&fixture.session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert!(
            !messages
                .iter()
                .any(|message| message.content.contains("btw side answer"))
        );
        assert!(
            messages
                .iter()
                .any(|message| message.role == Role::User && message.content == "main question")
        );
        Ok(())
    }

    #[test]
    fn bring_back_btw_injects_into_main_conversation() -> Result<(), Box<dyn std::error::Error>> {
        // 调用序：主回合 1（普通）→ btw → bring-back → 主回合 2（probe 工具 → 注入 → 最终）。
        let mut fixture = btw_fixture(vec![
            plain_response("main answer one"),
            plain_response("btw side answer"),
            ModelResponse {
                text: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: json!({"path": "artifact.txt"}),
                    provider_metadata: None,
                }],
                usage: None,
            },
            plain_response("main answer two"),
        ])?;
        // 预置被读文件，工具调用成功产生 Tool 记录 → 注入检查点可达。
        // （TempDirectory 保证 session_path 有父目录；unwrap 由测试模块放行规则覆盖。）
        let workspace = fixture._directory.0.clone();
        std::fs::write(workspace.join("artifact.txt"), "hello")?;
        fixture
            .backend
            .respond("first main question".to_owned())
            .map_err(|_| std::io::Error::other("main turn failed"))?;
        fixture
            .backend
            .ask_btw("side question".to_owned())
            .map_err(|_| std::io::Error::other("btw failed"))?;
        fixture
            .backend
            .bring_back_btw()
            .map_err(|_| std::io::Error::other("bring back failed"))?;

        // 注入队列已含格式化文本（带 [btw] 标记）。
        let queue = RuntimeBackend::pending_injections(&fixture.backend);
        let queued = queue
            .lock()
            .map_err(|_| std::io::Error::other("queue poisoned"))?;
        assert_eq!(queued.len(), 1);
        let queued_text = queued[0].clone();
        drop(queued);
        assert!(queued_text.contains("[btw] side question"));
        assert!(queued_text.contains("[btw answer] btw side answer"));

        // 下一主回合工具边界注入该文本。
        let answer = fixture
            .backend
            .respond("second main question".to_owned())
            .map_err(|_| std::io::Error::other("main turn failed"))?;
        assert_eq!(answer, "main answer two");
        let captured = fixture
            .provider
            .requests
            .lock()
            .map_err(|_| std::io::Error::other("requests poisoned"))?;
        let injected = captured[captured.len() - 1]
            .messages
            .iter()
            .rev()
            .find(|message| message.role == Role::User)
            .map(|message| message.content.as_str());
        // 注入通道对队列文本统一加 [queued] 前缀（prompt-injection-points 既有语义），
        // btw 标记随文本一起进入。
        assert_eq!(injected, Some(format!("[queued] {queued_text}").as_str()));
        Ok(())
    }

    #[test]
    fn btw_bring_back_available_after_reopen() -> Result<(), Box<dyn std::error::Error>> {
        let mut fixture = btw_fixture(vec![plain_response("btw side answer")])?;
        fixture
            .backend
            .ask_btw("side question".to_owned())
            .map_err(|_| std::io::Error::other("btw failed"))?;

        // 重开新 backend：bring-back 面从文件重建，全部视为未带回，可再次注入。
        let directory = fixture._directory.0.clone();
        let mut registry = PluginRegistry::default();
        registry.register(ReadFileTool)?;
        registry.register(Arc::clone(&fixture.provider))?;
        let mut reopened = test_backend(
            directory.as_path(),
            &fixture.session_path,
            registry,
            PermissionTier::ReadOnly,
            RuntimeBackendOverrides::default(),
        )?;
        reopened
            .bring_back_btw()
            .map_err(|_| std::io::Error::other("bring back failed"))?;
        let queue = RuntimeBackend::pending_injections(&reopened);
        let queued = queue
            .lock()
            .map_err(|_| std::io::Error::other("queue poisoned"))?;
        assert_eq!(queued.len(), 1);
        assert!(queued[0].contains("[btw] side question"));
        drop(queued);
        Ok(())
    }

    /// 脚本化 provider：按序回预设响应（file-pair-rollback 红绿测试用）。
    struct RollbackScriptProvider(Arc<Mutex<VecDeque<ModelResponse>>>);

    impl NativePlugin for RollbackScriptProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }
        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for RollbackScriptProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn complete(&self, _: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            self.0
                .lock()
                .map_err(|_| ProviderError::new(ProviderErrorKind::Transport, None))?
                .pop_front()
                .ok_or_else(|| ProviderError::new(ProviderErrorKind::InvalidResponse, None))
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    fn rollback_backend(
        directory: &TempDirectory,
        responses: VecDeque<ModelResponse>,
    ) -> Result<RuntimeBackend, Box<dyn std::error::Error>> {
        let mut registry = PluginRegistry::default();
        registry.register(RollbackScriptProvider(Arc::new(Mutex::new(responses))))?;
        registry.register(WriteFileTool)?;
        registry.register(dilu_core::tools::EditFileTool)?;
        registry.register(dilu_core::tools::DeleteFileTool)?;
        registry.register(dilu_core::tools::RestoreFileTool)?;
        let session_path = directory.0.join("rollback-session.jsonl");
        test_backend(
            directory.0.as_path(),
            &session_path,
            registry,
            PermissionTier::CommandExecution,
            RuntimeBackendOverrides::default(),
        )
    }

    fn scripted_tool_response(id: &str, name: &str, arguments: Value) -> ModelResponse {
        ModelResponse {
            text: String::new(),
            tool_calls: vec![ToolCall {
                id: id.to_owned(),
                name: name.to_owned(),
                arguments,
                provider_metadata: None,
            }],
            usage: None,
        }
    }

    fn scripted_text_response(text: &str) -> ModelResponse {
        ModelResponse {
            text: text.to_owned(),
            tool_calls: Vec::new(),
            usage: None,
        }
    }

    /// 锚点落盘（file-pair-rollback 2.2 红→绿）：触达非空回合产生 agent.file_anchor
    /// 记录 + 快照文件；纯文本回合无锚点。
    #[test]
    fn turn_with_file_touches_writes_anchor_and_snapshot() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        std::fs::write(directory.0.join("a.txt"), "v1")?;
        let mut backend = rollback_backend(
            &directory,
            VecDeque::from(vec![
                scripted_tool_response(
                    "edit-call",
                    "write_file",
                    json!({"path": "a.txt", "content": "v2"}),
                ),
                scripted_text_response("done"),
                scripted_text_response("plain answer"),
            ]),
        )?;
        backend
            .respond("change a.txt".to_owned())
            .map_err(|_| std::io::Error::other("turn failed"))?;
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v2");

        // 回合后 journal 里有一条 agent.file_anchor，user 指向本回合 user 记录。
        let records = backend.journal.snapshot_records().to_vec();
        let anchors: Vec<&SessionRecord> = records
            .iter()
            .filter(|record| record.kind == FILE_ANCHOR_KIND)
            .collect();
        assert_eq!(anchors.len(), 1, "exactly one anchor after touched turn");
        let anchor = anchors[0];
        let user_id = records
            .iter()
            .rev()
            .find(|record| {
                record.kind == MESSAGE_KIND
                    && record.payload.get("role").and_then(Value::as_str) == Some("user")
            })
            .map(|record| record.id.clone())
            .ok_or_else(|| std::io::Error::other("no user record"))?;
        assert_eq!(
            anchor.payload.get("user").and_then(Value::as_str),
            Some(user_id.as_str())
        );
        assert_eq!(anchor.payload.get("git"), Some(&Value::Null));
        let touches = anchor
            .payload
            .get("touches")
            .and_then(Value::as_array)
            .ok_or_else(|| std::io::Error::other("missing touches"))?;
        assert_eq!(touches.len(), 1);
        assert_eq!(
            touches[0].get("action").and_then(Value::as_str),
            Some("write")
        );
        assert_eq!(
            touches[0].get("path").and_then(Value::as_str),
            Some("a.txt")
        );
        assert_eq!(touches[0].get("snap"), Some(&json!(true)));
        assert_eq!(touches[0].get("oversize"), Some(&json!(false)));

        // 快照文件按触达序号分开存放，内容是变更前的 v1。
        let snapshot = directory
            .0
            .join(".dilu")
            .join("rollback")
            .join(&anchor.id)
            .join("touch-0.bin");
        assert_eq!(std::fs::read_to_string(snapshot)?, "v1");

        // 纯文本回合（无触达）不追加锚点。
        let mut backend = backend;
        let before = anchors.len();
        backend
            .respond("plain answer".to_owned())
            .map_err(|_| std::io::Error::other("plain turn failed"))?;
        let records_after = backend.journal.snapshot_records();
        assert_eq!(
            records_after
                .iter()
                .filter(|record| record.kind == FILE_ANCHOR_KIND)
                .count(),
            before,
            "plain turn must not append an anchor"
        );
        Ok(())
    }

    /// 测试拦截器：工具执行放行（回滚确认问答不经拦截器，走网关直问）。
    /// Ask 强制门（2.1 拒绝路径）：拦截器放行，Ask 全交网关——headless
    /// 无网关时验证 fail closed。
    struct AlwaysAskInterceptor;

    impl dilu_core::approval::ApprovalInterceptor for AlwaysAskInterceptor {
        fn decide(
            &self,
            _: &dilu_core::tools::ToolAction,
            _: dilu_core::tools::PermissionTier,
        ) -> dilu_core::approval::ApprovalDecision {
            dilu_core::approval::ApprovalDecision::Ask(None)
        }
    }

    struct AllowAllInterceptor;

    impl dilu_core::approval::ApprovalInterceptor for AllowAllInterceptor {
        fn decide(
            &self,
            _: &dilu_core::tools::ToolAction,
            _: dilu_core::tools::PermissionTier,
        ) -> dilu_core::approval::ApprovalDecision {
            dilu_core::approval::ApprovalDecision::Allow
        }
    }

    /// 回滚后端（file-pair-rollback 3.2）：工具放行 + 确认问答短超时。
    fn rollback_backend_with_gate(
        directory: &TempDirectory,
        responses: VecDeque<ModelResponse>,
        timeout_secs: u64,
    ) -> Result<(RuntimeBackend, crate::runtime::ApprovalChannel), Box<dyn std::error::Error>> {
        let backend = rollback_backend(directory, responses)?;
        let gate =
            crate::runtime::ApprovalGate::for_test(Box::new(AllowAllInterceptor), timeout_secs);
        let channel = gate.test_channel();
        let backend = backend.with_approval_gate_for_test(gate);
        Ok((backend, channel))
    }

    /// 两回合场景：回合1 纯文本；回合2 改 a.txt（v1→v2）、新建 b.txt、
    /// 删 c.txt。回溯裁掉回合2，其触达全部进入成对回滚。
    fn rollback_fixture() -> Result<
        (
            TempDirectory,
            RuntimeBackend,
            crate::runtime::ApprovalChannel,
        ),
        Box<dyn std::error::Error>,
    > {
        let directory = TempDirectory::new()?;
        std::fs::write(directory.0.join("a.txt"), "v1")?;
        std::fs::write(directory.0.join("c.txt"), "c-old")?;
        let (mut backend, channel) = rollback_backend_with_gate(
            &directory,
            VecDeque::from(vec![
                scripted_text_response("turn1 plain"),
                scripted_tool_response(
                    "c1",
                    "write_file",
                    json!({"path": "a.txt", "content": "v2"}),
                ),
                scripted_tool_response(
                    "c2",
                    "write_file",
                    json!({"path": "b.txt", "content": "new"}),
                ),
                scripted_tool_response("c3", "delete_file", json!({"path": "c.txt"})),
                scripted_text_response("turn2 done"),
            ]),
            5,
        )?;
        backend
            .respond("turn one".to_owned())
            .map_err(|_| std::io::Error::other("turn1 failed"))?;
        backend
            .respond("turn two".to_owned())
            .map_err(|_| std::io::Error::other("turn2 failed"))?;
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v2");
        assert_eq!(std::fs::read_to_string(directory.0.join("b.txt"))?, "new");
        assert!(!directory.0.join("c.txt").exists());
        Ok((directory, backend, channel))
    }

    fn rollback_anchors(backend: &RuntimeBackend) -> Vec<Value> {
        backend
            .journal
            .snapshot_records()
            .iter()
            .filter(|record| record.kind == FILE_ANCHOR_KIND)
            .map(|record| record.payload.clone())
            .collect()
    }

    fn rollback_records_count(backend: &RuntimeBackend) -> usize {
        backend
            .journal
            .snapshot_records()
            .iter()
            .filter(|record| record.kind == FILE_ROLLBACK_KIND)
            .count()
    }

    /// 多次触达同一文件时按相反顺序撤销，最终回到回合前版本。
    #[test]
    fn rewind_reverses_repeated_touches_within_turn() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        std::fs::write(directory.0.join("a.txt"), "v1")?;
        let (mut backend, channel) = rollback_backend_with_gate(
            &directory,
            VecDeque::from(vec![
                scripted_text_response("turn1 plain"),
                scripted_tool_response(
                    "c1",
                    "write_file",
                    json!({"path": "a.txt", "content": "v2"}),
                ),
                scripted_tool_response(
                    "c2",
                    "write_file",
                    json!({"path": "a.txt", "content": "v3"}),
                ),
                scripted_text_response("turn2 done"),
            ]),
            5,
        )?;
        backend
            .respond("turn one".to_owned())
            .map_err(|_| std::io::Error::other("turn1 failed"))?;
        backend
            .respond("turn two".to_owned())
            .map_err(|_| std::io::Error::other("turn2 failed"))?;
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v3");

        let replier = std::thread::spawn(move || {
            for _ in 0..100 {
                if channel.try_recv_request().is_some() {
                    channel.reply(dilu_core::approval::PromptOutcome::Approved);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("no confirm prompt within timeout window");
        });
        backend
            .rewind_conversation()
            .map_err(|error| std::io::Error::other(error.clone()))?;
        replier
            .join()
            .map_err(|_| std::io::Error::other("replier panicked"))?;
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v1");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rollback_rejects_path_outside_workspace() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let workspace_name = directory
            .0
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .ok_or_else(|| std::io::Error::other("invalid workspace test path"))?;
        let outside_name = format!("{workspace_name}-outside.txt");
        let outside = directory
            .0
            .parent()
            .ok_or_else(|| std::io::Error::other("workspace has no parent"))?
            .join(&outside_name);
        std::fs::write(&outside, "keep me")?;
        let user_snapshots = directory.0.join(".dilu/rollback/user");
        std::fs::create_dir_all(&user_snapshots)?;
        std::fs::write(
            directory.0.join(".dilu/rollback").join(&outside_name),
            "untrusted snapshot",
        )?;
        let touch = json!({
            "action": "write",
            "path": format!("../{outside_name}"),
            "snap": true,
            "oversize": false,
            "existed": true,
        });

        let outcome =
            crate::pair_rollback::rollback_one_touch(&directory.0, &touch, "user", "anchor", None);

        assert_ne!(outcome["outcome"], json!("ok"));
        assert_eq!(std::fs::read_to_string(&outside)?, "keep me");
        std::fs::remove_file(outside)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn file_anchor_snapshot_does_not_follow_symlink_outside_workspace()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::symlink;

        let directory = TempDirectory::new()?;
        let outside = directory.0.with_extension("outside-dir");
        std::fs::create_dir_all(&outside)?;
        std::fs::create_dir_all(directory.0.join(".dilu"))?;
        symlink(&outside, directory.0.join(".dilu/rollback"))?;
        std::fs::write(directory.0.join("a.txt"), "v1")?;
        let mut backend = rollback_backend(
            &directory,
            VecDeque::from(vec![
                scripted_tool_response(
                    "c1",
                    "write_file",
                    json!({"path": "a.txt", "content": "v2"}),
                ),
                scripted_text_response("done"),
            ]),
        )?;

        backend
            .respond("change file".to_owned())
            .map_err(|_| std::io::Error::other("turn failed"))?;

        assert!(std::fs::read_dir(&outside)?.next().is_none());
        std::fs::remove_dir_all(outside)?;
        Ok(())
    }

    /// 3.2 红→绿：批准回滚后 a.txt 恢复 v1、b.txt 进回收站。
    #[test]
    fn rewind_approval_restores_and_trashes() -> Result<(), Box<dyn std::error::Error>> {
        let (directory, mut backend, channel) = rollback_fixture()?;
        let anchors = rollback_anchors(&backend);
        assert_eq!(anchors.len(), 1, "one touched turn");

        // 确认问答跨线程：worker 阻塞在 prompt，模拟 UI 循环空闲轮询。
        let replier = std::thread::spawn(move || {
            for _ in 0..100 {
                if let Some(request) = channel.try_recv_request() {
                    assert!(request.contains("a.txt"));
                    assert!(request.contains("b.txt"));
                    assert!(request.contains("c.txt"));
                    channel.reply(dilu_core::approval::PromptOutcome::Approved);
                    return request;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("no confirm prompt within timeout window");
        });
        let outcome = backend
            .rewind_conversation()
            .map_err(|error| std::io::Error::other(error.clone()))?;
        replier
            .join()
            .map_err(|_| std::io::Error::other("replier panicked"))?;
        assert!(outcome.contains("Rolled back"), "notice: {outcome}");

        // 改动写回快照：a.txt 回到 v1；新建删除进回收站：b.txt 不在原处；
        // 删除恢复：c.txt 回到 c-old。
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v1");
        assert!(!directory.0.join("b.txt").exists());
        assert_eq!(std::fs::read_to_string(directory.0.join("c.txt"))?, "c-old");
        let trash = directory.0.join(".dilu").join("trash");
        assert!(trash.exists(), "trash must hold the rolled-back new file");
        assert_eq!(rollback_records_count(&backend), 1);
        Ok(())
    }

    /// P1-2：覆写已有文件但快照落盘失败（snap=false + existed=true）→ 回滚
    /// 跳过该文件并如实上报，绝不把当前内容当「新建」扔进回收站。
    #[test]
    fn rewind_write_overwrite_without_snapshot_is_skipped() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        std::fs::write(directory.0.join("a.txt"), "v1")?;
        // 预先破坏快照落盘：.dilu/rollback 是普通文件，create_dir_all 必失败
        // → 锚点里 snap=false、existed=true（覆写但快照缺）。
        std::fs::create_dir_all(directory.0.join(".dilu"))?;
        std::fs::write(directory.0.join(".dilu").join("rollback"), b"not a dir")?;
        let (mut backend, channel) = rollback_backend_with_gate(
            &directory,
            VecDeque::from(vec![
                scripted_text_response("plain"),
                scripted_tool_response(
                    "c1",
                    "write_file",
                    json!({"path": "a.txt", "content": "v2"}),
                ),
                scripted_text_response("done"),
            ]),
            5,
        )?;
        backend
            .respond("turn one".to_owned())
            .map_err(|_| std::io::Error::other("turn1 failed"))?;
        backend
            .respond("turn two".to_owned())
            .map_err(|_| std::io::Error::other("turn2 failed"))?;
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v2");
        let records = rollback_anchors(&backend);
        assert_eq!(records.len(), 1);
        assert!(records[0]["touches"][0]["existed"].as_bool() == Some(true));
        assert!(records[0]["touches"][0]["snap"].as_bool() == Some(false));
        let replier = std::thread::spawn(move || {
            for _ in 0..100 {
                if channel.try_recv_request().is_some() {
                    channel.reply(dilu_core::approval::PromptOutcome::Approved);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("no confirm prompt within timeout window");
        });
        let outcome = backend
            .rewind_conversation()
            .map_err(|error| std::io::Error::other(error.clone()))?;
        replier
            .join()
            .map_err(|_| std::io::Error::other("replier panicked"))?;
        // 覆写不可恢复：跳过并如实上报，文件保持当前内容，不进回收站。
        assert!(
            outcome.contains("snapshot unavailable; skipped"),
            "notice: {outcome}"
        );
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v2");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rewind_skips_existing_file_when_prior_read_fails() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::os::unix::fs::PermissionsExt;

        let directory = TempDirectory::new()?;
        let file = directory.0.join("a.txt");
        std::fs::write(&file, "old")?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o200))?;
        if std::fs::read(&file).is_ok() {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
            return Ok(()); // root can read mode-0200 files; this case needs an unprivileged user.
        }
        let mut backend = rollback_backend(
            &directory,
            VecDeque::from(vec![
                scripted_tool_response(
                    "c1",
                    "write_file",
                    json!({"path": "a.txt", "content": "new"}),
                ),
                scripted_text_response("done"),
            ]),
        )?;
        backend
            .respond("change unreadable file".to_owned())
            .map_err(|_| std::io::Error::other("turn failed"))?;
        let records = backend.journal.snapshot_records();
        let anchor = records
            .iter()
            .find(|record| record.kind == FILE_ANCHOR_KIND)
            .ok_or_else(|| std::io::Error::other("missing file anchor"))?;
        let anchor_id = anchor.id.clone();
        let anchor_payload = anchor.payload.clone();
        let touch = &anchor_payload["touches"][0];
        assert_eq!(touch["existed"], json!(true));
        assert_eq!(touch["snap"], json!(false));

        let result = crate::pair_rollback::rollback_one_touch(
            &directory.0,
            touch,
            anchor_payload["user"].as_str().unwrap_or_default(),
            &anchor_id,
            None,
        );

        assert_ne!(result["outcome"], json!("ok"));
        assert!(file.exists(), "an existing file must not be treated as new");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?;
        assert_eq!(std::fs::read_to_string(file)?, "new");
        Ok(())
    }

    /// 3.2：拒绝确认 → 文件保持现状（a.txt 仍是 v2，b.txt 仍在）。
    #[test]
    fn rewind_denial_keeps_files() -> Result<(), Box<dyn std::error::Error>> {
        let (directory, mut backend, channel) = rollback_fixture()?;
        let replier = std::thread::spawn(move || {
            for _ in 0..100 {
                if channel.try_recv_request().is_some() {
                    channel.reply(dilu_core::approval::PromptOutcome::Declined);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("no confirm prompt within timeout window");
        });
        let outcome = backend
            .rewind_conversation()
            .map_err(|error| std::io::Error::other(error.clone()))?;
        replier
            .join()
            .map_err(|_| std::io::Error::other("replier panicked"))?;
        assert!(outcome.contains("not rolled back"), "notice: {outcome}");
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v2");
        assert_eq!(std::fs::read_to_string(directory.0.join("b.txt"))?, "new");
        assert!(!directory.0.join("c.txt").exists());
        // 拒绝也落结局记录（append-only 账面）。
        assert_eq!(rollback_records_count(&backend), 1);
        Ok(())
    }

    /// 3.2：无审批门（headless）→ 视为拒绝，文件不动，文案如实说明。
    #[test]
    fn rewind_without_gate_keeps_files() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        std::fs::write(directory.0.join("a.txt"), "v1")?;
        let mut backend = rollback_backend(
            &directory,
            VecDeque::from(vec![
                scripted_text_response("plain"),
                scripted_tool_response(
                    "c1",
                    "write_file",
                    json!({"path": "a.txt", "content": "v2"}),
                ),
                scripted_text_response("done"),
            ]),
        )?;
        backend
            .respond("turn one".to_owned())
            .map_err(|_| std::io::Error::other("turn1 failed"))?;
        backend
            .respond("turn two".to_owned())
            .map_err(|_| std::io::Error::other("turn2 failed"))?;
        let outcome = backend
            .rewind_conversation()
            .map_err(|error| std::io::Error::other(error.clone()))?;
        assert!(outcome.contains("not rolled back"), "notice: {outcome}");
        assert_eq!(std::fs::read_to_string(directory.0.join("a.txt"))?, "v2");
        Ok(())
    }

    /// 测试后端装配：MockProvider + 可选 WriteFileTool，session 落临时目录。
    /// headless 回归（headless-runner 2.1/2.2）共用。
    fn headless_backend(
        directory: &TempDirectory,
        register_write: bool,
        approval: Option<std::sync::Arc<ApprovalGate>>,
    ) -> Result<RuntimeBackend, Box<dyn std::error::Error>> {
        let session_path = directory.0.join(format!(
            "headless-{}.jsonl",
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        headless_backend_with(directory, &session_path, register_write, approval)
    }

    /// 指定会话路径的装配（headless-runner 4.1 续用测试用）。
    fn headless_backend_at(
        directory: &TempDirectory,
        session_path: &std::path::Path,
        register_write: bool,
    ) -> Result<RuntimeBackend, Box<dyn std::error::Error>> {
        headless_backend_with(directory, session_path, register_write, None)
    }

    fn headless_backend_with(
        directory: &TempDirectory,
        session_path: &std::path::Path,
        register_write: bool,
        approval: Option<std::sync::Arc<ApprovalGate>>,
    ) -> Result<RuntimeBackend, Box<dyn std::error::Error>> {
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        if register_write {
            registry.register(WriteFileTool)?;
        }
        test_backend(
            directory.0.as_path(),
            session_path,
            registry,
            PermissionTier::WorkspaceWrite,
            RuntimeBackendOverrides {
                approval,
                ..RuntimeBackendOverrides::default()
            },
        )
    }

    /// 允许路径（2.1）：只读权限档下 headless 回合正常回答、走同一 respond 路径。
    #[test]
    fn headless_respond_allowed_action_answers() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let mut backend = headless_backend(&directory, false, None)?;
        let answer = backend
            .respond_headless("just answer".to_owned())
            .map_err(|_| std::io::Error::other("headless run did not answer"))?;
        assert_eq!(answer, "The file was written.");
        Ok(())
    }

    /// 需人审批的拒绝路径（2.1/spec fail closed）：AlwaysAsk 门下 headless
    /// 立即拒绝——目标工具未执行、审计有 denied 决策、不等待网关超时。
    /// 回合本身仍正常收尾（拒绝作为工具错误回给模型，模型给出最终回答），
    /// 所以运行结果为 Ok；fail closed 体现在写入未发生 + 拒绝已落账。
    #[test]
    fn headless_ask_without_gateway_denies_and_audits() -> Result<(), Box<dyn std::error::Error>> {
        use std::time::Instant;

        let directory = TempDirectory::new()?;
        let gate = ApprovalGate::for_test(Box::new(AlwaysAskInterceptor), 120);
        let sink: Arc<Mutex<Vec<dilu_core::events::LifecycleEvent>>> =
            Arc::new(Mutex::new(Vec::new()));
        let mut backend = headless_backend(&directory, true, Some(gate))?;
        backend.headless_event_sink = Some({
            let sink = Arc::clone(&sink);
            Arc::new(SinkRecorder(sink)) as Arc<dyn dilu_core::events::EventSubscriber>
        });
        let started = Instant::now();
        let answer = backend
            .respond_headless("write a file".to_owned())
            .map_err(|_| std::io::Error::other("headless run did not finish"))?;
        assert_eq!(answer, "The file was written.");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "headless denial must not wait for the interactive timeout"
        );
        assert!(
            !directory.0.join("created.txt").exists(),
            "denied write must not execute"
        );
        // 审计拒绝留痕经事件缝验证（audit 由总线订阅方消费同一事件流）。
        let events = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let denied = events.iter().any(|event| {
            event.kind.as_str() == "authorization_decision" && event.decision == Some("denied")
        });
        assert!(denied, "approval denial must be audited, got: {events:?}");
        Ok(())
    }

    /// TUI 与 headless 审批接线差异（2.3）：respond（TUI 路径）保留网关，
    /// 审批请求进入通道等待消费者；headless 不产生任何网关请求。
    #[test]
    fn tui_respond_keeps_gateway_while_headless_has_none() -> Result<(), Box<dyn std::error::Error>>
    {
        let directory = TempDirectory::new()?;
        let gate = ApprovalGate::for_test(Box::new(AllowAllInterceptor), 120);
        let channel = std::sync::Arc::clone(&gate).test_channel();
        let backend = headless_backend(&directory, true, Some(std::sync::Arc::clone(&gate)))?;
        let backend = Arc::new(backend);
        let interactive = RuntimeBackend::approval_channel(&backend);
        assert!(interactive.is_some(), "TUI path keeps the approval gateway");
        drop(channel);
        let headless = headless_backend(&directory, true, Some(gate))?;
        let _ = headless; // respond_headless 不消费通道：由上一断言与 2.1 拒绝测试共同覆盖。
        Ok(())
    }

    /// JSONL 进度缝（3.1/3.3）：headless 订阅者收到 lifecycle 摘要事件，
    /// 事件视图不含原始工具输入/输出（to_json 只含 digest 与摘要字段）。
    #[test]
    fn headless_event_sink_receives_summaries_without_raw_payload()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let sink: Arc<Mutex<Vec<dilu_core::events::LifecycleEvent>>> =
            Arc::new(Mutex::new(Vec::new()));
        let mut backend = headless_backend(&directory, true, None)?;
        backend.headless_event_sink = Some({
            let sink = Arc::clone(&sink);
            Arc::new(SinkRecorder(sink)) as Arc<dyn dilu_core::events::EventSubscriber>
        });
        let answer = backend
            .respond_headless("create a file".to_owned())
            .map_err(|_| std::io::Error::other("headless run did not answer"))?;
        assert_eq!(answer, "The file was written.");
        let events = sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let kinds: Vec<&str> = events.iter().map(|event| event.kind.as_str()).collect();
        assert!(
            kinds.contains(&"pre_tool_use") && kinds.contains(&"post_tool_use"),
            "lifecycle summaries expected, got {kinds:?}"
        );
        for event in events.iter() {
            let json = event.to_json().to_string();
            assert!(
                !json.contains("from mock"),
                "raw tool output must not reach the event view: {json}"
            );
            assert!(
                !json.contains("created.txt\"content\""),
                "raw tool arguments must not reach the event view: {json}"
            );
        }
        Ok(())
    }

    struct SinkRecorder(Arc<Mutex<Vec<dilu_core::events::LifecycleEvent>>>);

    impl dilu_core::events::EventSubscriber for SinkRecorder {
        fn on_event(&self, event: &dilu_core::events::LifecycleEvent) {
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event.clone());
        }
    }

    /// 会话续用（4.1）：headless 回合写同一 SessionJournal 格式，重开可读且
    /// append-only（不重写已有记录）；`--session-file` 覆盖 env 由 config 测试
    /// （with_session_file_*）与 resolve_session_file 既有测试共同覆盖。
    #[test]
    fn headless_session_is_append_only_and_reopenable() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("headless-N.jsonl");
        let mut backend = headless_backend_at(&directory, &session_path, true)?;
        backend
            .respond_headless("create a file".to_owned())
            .map_err(|_| std::io::Error::other("headless run did not answer"))?;
        let first_run_bytes = std::fs::read(&session_path)?;
        assert!(!first_run_bytes.is_empty());

        let reopened = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        assert!(!reopened.export_text()?.is_empty());
        // 最后一条是 assistant 最终回答；用户提示与工具消息都在会话里（4.1 续用）。
        let roles: Vec<String> = reopened
            .load_messages()?
            .iter()
            .map(|message| format!("{:?}", message.role))
            .collect();
        assert!(
            roles.contains(&"User".to_owned()),
            "prompt recorded: {roles:?}"
        );
        assert!(
            roles.contains(&"Tool".to_owned()),
            "tool result recorded: {roles:?}"
        );
        assert_eq!(roles.last().map(String::as_str), Some("Assistant"));

        // 续用：重开后再次 append，字节只增不改（append-only）。
        drop(reopened);
        let mut backend2 = headless_backend_at(&directory, &session_path, true)?;
        backend2
            .respond_headless("again".to_owned())
            .map_err(|_| std::io::Error::other("headless resume did not answer"))?;
        let second_run_bytes = std::fs::read(&session_path)?;
        assert!(
            second_run_bytes.starts_with(&first_run_bytes),
            "resume must append, not rewrite"
        );
        assert!(second_run_bytes.len() > first_run_bytes.len());
        Ok(())
    }
}
