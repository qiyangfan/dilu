//! Linux：Landlock（文件系统与 TCP 端口）+ seccomp（socket 家族/类型限制）。
//!
//! ADR-0020：规则构造在父进程完成，真正安装发生在「同一可执行文件的 helper
//! 隐藏模式」子进程内——helper 先建 user/mount/network namespace 与只读挂载，
//! 经 readiness 管道向父进程握手后安装 Landlock/seccomp 并 exec 目标命令。
//! 任何一步失败 helper 都以非零退出，父进程报 Setup/Exec 错，不落回直连。

#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
pub use linux_impl::{LinuxLauncher, network_deny_filter};
#[cfg(target_os = "linux")]
pub(crate) use linux_impl::{enforce_landlock_and_seccomp, prepare_landlock};

/// 非 Linux 平台的占位实现：保持编译矩阵完整，行为统一 fail closed。
#[cfg(not(target_os = "linux"))]
pub use non_linux::LinuxLauncher;

#[cfg(not(target_os = "linux"))]
mod non_linux {
    use crate::policy::{SandboxLaunchError, SandboxPolicy};
    use crate::{CommandSpec, SandboxLauncher};

    pub struct LinuxLauncher;

    impl LinuxLauncher {
        pub fn new() -> Self {
            Self
        }
    }

    impl Default for LinuxLauncher {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SandboxLauncher for LinuxLauncher {
        fn launch(
            &self,
            _command: &CommandSpec,
            _policy: &SandboxPolicy,
        ) -> Result<std::process::Child, SandboxLaunchError> {
            Err(SandboxLaunchError::Unsupported(
                "linux launcher on non-linux platform",
            ))
        }
    }
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use std::collections::BTreeMap;
    use std::io::Write as _;
    use std::os::unix::process::CommandExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use landlock::{
        ABI, Access, AccessFs, AccessNet, CompatLevel, Compatible, NetPort, PathBeneath, PathFd,
        Ruleset, RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetStatus,
    };
    use seccompiler::{
        BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
        SeccompRule, TargetArch,
    };

    use crate::helper::{
        HELPER_ARG, HELPER_EXEC_FD, HELPER_PROTOCOL_VERSION, HELPER_READY_FD, HelperRequest,
    };
    use crate::policy::{SandboxLaunchError, SandboxPolicy};
    use crate::{CommandSpec, SandboxLauncher};

    /// readiness 握手等待上限：namespace/挂载/relay 就绪通常亚秒级。
    const READY_TIMEOUT: Duration = Duration::from_secs(10);
    /// exec 宽限窗口：ready 字节后 helper 立即 exec，失败在此窗口内显式报错。
    const EXEC_GRACE: Duration = Duration::from_millis(300);
    const READY_POLL: Duration = Duration::from_millis(100);

    pub struct LinuxLauncher;

    impl LinuxLauncher {
        pub fn new() -> Self {
            Self
        }
    }

    impl Default for LinuxLauncher {
        fn default() -> Self {
            Self::new()
        }
    }

    /// 编译网络隔离过滤器。默认拒绝 IPv4/IPv6/NETLINK；有代理端口时仅允许
    /// TCP socket，目的端口由 Landlock 限到 relay 端口。Unix socket 保留给
    /// 本地工具；io_uring 全家拒绝（可绕过 seccomp 网络裁决的内核接口，
    /// 目标命令无正当需要）。
    pub fn network_deny_filter(
        egress_open_port: Option<u16>,
    ) -> Result<BpfProgram, SandboxLaunchError> {
        let arch = TargetArch::try_from(std::env::consts::ARCH)
            .map_err(|e| SandboxLaunchError::Setup(format!("unsupported arch for seccomp: {e}")))?;
        // seccompiler 0.5.0 的规则表键为 i64（syscall 号类型）。
        let socket_syscall: i64 = match arch {
            TargetArch::x86_64 => 41,                         // __NR_socket on x86_64
            TargetArch::aarch64 | TargetArch::riscv64 => 198, // __NR_socket on these ABIs
        };
        let mut rules = Vec::new();
        match egress_open_port {
            None => rules.push(socket_rule(vec![condition(0, SeccompCmpOp::Ne, 1)?])?),
            Some(_) => {
                // Keep AF_UNIX and TCP sockets only; Landlock limits TCP destination ports.
                rules.push(socket_rule(vec![
                    condition(0, SeccompCmpOp::Ne, 1)?,
                    condition(0, SeccompCmpOp::Ne, 2)?,
                    condition(0, SeccompCmpOp::Ne, 10)?,
                ])?);
                for family in [2u64, 10u64] {
                    // The lower four type bits contain SOCK_* values.
                    for socket_type in 0u64..16 {
                        if socket_type != 1 {
                            rules.push(socket_rule(vec![
                                condition(0, SeccompCmpOp::Eq, family)?,
                                SeccompCondition::new(
                                    1,
                                    SeccompCmpArgLen::Dword,
                                    SeccompCmpOp::MaskedEq(0x0f),
                                    socket_type,
                                )
                                .map_err(seccomp_error)?,
                            ])?);
                        }
                    }
                    // IP protocol 0 is TCP only by kernel default for SOCK_STREAM; 6 is explicit TCP.
                    // 若未来放行非 stream type，此条需重审（评审 P2 留痕）。
                    rules.push(socket_rule(vec![
                        condition(0, SeccompCmpOp::Eq, family)?,
                        SeccompCondition::new(
                            1,
                            SeccompCmpArgLen::Dword,
                            SeccompCmpOp::MaskedEq(0x0f),
                            1,
                        )
                        .map_err(seccomp_error)?,
                        condition(2, SeccompCmpOp::Ne, 0)?,
                        condition(2, SeccompCmpOp::Ne, 6)?,
                    ])?);
                }
            }
        }
        // io_uring 三 syscall：空 vec = 仅按 syscall 号匹配 = 命中 match_action(Errno(1)) = 恒 EPERM
        // （seccompiler filter.rs 语义；design D4.4）。不得照「空规则集=不匹配」理解，否则封锁会静默反转。
        // x86_64 与 aarch64/riscv64 三个 ABI 同号。
        let io_uring_denies: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::from([
            (425i64, Vec::new()), // io_uring_setup
            (426i64, Vec::new()), // io_uring_enter
            (427i64, Vec::new()), // io_uring_register
        ]);
        let mut syscall_map = BTreeMap::from([(socket_syscall, rules)]);
        syscall_map.extend(io_uring_denies);
        let filter = SeccompFilter::new(
            syscall_map,
            SeccompAction::Allow,
            SeccompAction::Errno(1), // EPERM
            arch,
        )
        .map_err(seccomp_error)?;
        BpfProgram::try_from(filter).map_err(seccomp_error)
    }

    fn condition(
        argument: u8,
        operation: SeccompCmpOp,
        value: u64,
    ) -> Result<SeccompCondition, SandboxLaunchError> {
        SeccompCondition::new(argument, SeccompCmpArgLen::Dword, operation, value)
            .map_err(seccomp_error)
    }

    fn socket_rule(conditions: Vec<SeccompCondition>) -> Result<SeccompRule, SandboxLaunchError> {
        SeccompRule::new(conditions).map_err(seccomp_error)
    }

    fn seccomp_error(error: impl std::fmt::Display) -> SandboxLaunchError {
        SandboxLaunchError::Setup(format!("seccomp: {error}"))
    }

    /// helper 侧 Landlock + seccomp 安装（在 helper 进程内调用）。
    /// 任何未完全生效（内核不支持、AppArmor 干预）都算失败——fail closed。
    pub(crate) fn enforce_landlock_and_seccomp(
        ruleset: RulesetCreated,
        filter: &BpfProgram,
    ) -> Result<(), SandboxLaunchError> {
        let status = ruleset
            .restrict_self()
            .map_err(|_| SandboxLaunchError::Setup("Landlock enforcement failed".to_owned()))?;
        if status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs {
            return Err(SandboxLaunchError::Setup(
                "Landlock ruleset was not fully enforced".to_owned(),
            ));
        }
        seccompiler::apply_filter(filter)
            .map_err(|_| SandboxLaunchError::Setup("seccomp enforcement failed".to_owned()))?;
        Ok(())
    }

    /// git 元数据挂载目标：workspace/.git 存在（目录或 worktree 文件）即交给
    /// helper 校验挂载；不存在（纯目录仓库初始化前）传空段 = 无挂载。
    fn git_metadata_target(workspace: &Path) -> PathBuf {
        let candidate = workspace.join(".git");
        if candidate.symlink_metadata().is_ok() {
            candidate
        } else {
            PathBuf::new()
        }
    }

    impl SandboxLauncher for LinuxLauncher {
        fn launch(
            &self,
            command: &CommandSpec,
            policy: &SandboxPolicy,
        ) -> Result<std::process::Child, SandboxLaunchError> {
            // helper 载体 = 当前可执行文件；测试壳（libtest）不认 HELPER_ARG，
            // 用环境变量注入真实二进制路径作为测试缝（仅父进程读取，
            // helper 进程 env_clear 后不可见）。
            let exe = match std::env::var_os("DILU_SANDBOX_HELPER_EXE") {
                Some(path) => PathBuf::from(path),
                None => std::env::current_exe()
                    .map_err(|e| SandboxLaunchError::Setup(format!("current exe: {e}")))?,
            };
            let relay_port = policy.network_open_port.unwrap_or(0);
            if relay_port > 0 && policy.egress_socket_path.is_none() {
                return Err(SandboxLaunchError::Setup(
                    "egress relay requested without bridge socket".to_owned(),
                ));
            }
            let mut target_argv = Vec::with_capacity(1 + command.args.len());
            target_argv.push(command.program.as_os_str().as_encoded_bytes().to_vec());
            for arg in &command.args {
                // CommandSpec.args 是 Vec<String>；转字节向量给 helper argv。
                target_argv.push(arg.as_bytes().to_vec());
            }
            let request = HelperRequest {
                version: HELPER_PROTOCOL_VERSION,
                relay_port,
                bridge_socket: policy
                    .egress_socket_path
                    .as_ref()
                    .map(|p| p.as_os_str().as_encoded_bytes().to_vec())
                    .unwrap_or_default(),
                workspace: policy.workspace.as_os_str().as_encoded_bytes().to_vec(),
                git_metadata: git_metadata_target(&policy.workspace)
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec(),
                target_argv,
            };
            let encoded = request
                .encode()
                .map_err(|e| SandboxLaunchError::Setup(e.to_string()))?;

            // readiness 管道：O_CLOEXEC 写端由 pre_exec dup2 到固定 fd 100。
            // exec 信号管道：同用 O_CLOEXEC；helper exec 成功时内核自动关闭
            // 写端（父读到 EOF = exec 成功），失败时 helper 写错误字节后退出。
            let mut pipe_fds = [0 as libc::c_int; 2];
            // SAFETY: pipe2 仅产出两个 fd；失败路径无资源泄漏。
            let rc = unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) };
            if rc != 0 {
                return Err(SandboxLaunchError::Setup(format!(
                    "readiness pipe: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let (read_fd, write_fd) = (pipe_fds[0], pipe_fds[1]);
            let mut exec_pipe_fds = [0 as libc::c_int; 2];
            // SAFETY: 同上。
            let rc = unsafe { libc::pipe2(exec_pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) };
            if rc != 0 {
                // SAFETY: read_fd 为合法 fd。
                unsafe { libc::close(read_fd) };
                return Err(SandboxLaunchError::Setup(format!(
                    "exec signal pipe: {}",
                    std::io::Error::last_os_error()
                )));
            }
            let (exec_read_fd, exec_write_fd) = (exec_pipe_fds[0], exec_pipe_fds[1]);

            let mut cmd = Command::new(&exe);
            cmd.arg(HELPER_ARG).current_dir(&command.cwd).env_clear();
            for (name, value) in &command.environment {
                cmd.env(name, value);
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            // SAFETY: child-only 闭包，仅做 dup2/close 三个 fd 操作；父进程
            // 保留自己的 read_fd/write_fd 副本，不执行任何沙箱安装 syscall。
            unsafe {
                cmd.pre_exec(move || {
                    if libc::dup2(write_fd, HELPER_READY_FD) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::dup2(exec_write_fd, HELPER_EXEC_FD) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    libc::close(write_fd);
                    libc::close(exec_write_fd);
                    libc::close(read_fd);
                    libc::close(exec_read_fd);
                    Ok(())
                });
            }
            let spawned = cmd.spawn();
            // 父进程立即关写端：helper 读到请求 EOF 后才开始装配；exec 信号
            // 管道写端同理，父侧只留读端。
            // SAFETY: write_fd/exec_write_fd 为 pipe2 产出的合法 fd，且已随
            // dup2 进入子进程。
            unsafe {
                libc::close(write_fd);
                libc::close(exec_write_fd);
            }
            let mut child = match spawned {
                Ok(child) => child,
                Err(error) => {
                    // SAFETY: read_fd/exec_read_fd 为合法 fd；子进程 spawn
                    // 失败后无其他持有者。
                    unsafe {
                        libc::close(read_fd);
                        libc::close(exec_read_fd);
                    }
                    return Err(SandboxLaunchError::Exec(error.to_string()));
                }
            };

            // 请求先写（helper 第一步就是读 stdin 到 EOF）。
            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| SandboxLaunchError::Setup("helper stdin unavailable".to_owned()))?;
            if let Err(error) = stdin.write_all(&encoded) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SandboxLaunchError::Setup(format!(
                    "helper request write: {error}"
                )));
            }
            drop(stdin);

            wait_for_ready(&mut child, read_fd, exec_read_fd)?;
            // SAFETY: read_fd/exec_read_fd 为合法 fd；握手完成后父进程不再使用。
            unsafe {
                libc::close(read_fd);
                libc::close(exec_read_fd);
            }
            Ok(child)
        }
    }

    /// 等待 helper readiness：字节 0x01 = namespace/挂载就绪；EOF/退出 =
    /// 装配失败（读 stderr 归因）；超时杀掉报错。ready 后等 exec 信号管道
    /// EOF（O_CLOEXEC：exec 成功 = 内核关写端；失败 = helper 写错误字节），
    /// 之后的失败由调用方按退出码看见。
    fn wait_for_ready(
        child: &mut std::process::Child,
        read_fd: libc::c_int,
        exec_read_fd: libc::c_int,
    ) -> Result<(), SandboxLaunchError> {
        let deadline = Instant::now() + READY_TIMEOUT;
        let mut byte = [0u8; 1];
        loop {
            let mut poll_fd = libc::pollfd {
                fd: read_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll 只消费栈上 pollfd 数组；超时 100ms 后返回。
            let rc = unsafe { libc::poll(&mut poll_fd, 1, READY_POLL.as_millis() as i32) };
            if rc < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(SandboxLaunchError::Setup(format!(
                    "readiness poll: {error}"
                )));
            }
            if rc > 0 {
                // SAFETY: poll 已报告可读/关闭，单字节 read 不会阻塞。
                let n = unsafe { libc::read(read_fd, byte.as_mut_ptr().cast(), 1) };
                if n == 1 && byte[0] == 1 {
                    return wait_exec_signal(child, exec_read_fd);
                }
                if n == 0 || (poll_fd.revents & libc::POLLHUP) != 0 {
                    return Err(helper_failure(child, "helper exited before readiness"));
                }
                if n < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.kind() != std::io::ErrorKind::Interrupted {
                        return Err(SandboxLaunchError::Setup(format!(
                            "readiness read: {error}"
                        )));
                    }
                }
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|e| SandboxLaunchError::Exec(e.to_string()))?
            {
                return Err(helper_failure(
                    child,
                    &format!("helper exited early with {status}"),
                ));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SandboxLaunchError::Setup(
                    "helper did not become ready in time".to_owned(),
                ));
            }
        }
    }

    /// 等 exec 信号：EOF = exec 成功（O_CLOEXEC 内核关写端）；错误字节 =
    /// exec 失败（读 stderr 归因）；超时同样按失败处理（helper 卡死）。
    fn wait_exec_signal(
        child: &mut std::process::Child,
        exec_read_fd: libc::c_int,
    ) -> Result<(), SandboxLaunchError> {
        let deadline = Instant::now() + EXEC_GRACE;
        let mut byte = [0u8; 1];
        loop {
            let mut poll_fd = libc::pollfd {
                fd: exec_read_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll 只消费栈上 pollfd 数组；超时 100ms 后返回。
            let rc = unsafe { libc::poll(&mut poll_fd, 1, READY_POLL.as_millis() as i32) };
            if rc < 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() == std::io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(SandboxLaunchError::Setup(format!(
                    "exec signal poll: {error}"
                )));
            }
            if rc > 0 {
                // SAFETY: poll 已报告可读/关闭，单字节 read 不会阻塞。
                let n = unsafe { libc::read(exec_read_fd, byte.as_mut_ptr().cast(), 1) };
                if n == 0 {
                    return Ok(());
                }
                if n > 0 {
                    return Err(helper_failure(
                        child,
                        &format!("helper exec failed ({})", byte[0]),
                    ));
                }
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::Interrupted {
                    return Err(SandboxLaunchError::Setup(format!(
                        "exec signal read: {error}"
                    )));
                }
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|e| SandboxLaunchError::Exec(e.to_string()))?
            {
                return Err(helper_failure(
                    child,
                    &format!("helper exited before exec signal with {status}"),
                ));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(SandboxLaunchError::Setup(
                    "helper did not signal exec in time".to_owned(),
                ));
            }
        }
    }

    /// helper 装配/exec 失败归因：杀掉残留进程，读 stderr 摘要进错误文本。
    fn helper_failure(child: &mut std::process::Child, context: &str) -> SandboxLaunchError {
        let _ = child.kill();
        let _ = child.wait();
        let mut detail = String::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_string(&mut stderr, &mut detail);
        }
        let detail = detail.trim();
        SandboxLaunchError::Setup(if detail.is_empty() {
            context.to_owned()
        } else {
            format!("{context}: {detail}")
        })
    }

    /// Landlock 规则集构造（父进程与 helper 共用）：workspace 可写、只读根
    /// 只读；egress 时另需 AccessNet V4（内核 6.7+，HardRequirement 不满足即错）。
    pub(crate) fn prepare_landlock(
        policy: &SandboxPolicy,
    ) -> Result<RulesetCreated, SandboxLaunchError> {
        let filesystem_access = AccessFs::from_all(ABI::V1);
        let mut builder = Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(filesystem_access)
            .map_err(|e| SandboxLaunchError::Setup(format!("handle fs: {e}")))?;
        if !policy.network_enabled && policy.network_open_port.is_some() {
            if policy.network_open_port == Some(0) {
                return Err(SandboxLaunchError::Setup(
                    "egress proxy port must be nonzero".to_owned(),
                ));
            }
            builder = builder
                .handle_access(AccessNet::from_all(ABI::V4))
                .map_err(|e| SandboxLaunchError::Setup(format!("handle network: {e}")))?;
        }
        let mut ruleset = builder
            .create()
            .map_err(|_| SandboxLaunchError::Unsupported("Landlock ruleset unavailable"))?;
        ruleset = ruleset
            .add_rule(PathBeneath::new(
                PathFd::new(&policy.workspace)
                    .map_err(|e| SandboxLaunchError::Setup(format!("workspace path: {e}")))?,
                filesystem_access,
            ))
            .map_err(|e| SandboxLaunchError::Setup(format!("workspace rule: {e}")))?;
        for root in &policy.readonly_roots {
            if !root.exists() {
                continue;
            }
            ruleset = ruleset
                .add_rule(PathBeneath::new(
                    PathFd::new(root)
                        .map_err(|e| SandboxLaunchError::Setup(format!("readonly path: {e}")))?,
                    AccessFs::from_read(ABI::V1),
                ))
                .map_err(|e| SandboxLaunchError::Setup(format!("readonly rule: {e}")))?;
        }
        if !policy.network_enabled
            && let Some(port) = policy.network_open_port
        {
            // Ephemeral local TCP ports are allowed for an outbound connection;
            // the relay port is the only connect target. Landlock cannot restrict
            // destination IP; the allowlist verdict stays in the host proxy.
            ruleset = ruleset
                .add_rule(NetPort::new(0, AccessNet::BindTcp))
                .map_err(|e| SandboxLaunchError::Setup(format!("ephemeral bind rule: {e}")))?;
            ruleset = ruleset
                .add_rule(NetPort::new(port, AccessNet::ConnectTcp))
                .map_err(|e| SandboxLaunchError::Setup(format!("relay connect rule: {e}")))?;
        }
        Ok(ruleset)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::linux_impl::network_deny_filter;

    #[test]
    fn network_filters_compile_with_and_without_egress() {
        assert!(
            !network_deny_filter(None)
                .expect("default filter")
                .is_empty()
        );
        assert!(
            !network_deny_filter(Some(45678))
                .expect("proxy filter")
                .is_empty()
        );
    }
}

#[cfg(not(target_os = "linux"))]
#[cfg(test)]
mod tests {
    #[test]
    fn linux_launcher_is_unavailable_off_linux() {
        use crate::{CommandSpec, LinuxLauncher, SandboxLauncher, default_policy};
        use std::path::PathBuf;

        let workspace = std::env::current_dir().expect("current dir");
        let spec = CommandSpec {
            program: PathBuf::from("true"),
            args: Vec::new(),
            cwd: workspace.clone(),
            environment: Vec::new(),
        };
        let error = LinuxLauncher::new()
            .launch(&spec, &default_policy(&workspace))
            .expect_err("Linux launcher must fail closed off Linux");
        assert!(matches!(error, crate::SandboxLaunchError::Unsupported(_)));
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_impl_tests {
    use super::linux_impl::network_deny_filter;

    #[test]
    fn network_deny_filter_compiles_for_current_target() {
        assert!(network_deny_filter(None).is_ok());
        assert!(network_deny_filter(Some(45678)).is_ok());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod parent_unrestricted_test {
    use crate::{CommandSpec, LinuxLauncher, SandboxLauncher, default_policy};
    use std::net::TcpListener;
    use std::path::PathBuf;

    /// helper 协议端到端（需 Linux 主机 + unprivileged userns）：子进程被限
    /// （写外失败、断网），父进程不受任何限制。单测壳不认 HELPER_ARG，
    /// helper 载体经环境变量注入 tests/helper-carrier 二进制。
    #[test]
    fn child_is_restricted_without_restricting_parent() {
        // cargo 对 [[test]] 载体的落盘位置随 rustc 版本不同：deps/ 或
        // build/<pkg>/<hash>/out/。两处都找，找不到即报错。
        let test_exe = std::env::current_exe().expect("current exe");
        let carrier = test_exe
            .parent()
            .map(|dir| dir.join("helper_carrier"))
            .filter(|p| p.exists())
            .or_else(|| {
                // build 落盘布局：build/<pkg>/<hash>/out/。测试壳 exe 自身就在
                // 该 out/ 下（Linux），沿祖先找 build 目录；找不到再退相对路径。
                let build_dir = test_exe
                    .ancestors()
                    .find(|p| p.file_name().is_some_and(|n| n == "build"))
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("target/debug/build"));
                std::fs::read_dir(build_dir)
                    .ok()?
                    .filter_map(|entry| entry.ok())
                    .map(|entry| {
                        // cargo 1.98：包名目录（dilu-sandbox/）下每目标一个 hash 子目录。
                        let pkg = entry.path().join("dilu-sandbox");
                        if pkg.is_dir() { pkg } else { entry.path() }
                    })
                    .flat_map(|pkg_dir| match std::fs::read_dir(pkg_dir) {
                        Ok(entries) => entries
                            .filter_map(|e| e.ok())
                            .map(|e| e.path())
                            .collect::<Vec<_>>(),
                        Err(_) => Vec::new(),
                    })
                    .filter_map(|hash_dir| {
                        let out = hash_dir.join("out");
                        if !out.is_dir() {
                            return None;
                        }
                        std::fs::read_dir(&out)
                            .ok()?
                            .filter_map(|e| e.ok())
                            .find(|e| {
                                let name = e.file_name();
                                let name = name.to_string_lossy();
                                name.starts_with("helper_carrier-") && !name.ends_with(".d")
                            })
                            .map(|e| e.path())
                    })
                    .next()
            })
            .expect("helper-carrier binary (cargo test builds tests/)");
        // SAFETY: 测试进程单线程设置进程级环境变量，无并发读写。
        unsafe { std::env::set_var("DILU_SANDBOX_HELPER_EXE", &carrier) };
        let workspace = std::env::current_dir().expect("current dir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let blocked_path = outside.path().join("child-write-probe");
        let spec = CommandSpec {
            program: PathBuf::from("/usr/bin/touch"),
            args: vec![blocked_path.to_string_lossy().into_owned()],
            cwd: workspace.clone(),
            environment: Vec::new(),
        };
        let mut child = LinuxLauncher::new()
            .launch(&spec, &default_policy(&workspace))
            .expect("userns + Landlock enabled Linux host required");
        assert!(!child.wait().expect("wait for child").success());
        assert!(!blocked_path.exists(), "child wrote outside the workspace");

        // The same operations remain available to the parent process after spawn.
        std::fs::write(&blocked_path, b"parent remains unrestricted").expect("parent file write");
        assert!(TcpListener::bind(("127.0.0.1", 0)).is_ok());
    }
}
