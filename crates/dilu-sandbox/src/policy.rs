//! 沙箱策略与错误类型。

use std::fmt;
use std::path::PathBuf;

/// 沙箱策略：调用方显式传入，沙箱层不读配置文件（spec Requirement 1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxPolicy {
    /// 唯一可写根。
    pub workspace: PathBuf,
    /// 只读根：系统执行链白名单 + `.git`。
    pub readonly_roots: Vec<PathBuf>,
    /// 网络开关；默认 false（默认断网）。
    pub network_enabled: bool,
    /// 出口代理开口（egress-proxy 联动）：仅在 `network_enabled=false` 时生效；
    /// Some(port) = 允许 TCP connect 到该代理端口，None = 无开口。
    pub network_open_port: Option<u16>,
    /// Linux-only（ADR-0020）：主进程侧 UDS bridge socket 路径；
    /// Some = namespace 内 relay 经它进 CONNECT 代理，None = 无出口。
    pub egress_socket_path: Option<PathBuf>,
}

/// 只读根公共底座：系统执行链白名单，各平台/调用点按序追加自己的条目。
/// 构造语义（顺序、内容）在收敛前由三处调用点共享，改动前先核对全部调用点。
fn system_readonly_base() -> Vec<PathBuf> {
    vec![
        PathBuf::from("/usr"),
        PathBuf::from("/bin"),
        PathBuf::from("/sbin"),
        PathBuf::from("/etc"),
    ]
}

/// 统一构造只读根：系统执行链底座 + 按序追加的 extra 条目。
/// 各调用点差异（macOS 的 dyld 缓存、Linux 的 git 元数据目录、workspace `.git`）
/// 全部经由 `extra` 按序表达；底座内容与追加顺序保持收敛前语义。
pub fn readonly_roots(extra: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut roots = system_readonly_base();
    roots.extend(extra);
    roots
}

/// 沙箱启动失败类型。Unsupported 必须 fail closed，不得落回无沙箱执行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxLaunchError {
    /// 平台或内核不支持所需机制（Landlock ABI=0、sandbox-exec 缺失）。
    Unsupported(&'static str),
    /// 沙箱环境搭建失败（策略文件、ruleset 等）。
    Setup(String),
    /// 进程启动失败。
    Exec(String),
}

impl fmt::Display for SandboxLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SandboxLaunchError::Unsupported(why) => write!(f, "sandbox unsupported: {why}"),
            SandboxLaunchError::Setup(what) => write!(f, "sandbox setup failed: {what}"),
            SandboxLaunchError::Exec(what) => write!(f, "sandbox exec failed: {what}"),
        }
    }
}
