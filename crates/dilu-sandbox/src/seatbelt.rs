//! macOS Seatbelt：动态生成 SBPL 策略并经 `sandbox-exec` 执行。
//!
//! 结构参考 codex-rs `sandboxing/src/seatbelt.rs`（Apache-2.0）的「deny default +
//! 逐项放行」骨架，未逐行搬运；条目按本仓最小需求裁剪。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::policy::{SandboxLaunchError, SandboxPolicy};
use crate::{CommandSpec, SandboxLauncher};

pub struct MacosLauncher {
    sandbox_exec: Result<PathBuf, &'static str>,
}

impl MacosLauncher {
    pub fn new() -> Self {
        Self {
            sandbox_exec: which("sandbox-exec").ok_or("sandbox-exec not found on PATH"),
        }
    }
}

impl Default for MacosLauncher {
    fn default() -> Self {
        Self::new()
    }
}

impl SandboxLauncher for MacosLauncher {
    fn launch(
        &self,
        command: &CommandSpec,
        policy: &SandboxPolicy,
    ) -> Result<std::process::Child, SandboxLaunchError> {
        let sandbox_exec = match &self.sandbox_exec {
            Ok(path) => path.clone(),
            Err(why) => return Err(SandboxLaunchError::Unsupported(why)),
        };
        let policy_path = policy.workspace.to_str().ok_or_else(|| {
            SandboxLaunchError::Setup("workspace path must be valid UTF-8 for SBPL".to_owned())
        })?;
        if !policy.workspace.is_absolute() || policy_path.chars().any(char::is_control) {
            return Err(SandboxLaunchError::Setup(
                "workspace path is not safe for SBPL".to_owned(),
            ));
        }
        let profile = generate_sbpl(policy);
        // `-p` compiles the policy argument directly, so the workspace never needs a
        // temporary policy file that could follow a pre-planted symlink.
        let mut cmd = Command::new(&sandbox_exec);
        cmd.arg("-p")
            .arg(profile)
            .arg(&command.program)
            .args(&command.args)
            .current_dir(&command.cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .env_clear();
        for (name, value) in &command.environment {
            cmd.env(name, value);
        }
        cmd.spawn()
            .map_err(|error| SandboxLaunchError::Exec(error.to_string()))
    }
}

fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// 生成 SBPL：`(deny default)` 起步，放行工作区写、只读根读、只读根写拒绝、
/// 拒网络；执行链必需的 process 条目最小集。
/// 读面说明（ADR-0005）：「默认不可读全盘」的读权限差异化单列工期；本版
/// `file-read*` 放行 `/` 全树（dyld/共享缓存/编译链需要），写与网络严格围栏。
pub fn generate_sbpl(policy: &SandboxPolicy) -> String {
    let mut sb = String::from("(version 1)\n(deny default)\n");
    sb.push_str("(allow process-exec)\n(allow process-fork)\n");
    sb.push_str("(allow file-write-data (require-all (path \"/dev/null\") (vnode-type CHARACTER-DEVICE)))\n");
    // 读全树：macOS 动态链接器与共享缓存散布在 /usr/lib、/System、/private/var/db
    // 之外的多处（真机二分验证：逐子路径枚举必 Abort trap 6），收紧读面是后续工期。
    sb.push_str("(allow file-read* (subpath \"/\"))\n");
    let workspace = display(&policy.workspace);
    sb.push_str(&format!("(allow file-write* (subpath \"{workspace}\"))\n"));
    // 只读根派生写拒绝（P2 语义对齐）：readonly_roots 是 SandboxPolicy 的
    // 平台间共享契约，SBPL 侧同样消费（旧实现只 Linux Landlock 消费，
    // macOS 静默忽略且 .git 走硬编码双口径）。
    for root in &policy.readonly_roots {
        sb.push_str(&format!(
            "(deny file-write* (subpath \"{}\"))\n",
            display(root)
        ));
    }
    if policy.network_enabled {
        sb.push_str("(allow network*)\n");
    } else {
        sb.push_str("(deny network*)\n");
        // 出口代理开口（egress-proxy 联动）：仅放行 connect 到代理端口；
        // 其余 connect 仍被 (deny network*) 压住。None = 无开口（fail closed）。
        if let Some(port) = policy.network_open_port {
            sb.push_str(&format!(
                "(allow network-outbound (remote ip \"localhost:{port}\"))\n"
            ));
        }
    }
    sb
}

fn display(path: &Path) -> String {
    let mut escaped = String::new();
    for character in path.to_string_lossy().chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sbpl_profile_denies_default_and_network() {
        let policy = default_policy_fixture();
        let profile = generate_sbpl(&policy);
        assert!(profile.contains("(deny default)"));
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(allow file-read* (subpath \"/\"))"));
        assert!(profile.contains("(allow file-write* (subpath \"/ws\"))"));
        assert!(profile.contains("(deny file-write* (subpath \"/ws/.git\"))"));
        assert!(!profile.contains("(allow network*)"));
    }

    #[test]
    fn sbpl_profile_allows_network_when_enabled() {
        let policy = SandboxPolicy {
            network_enabled: true,
            ..default_policy_fixture()
        };
        let profile = generate_sbpl(&policy);
        assert!(profile.contains("(allow network*)"));
    }

    #[test]
    fn sbpl_path_strings_escape_quotes_and_backslashes() {
        let policy = SandboxPolicy {
            workspace: PathBuf::from(r#"/ws/a"b\c"#),
            ..default_policy_fixture()
        };
        let profile = generate_sbpl(&policy);
        assert!(profile.contains(r#"(allow file-write* (subpath "/ws/a\"b\\c"))"#));
    }

    fn default_policy_fixture() -> SandboxPolicy {
        SandboxPolicy {
            workspace: PathBuf::from("/ws"),
            readonly_roots: vec![PathBuf::from("/ws/.git"), PathBuf::from("/usr")],
            network_enabled: false,
            network_open_port: None,
            egress_socket_path: None,
        }
    }

    #[test]
    fn sbpl_profile_opens_only_proxy_port_when_egress_set() {
        let policy = SandboxPolicy {
            network_open_port: Some(45678),
            ..default_policy_fixture()
        };
        let profile = generate_sbpl(&policy);
        assert!(profile.contains("(deny network*)"));
        assert!(profile.contains("(allow network-outbound (remote ip \"localhost:45678\"))"));
        assert!(!profile.contains("(allow network*)"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_exec_allows_proxy_and_blocks_direct_network() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;

        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let target = TcpListener::bind(("127.0.0.1", 0)).expect("target listener");
        let target_port = target.local_addr().expect("target address").port();
        let target_thread = std::thread::spawn(move || {
            let (mut stream, _) = target.accept().expect("proxy tunnel accepted");
            let mut request = [0; 1024];
            let _ = stream.read(&mut request).expect("read tunneled request");
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .expect("write tunneled response");
        });
        let proxy = dilu_egress::EgressProxy::spawn(
            dilu_egress::AllowList::parse(&format!("127.0.0.1:{target_port}")),
            Arc::new(dilu_egress::SystemResolver),
        )
        .expect("start egress proxy");
        assert_ne!(proxy.port, target_port);
        let launcher = MacosLauncher::new();
        let policy = SandboxPolicy {
            network_open_port: Some(proxy.port),
            ..crate::default_policy(workspace.path())
        };
        let spec = |args: Vec<String>| CommandSpec {
            program: PathBuf::from("/usr/bin/curl"),
            args: args.into_iter().map(std::ffi::OsString::from).collect(),
            cwd: workspace.path().to_path_buf(),
            environment: vec![(
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/usr/bin:/bin"),
            )],
        };
        let proxied_url = format!("http://127.0.0.1:{target_port}/");
        let proxied = launcher
            .launch(
                &spec(vec![
                    "--silent".to_owned(),
                    "--show-error".to_owned(),
                    "--max-time".to_owned(),
                    "3".to_owned(),
                    "--proxytunnel".to_owned(),
                    "--proxy".to_owned(),
                    format!("http://127.0.0.1:{}", proxy.port),
                    proxied_url,
                ]),
                &policy,
            )
            .expect("launch proxied request")
            .wait_with_output()
            .expect("wait for proxied request");
        assert!(
            proxied.status.success(),
            "request through the permitted proxy failed: {}",
            String::from_utf8_lossy(&proxied.stderr)
        );
        assert_eq!(proxied.stdout, b"ok");
        target_thread.join().expect("join target listener");

        let direct_listener = TcpListener::bind(("127.0.0.1", 0)).expect("direct listener");
        let direct_port = direct_listener.local_addr().expect("direct address").port();
        assert_ne!(proxy.port, direct_port);
        let direct_url = format!("http://127.0.0.1:{direct_port}/");
        let direct = launcher
            .launch(
                &spec(vec![
                    "--silent".to_owned(),
                    "--show-error".to_owned(),
                    "--max-time".to_owned(),
                    "2".to_owned(),
                    "--noproxy".to_owned(),
                    "*".to_owned(),
                    direct_url,
                ]),
                &policy,
            )
            .expect("launch direct request")
            .wait_with_output()
            .expect("wait for direct request");
        assert!(!direct.status.success(), "direct network access succeeded");
        direct_listener
            .set_nonblocking(true)
            .expect("set nonblocking listener");
        assert!(
            matches!(
                direct_listener.accept(),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
            ),
            "direct connection reached its listener"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn real_sandbox_exec_blocks_outside_write_and_network() {
        // 真机验证：/ws 外写与 connect 均应失败；此处用本仓 workspace 的临时子目录。
        let dir = tempfile::tempdir().expect("tempdir");
        let policy = crate::default_policy(dir.path());
        let launcher = MacosLauncher::new();
        let outside = tempfile::tempdir().expect("outside tempdir");
        let outside_path = outside.path().join("child-write-probe");
        let spec = |program: &str, args: &[&str]| CommandSpec {
            program: PathBuf::from(program),
            args: args.iter().map(std::ffi::OsString::from).collect(),
            cwd: dir.path().to_path_buf(),
            environment: vec![(
                std::ffi::OsString::from("PATH"),
                std::ffi::OsString::from("/usr/bin:/bin"),
            )],
        };
        // 写工作区内：成功
        let inside = launcher
            .launch(&spec("/usr/bin/touch", &["inside.txt"]), &policy)
            .map(|mut c| c.wait().expect("wait"))
            .expect("launch inside");
        assert!(inside.success(), "write inside workspace must succeed");
        let outside_args = [std::ffi::OsString::from(&outside_path)];
        let outside = launcher
            .launch(
                &CommandSpec {
                    args: outside_args.to_vec(),
                    ..spec("/usr/bin/touch", &[])
                },
                &policy,
            )
            .map(|mut c| c.wait().expect("wait"))
            .expect("launch outside");
        assert!(!outside.success(), "write outside workspace must fail");
        assert!(
            !outside_path.exists(),
            "sandboxed child wrote outside workspace"
        );
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("listening socket");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let port = listener.local_addr().expect("listener address").port();
        let url = format!("http://127.0.0.1:{port}/");
        let net = launcher
            .launch(
                &spec("/usr/bin/curl", &["--max-time", "2", "-sS", &url]),
                &policy,
            )
            .map(|child| child.wait_with_output().expect("wait for curl"))
            .expect("launch net");
        assert!(!net.status.success(), "network access must be denied");
        assert!(
            matches!(
                listener.accept(),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
            ),
            "sandboxed curl reached a live local listener"
        );

        let env_output = launcher
            .launch(
                &CommandSpec {
                    environment: vec![
                        (
                            std::ffi::OsString::from("PATH"),
                            std::ffi::OsString::from("/usr/bin:/bin"),
                        ),
                        (
                            std::ffi::OsString::from("DILU_SANDBOX_TEST"),
                            std::ffi::OsString::from("visible"),
                        ),
                    ],
                    ..spec("/usr/bin/env", &[])
                },
                &policy,
            )
            .map(|child| child.wait_with_output().expect("wait for env"))
            .expect("launch env");
        assert!(env_output.status.success());
        let output = String::from_utf8_lossy(&env_output.stdout);
        assert!(output.contains("DILU_SANDBOX_TEST=visible"), "{output}");
        assert!(
            std::fs::read_dir(dir.path())
                .expect("read workspace")
                .all(|entry| {
                    !entry
                        .expect("workspace entry")
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".dilu-sandbox-")
                }),
            "launch left a sandbox policy file behind"
        );
    }
    /// 只读根契约跨平台对齐（P2）：readonly_roots 是 SandboxPolicy 的共享
    /// 字段，SBPL 侧同样消费——workspace 内自定义只读根派生 (deny
    /// file-write*)。旧实现字段在 macOS 静默忽略、.git 硬编码双口径。
    #[test]
    fn sbpl_profile_derives_write_denies_from_readonly_roots() {
        let policy = SandboxPolicy {
            readonly_roots: vec![PathBuf::from("/ws/.git"), PathBuf::from("/ws/vendor")],
            ..default_policy_fixture()
        };
        let profile = generate_sbpl(&policy);
        assert!(
            profile.contains("(deny file-write* (subpath \"/ws/.git\"))"),
            ".git readonly root must derive a write deny: {profile}"
        );
        assert!(
            profile.contains("(deny file-write* (subpath \"/ws/vendor\"))"),
            "custom readonly root must derive a write deny: {profile}"
        );
    }
}
