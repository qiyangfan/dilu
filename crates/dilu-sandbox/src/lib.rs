//! OS 级命令沙箱：macOS Seatbelt 动态 SBPL、Linux Landlock + seccomp、Windows 简版降级。
//!
//! unsafe 集中在本 crate（宪法 Article 9 / ADR-0005）：新增 unsafe 面先立 ADR。
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod helper;
pub use helper::HELPER_ARG;
pub mod linux;
pub mod policy;
pub mod seatbelt;

pub use linux::LinuxLauncher;
use policy::readonly_roots;
pub use policy::{SandboxLaunchError, SandboxPolicy};
pub use seatbelt::MacosLauncher;

use std::path::{Path, PathBuf};
use std::process::Child;

/// 命令启动请求：argv、工作目录、环境（调用方已做密钥减法，本层再兜一层）。
/// args/environment 用 `OsString` 保真（收敛K）：非 UTF-8 参数/env 不再被
/// 上游 lossy 改写，helper 协议的原始字节设计在整条链路成立。
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<std::ffi::OsString>,
    pub cwd: PathBuf,
    pub environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
}

/// 平台沙箱启动器统一入口。
pub trait SandboxLauncher: Send + Sync {
    fn launch(
        &self,
        command: &CommandSpec,
        policy: &SandboxPolicy,
    ) -> Result<Child, SandboxLaunchError>;
}

/// 返回当前平台的启动器；Windows 返回 None（首版简版，明示降级，ADR-0005）。
pub fn platform_launcher() -> Option<Box<dyn SandboxLauncher>> {
    match std::env::consts::OS {
        "macos" => Some(Box::new(MacosLauncher::new())),
        "linux" => Some(Box::new(LinuxLauncher::new())),
        _ => None,
    }
}

/// Windows 降级警告（结果附文，诚实口径）。
pub const WINDOWS_DOWNGRADE_WARNING: &str = "WARNING: OS-level sandbox is not enabled on this platform; only application-layer permissions apply.";

/// 从工作区推导默认策略：workspace 可写、执行链只读、.git 只读、网络关。
pub fn default_policy(workspace: &Path) -> SandboxPolicy {
    // SBPL/Landlock 对符号链接解析敏感（macOS /var/folders → /private/var/folders
    // 真机验证：不规范化则写 allow 不生效），统一取真实路径。
    let workspace = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    // 只读根统一为 .git 一项（P2 死配置清理）：读全树决策下 /System 与
    // dyld 目录在 macOS 无执行语义（file-read* 已放行全树），空转条目
    // 误导「macOS 有读围栏」的判断；写拒绝两侧平台都从 readonly_roots 派生。
    let readonly_roots = readonly_roots([workspace.join(".git")]);
    SandboxPolicy {
        workspace: workspace.to_path_buf(),
        readonly_roots,
        network_enabled: false,
        network_open_port: None,
        egress_socket_path: None,
    }
}
