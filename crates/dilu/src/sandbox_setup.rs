//! 沙箱/出口装配（os-sandbox 2.3 + egress-proxy）：启动警告、出口代理槽、
//! dilu-sandbox 启动器适配到 dilu-core 沙箱缝。

/// 平台降级提示（os-sandbox）：沙箱开启且平台无原生隔离时给出静态警告。
pub(crate) fn sandbox_startup_warnings(platform: &str, sandbox_enabled: bool) -> Vec<&'static str> {
    if !sandbox_enabled {
        return Vec::new();
    }
    let mut warnings = Vec::new();
    if platform == "windows" {
        warnings.push(dilu_sandbox::WINDOWS_DOWNGRADE_WARNING);
    }
    warnings
}

/// 会话级出口代理槽（egress-proxy）：代理随 RuntimeBackend 组装启动、
/// 进程退出自然回收；OnceLock 只存放，不读取（Drop 在进程结束时执行）。
/// bridge 仅 Linux egress 时存在；Drop 顺带清理 socket 文件。
pub(crate) static EGRESS_EGRESS: std::sync::OnceLock<(
    dilu_egress::EgressProxy,
    Option<dilu_egress::SocketBridge>,
)> = std::sync::OnceLock::new();

/// dilu-sandbox 启动器适配到 dilu-core 沙箱缝（os-sandbox 2.3）。
/// stdout/stderr piped 由 launch 内部统一设置，满足缝契约。
pub(crate) struct SandboxSpawnAdapter {
    launcher: Box<dyn dilu_sandbox::SandboxLauncher>,
    /// 主进程 CONNECT 代理端口（egress-proxy）：macOS 直接开口；Linux 仅用于
    /// 环境变量注入（子进程连的是 namespace 内 relay，不是这个端口）。
    pub(crate) proxy_port: Option<u16>,
    /// Linux-only（ADR-0020）：namespace 内 relay 固定端口；None = 无开口。
    pub(crate) relay_port: Option<u16>,
    /// Linux-only：主进程侧 UDS bridge socket 路径，relay 经它回到代理。
    pub(crate) bridge_socket: Option<std::path::PathBuf>,
}

impl SandboxSpawnAdapter {
    /// 组装适配器：启动器由调用方按平台选型注入；出口端口由 build 装配后补齐。
    pub(crate) fn new(launcher: Box<dyn dilu_sandbox::SandboxLauncher>) -> Self {
        Self {
            launcher,
            proxy_port: None,
            relay_port: None,
            bridge_socket: None,
        }
    }
}

impl dilu_core::tools::SandboxSpawn for SandboxSpawnAdapter {
    fn spawn_sandboxed(
        &self,
        program: &std::path::Path,
        args: &[std::ffi::OsString],
        cwd: &std::path::Path,
        environment: &[(std::ffi::OsString, std::ffi::OsString)],
    ) -> Result<std::process::Child, dilu_core::tools::SandboxSpawnError> {
        let mut policy = dilu_sandbox::default_policy(cwd);
        policy.network_open_port = self.relay_port.or(self.proxy_port);
        policy.egress_socket_path = self.bridge_socket.clone();
        // 有出口时统一注入代理环境变量：macOS 连主进程代理，Linux 连 namespace
        // 内 relay（两者都监听 loopback，端口都已在策略里放行）。
        // 先剥离继承的代理相关变量（HTTP(S)_PROXY/ALL_PROXY/NO_PROXY）：避免重复键、
        // 防 NO_PROXY 让子进程工具绕过唯一出口（egress-proxy spec：不依赖环境变量）。
        // 键名匹配用 lossy 视图（键本就 ASCII），值保持 OsString 原样（收敛K）。
        let mut environment: Vec<(std::ffi::OsString, std::ffi::OsString)> = environment
            .iter()
            .filter(|(name, _)| {
                let upper = name.to_string_lossy().to_ascii_uppercase();
                !(matches!(
                    upper.as_str(),
                    "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY"
                ) || upper.ends_with("_PROXY"))
            })
            .cloned()
            .collect();
        if let Some(port) = self.relay_port.or(self.proxy_port) {
            let proxy_url = format!("http://127.0.0.1:{port}");
            for name in ["HTTP_PROXY", "HTTPS_PROXY"] {
                environment.push((name.into(), proxy_url.clone().into()));
            }
        }
        let spec = dilu_sandbox::CommandSpec {
            program: program.to_path_buf(),
            args: args.to_vec(),
            cwd: cwd.to_path_buf(),
            environment,
        };
        // 三分类跨缝投影（收敛K）：dilu-core 不依赖平台 crate，孤儿 impl
        // 受限（双外类型），投影在适配器内联完成。
        self.launcher
            .launch(&spec, &policy)
            .map_err(|error| match error {
                dilu_sandbox::SandboxLaunchError::Unsupported(why) => {
                    dilu_core::tools::SandboxSpawnError::Unsupported(why.to_owned())
                }
                dilu_sandbox::SandboxLaunchError::Setup(why) => {
                    dilu_core::tools::SandboxSpawnError::Setup(why)
                }
                dilu_sandbox::SandboxLaunchError::Exec(why) => {
                    dilu_core::tools::SandboxSpawnError::Exec(why)
                }
            })
    }
}

/// 平台沙箱 + 出口装配（收敛J，自 runtime::build 移入）：Factory——真实
/// 变化点 = 平台相关出口装配（Linux relay / macOS 直连 / 关闭态），一个
/// 工厂函数承载，build() 只留一行调用。
pub(crate) fn assemble_sandbox(
    sandbox_enabled: bool,
    egress_configured: bool,
    egress_allow: &str,
) -> Result<Option<std::sync::Arc<dyn dilu_core::tools::SandboxSpawn>>, super::runtime::RuntimeError>
{
    use std::sync::Arc;

    let _ = egress_allow;
    let sandbox = sandbox_enabled
        .then(|| {
            let launcher = dilu_sandbox::platform_launcher().ok_or_else(|| {
                super::runtime::RuntimeError::Egress(
                    "sandbox requested but platform launcher unavailable".to_owned(),
                )
            })?;
            // 空清单 = 不启动代理且不开放任何网络端口。
            let egress = if egress_configured {
                // 已配置出口却起不来代理/桥接 = fail closed 拒启
                // （egress-proxy spec：命令 SHALL 不执行，不降级断网沙箱）。
                let failure = |detail: String| super::runtime::RuntimeError::Egress(detail);
                let proxy = dilu_egress::EgressProxy::spawn(
                    dilu_egress::AllowList::parse(egress_allow),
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
        .transpose()
        .map(|sandbox| sandbox.flatten())?;
    Ok(sandbox)
}
