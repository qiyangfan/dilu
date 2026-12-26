//! 沙箱/出口装配（os-sandbox 2.3 + egress-proxy）：启动警告、出口代理槽、
//! dilu-sandbox 启动器适配到 dilu-core 沙箱缝。

/// 平台降级提示（os-sandbox）：沙箱开启且平台无原生隔离时给出静态警告。
pub(crate) fn sandbox_startup_warnings(
    platform: &str,
    sandbox_enabled: bool,
    _egress_configured: bool,
) -> Vec<&'static str> {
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
        args: &[String],
        cwd: &std::path::Path,
        environment: &[(String, String)],
    ) -> Result<std::process::Child, String> {
        let mut policy = dilu_sandbox::default_policy(cwd);
        policy.network_open_port = self.relay_port.or(self.proxy_port);
        policy.egress_socket_path = self.bridge_socket.clone();
        // 有出口时统一注入代理环境变量：macOS 连主进程代理，Linux 连 namespace
        // 内 relay（两者都监听 loopback，端口都已在策略里放行）。
        // 先剥离继承的代理相关变量（HTTP(S)_PROXY/ALL_PROXY/NO_PROXY）：避免重复键、
        // 防 NO_PROXY 让子进程工具绕过唯一出口（egress-proxy spec：不依赖环境变量）。
        let mut environment: Vec<(String, String)> = environment
            .iter()
            .filter(|(name, _)| {
                let upper = name.to_ascii_uppercase();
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
                environment.push((name.to_owned(), proxy_url.clone()));
            }
        }
        let spec = dilu_sandbox::CommandSpec {
            program: program.to_path_buf(),
            args: args.to_vec(),
            cwd: cwd.to_path_buf(),
            environment,
        };
        self.launcher
            .launch(&spec, &policy)
            .map_err(|e| e.to_string())
    }
}
