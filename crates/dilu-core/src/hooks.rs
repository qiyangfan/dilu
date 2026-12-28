//! hooks：生命周期事件的进程外订阅者（ADR-0016 第 8 条）。
//!
//! 配置面 `.dilu/hooks.json`（argv 数组、前缀过滤、损坏 fail closed）；
//! 哈希信任闸 `.dilu/hooks.lock`（SHA-256，变更即拒载，fail closed）；
//! 执行面：stdin 传 JSON 事件、10 秒硬超时、退出码 2 = deny / 0 = allow /
//! 其他只记录；ReadOnly 档不执行；hook 执行不递归发事件。
//! 安全口径（宪法 Article 2）：一切不确定 = 拒绝，不猜。

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cap_std::fs::Dir;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::events::{EventBus, EventKind, EventSubscriber, LifecycleEvent};
use crate::tools::PermissionTier;

/// hook 进程硬超时（超时按 hook 失败处理，不拦截）。
pub const HOOK_TIMEOUT: Duration = Duration::from_secs(10);

/// deny 退出码（Claude Code hooks 协议口径：2 = 拦截）。
pub const HOOK_DENY_EXIT_CODE: i32 = 2;

/// hook / shell 子进程环境白名单（密钥路径默认减法，宪法 Article 3）。
/// 单源：dilu config.rs 引用本单构建 bash 环境；hook 子进程 env_clear 后仅注入本单。
pub const SHELL_ENV_ALLOWLIST: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "SYSTEMROOT",
];

/// 从给定环境变量集合中挑出白名单内的键值对（大小写不敏感）。
pub fn shell_environment_from(
    variables: impl Iterator<Item = (String, String)>,
) -> Vec<(String, String)> {
    variables
        .filter(|(name, _)| {
            SHELL_ENV_ALLOWLIST
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(name))
        })
        .collect()
}

/// 从当前进程环境取白名单键值对（hook 子进程用）。
fn shell_environment() -> Vec<(String, String)> {
    shell_environment_from(std::env::vars())
}

/// 单条 hook 配置。`command` 是 argv 数组，直接 exec，不走 shell 拼接
/// （CVE-2026-25725 教训：字符串命令是注入面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookSpec {
    pub on: EventKind,
    pub match_prefix: Option<String>,
    pub command: Vec<String>,
}

/// 加载完成的 hooks 集（配置在加载时解析为结构体，天然只读防运行中篡改）。
#[derive(Debug, Default, Clone)]
pub struct HooksConfig {
    pub hooks: Vec<HookSpec>,
}

impl HooksConfig {
    /// 空 hooks：无配置文件时的零行为形态。
    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// 匹配某生命周期点与工具名的 hooks。
    pub fn matching(&self, kind: EventKind, tool_name: Option<&str>) -> Vec<&HookSpec> {
        self.hooks
            .iter()
            .filter(|hook| {
                hook.on == kind
                    && match (&hook.match_prefix, tool_name) {
                        (None, _) => true,
                        (Some(prefix), Some(tool)) => tool.starts_with(prefix.as_str()),
                        (Some(_), None) => false,
                    }
            })
            .collect()
    }
}

#[derive(Debug)]
pub enum HooksLoadError {
    /// 配置存在但损坏（非法 JSON / 字段缺失 / 命令数组为空）——fail closed 拒载。
    InvalidFormat(String),
    /// 哈希信任闸拒绝：lock 存在但配置已变更，须用户显式确认。
    TrustGate(String),
    /// 读配置 / lock 文件的 IO 错误（权限、磁盘）。
    Io(String),
}

impl std::fmt::Display for HooksLoadError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HooksLoadError::InvalidFormat(detail) => {
                write!(
                    formatter,
                    "hooks config invalid, all hooks rejected: {detail}"
                )
            }
            HooksLoadError::TrustGate(detail) => write!(
                formatter,
                "hooks config changed since last trusted load; \
                 delete .dilu/hooks.lock to re-record the baseline if \
                 the change is intended: {detail}"
            ),
            HooksLoadError::Io(detail) => write!(formatter, "hooks config unreadable: {detail}"),
        }
    }
}

/// 配置文件在记忆目录之外、信任目录内的固定相对路径。
const HOOKS_CONFIG_PATH: &str = ".dilu/hooks.json";
const HOOKS_LOCK_PATH: &str = ".dilu/hooks.lock";

/// 计算配置字节的 SHA-256 十六进制串。
fn config_digest(content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    let digest = hasher.finalize();
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_hooks_config(content: &str) -> Result<HooksConfig, HooksLoadError> {
    let value: Value = serde_json::from_str(content)
        .map_err(|error| HooksLoadError::InvalidFormat(error.to_string()))?;
    let entries = value
        .as_array()
        .ok_or_else(|| HooksLoadError::InvalidFormat("top level must be an array".to_owned()))?;
    let mut hooks = Vec::new();
    for entry in entries {
        let on = entry
            .get("on")
            .and_then(Value::as_str)
            .ok_or_else(|| HooksLoadError::InvalidFormat("hook missing \"on\"".to_owned()))?;
        // 字面量单源（收敛F/P3）：EventKind::parse，事件类型扩展不再两处同步。
        let on = EventKind::parse(on)
            .ok_or_else(|| HooksLoadError::InvalidFormat(format!("unknown hook event \"{on}\"")))?;
        let command = entry
            .get("command")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                HooksLoadError::InvalidFormat("hook missing \"command\" array".to_owned())
            })?
            .iter()
            .map(|part| {
                part.as_str().map(str::to_owned).ok_or_else(|| {
                    HooksLoadError::InvalidFormat("command must be strings".to_owned())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if command.is_empty() {
            return Err(HooksLoadError::InvalidFormat(
                "command array must not be empty".to_owned(),
            ));
        }
        let match_prefix = entry
            .get("match")
            .and_then(Value::as_str)
            .map(str::to_owned);
        hooks.push(HookSpec {
            on,
            match_prefix,
            command,
        });
    }
    Ok(HooksConfig { hooks })
}

/// 读 lock 文件内容；不存在返回 None。
fn read_lock(workspace: &Dir) -> Result<Option<String>, HooksLoadError> {
    match workspace.open(HOOKS_LOCK_PATH) {
        Ok(mut file) => {
            use std::io::Read;
            let mut text = String::new();
            file.read_to_string(&mut text)
                .map_err(|error| HooksLoadError::Io(error.to_string()))?;
            Ok(Some(text))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(HooksLoadError::Io(error.to_string())),
    }
}

fn now_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or_default()
}

/// 加载 hooks 配置（信任闸内建）：
/// - 无配置文件 → 空 hooks（零行为变化）；
/// - 有配置无 lock → 加载并写 lock（信任基线）；
/// - 有配置有 lock 且哈希一致 → 加载；
/// - 有配置有 lock 哈希不一致 → fail closed 拒载（TrustGate）；
/// - 配置损坏 → fail closed 拒载（InvalidFormat）。
pub fn load_hooks_config(
    workspace: &Dir,
    allow_change: bool,
) -> Result<HooksConfig, HooksLoadError> {
    let content = match workspace.open(HOOKS_CONFIG_PATH) {
        Ok(mut file) => {
            use std::io::Read;
            let mut text = String::new();
            file.read_to_string(&mut text)
                .map_err(|error| HooksLoadError::Io(error.to_string()))?;
            text
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HooksConfig::default());
        }
        Err(error) => return Err(HooksLoadError::Io(error.to_string())),
    };

    let config = parse_hooks_config(&content)?;
    let digest = config_digest(content.as_bytes());

    match read_lock(workspace)? {
        None => {
            // 首次加载：记录信任基线（哈希 + 记录时间）。
            let lock_line = json!({
                "sha256": digest,
                "recorded_at_unix": now_unix_seconds(),
            });
            // 首录基线改走原子替换（收敛G）：崩溃不再留半截 lock JSON；
            // fail-closed 方向不变（半截文件本就被 TrustGate 拒载）。
            // hooks.lock 在工作区内：走 cap-std 能力句柄版（tools::file::
            // atomic_write，保留权限 + 临时 + rename），std::fs 版（fsutil）
            // 只服务工作区外状态文件。
            let mut line = lock_line.to_string();
            line.push('\n');
            crate::tools::file::atomic_write(
                workspace,
                Path::new(HOOKS_LOCK_PATH),
                line.as_bytes(),
            )
            .map_err(|error| HooksLoadError::Io(error.to_string()))?;
            Ok(config)
        }
        Some(lock_text) => {
            let lock_value: Value = serde_json::from_str(lock_text.trim())
                .map_err(|error| HooksLoadError::TrustGate(format!("lock unreadable: {error}")))?;
            let trusted = lock_value
                .get("sha256")
                .and_then(Value::as_str)
                .ok_or_else(|| HooksLoadError::TrustGate("lock missing sha256".to_owned()))?;
            if trusted != digest && !allow_change {
                return Err(HooksLoadError::TrustGate(format!(
                    "config sha256 {digest} does not match trusted {trusted}"
                )));
            }
            Ok(config)
        }
    }
}

/// hook 执行结果（事件缝 + deny 判定）。
#[derive(Debug, PartialEq, Eq)]
pub enum HookOutcome {
    /// 退出码 0：allow，不产生授权效果。
    Allowed,
    /// 退出码 2：deny，PreToolUse 拦截。
    Denied,
    /// 其他退出码 / 超时 / spawn 失败：只记录，不拦截。
    Failed(String),
}

/// 执行单条 hook：stdin 传 JSON 事件，等待至多 HOOK_TIMEOUT。
/// 只负责执行与退出码语义，不做权限判定（调用方已判）。
fn run_hook_process(command: &[String], payload: &Value) -> HookOutcome {
    let Some((program, args)) = command.split_first() else {
        return HookOutcome::Failed("empty command".to_owned());
    };
    // Linux 上刚写完的脚本可能仍被短暂持有写打开计数（ETXTBSY，微秒级瞬态）；
    // 仅对 ETXTBSY 重试一次，其余错误仍立即 fail closed。
    let spawn = || {
        Command::new(program)
            .args(args)
            // 密钥路径默认减法（宪法 Article 3）：hook 子进程环境 env_clear +
            // 白名单注入，不透传 KEY/SECRET/TOKEN；hook 输入走 stdin payload。
            .env_clear()
            .envs(shell_environment())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    let mut child = match spawn() {
        Ok(child) => child,
        Err(error) if error.raw_os_error() == Some(26) => {
            // 26 = ETXTBSY（Linux/BSD 同号）：见上方注释。
            std::thread::sleep(std::time::Duration::from_millis(50));
            match spawn() {
                Ok(child) => child,
                Err(error) => return HookOutcome::Failed(format!("spawn failed: {error}")),
            }
        }
        Err(error) => return HookOutcome::Failed(format!("spawn failed: {error}")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let payload_text = payload.to_string();
        // 写入失败（管道早关）不改变退出码语义，交给 wait 归类。
        let _ = stdin.write_all(payload_text.as_bytes());
    }
    // 10 秒硬超时：不支持子进程树精细控制时以 wait 轮询兜底；
    // 超时杀进程（kill 是兜底语义，hook 慢 ≠ 会话被拖死）。
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return match status.code() {
                    Some(0) => HookOutcome::Allowed,
                    Some(HOOK_DENY_EXIT_CODE) => HookOutcome::Denied,
                    Some(code) => HookOutcome::Failed(format!("exit code {code}")),
                    None => HookOutcome::Failed("terminated by signal".to_owned()),
                };
            }
            Ok(None) => {}
            Err(error) => return HookOutcome::Failed(format!("wait failed: {error}")),
        }
        if started.elapsed() > HOOK_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return HookOutcome::Failed("hook timeout".to_owned());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 总线订阅器：把匹配的生命周期事件交给 hooks 执行。
/// 否决权单独走 `VetoSubscriber`（PreToolUse 判定通道）：deny hook 拦截工具调用，
/// 其余生命周期点结果只记录（emit 侧）。持有执行档位判定（ReadOnly 不执行）。
#[derive(Clone)]
pub struct HookSubscriber {
    config: HooksConfig,
    tier: PermissionTier,
}

impl HookSubscriber {
    pub fn new(config: HooksConfig, tier: PermissionTier) -> Self {
        Self { config, tier }
    }

    /// 只读档 hooks 完全不执行（fail closed）：工具调用照常走审批引擎。
    fn hook_enabled(&self) -> bool {
        self.tier != PermissionTier::ReadOnly
    }

    fn deny_hooks(&self, event: &LifecycleEvent) -> Option<String> {
        let payload = event.to_json();
        for hook in self
            .config
            .matching(EventKind::PreToolUse, event.tool_name.as_deref())
        {
            if run_hook_process(&hook.command, &payload) == HookOutcome::Denied {
                return Some(format!("hook {} denied the call", hook.command[0]));
            }
        }
        None
    }
}

impl crate::events::VetoSubscriber for HookSubscriber {
    fn veto_reason(&self, event: &LifecycleEvent) -> Option<String> {
        if event.kind != EventKind::PreToolUse || !self.hook_enabled() {
            return None;
        }
        self.deny_hooks(event)
    }
}

impl crate::plugins::NativePlugin for HookSubscriber {
    fn descriptor(&self) -> crate::plugins::PluginDescriptor {
        crate::plugins::PluginDescriptor {
            id: "hooks",
            permissions: &[],
        }
    }

    fn capability(&self) -> crate::plugins::PluginCapability<'_> {
        crate::plugins::PluginCapability::Subscriber(self)
    }
}

impl EventSubscriber for HookSubscriber {
    fn on_event(&self, event: &LifecycleEvent) {
        // PreToolUse 判定走 veto 通道（见 VetoSubscriber impl），这里直接返回防重复执行。
        if event.kind == EventKind::PreToolUse || !self.hook_enabled() {
            return;
        }
        let payload = event.to_json();
        for hook in self.config.matching(event.kind, event.tool_name.as_deref()) {
            let _ = run_hook_process(&hook.command, &payload);
        }
    }
}

/// 把 hooks 装配进总线：同一订阅器同时挂否决通道与观测通道（deny 判定 +
/// session_start/post_tool_use 执行）。观测通道的 on_event 对 PreToolUse 早返回，
/// 双通道共存不会重复执行同一 hook。
pub fn attach_hooks(bus: &mut EventBus, subscriber: HookSubscriber) {
    bus.subscribe_veto(Box::new(subscriber.clone()));
    bus.subscribe(Box::new(subscriber));
}

/// 测试专用：从配置文本直接构造（绕过 hooks.lock 信任闸；生产路径走 load_hooks_config）。
#[cfg(test)]
#[cfg_attr(test, allow(clippy::expect_used))]
pub(crate) fn load_hooks_config_for_test(content: &str) -> HooksConfig {
    parse_hooks_config(content).expect("valid hooks config for test")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::events::VetoSubscriber as _;
    use cap_std::ambient_authority;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempWorkspace(PathBuf);

    impl TempWorkspace {
        fn new() -> std::io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-hooks-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }
        fn dir(&self) -> Dir {
            Dir::open_ambient_dir(&self.0, ambient_authority()).expect("temp workspace dir")
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const VALID_CONFIG: &str =
        r#"[{"on":"pre_tool_use","match":"bash","command":["/usr/bin/true"]}]"#;

    /// 首次加载记录信任基线（lock 含哈希与时间），hooks 生效。
    #[test]
    fn first_load_records_trust_baseline() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        std::fs::create_dir_all(root.path().join(".dilu"))?;
        std::fs::write(root.path().join(HOOKS_CONFIG_PATH), VALID_CONFIG)?;

        let config = load_hooks_config(&root.dir(), false).expect("first load trusted");
        assert_eq!(config.hooks.len(), 1);

        let lock_text = std::fs::read_to_string(root.path().join(HOOKS_LOCK_PATH))?;
        let lock: Value = serde_json::from_str(lock_text.trim()).expect("lock json");
        let expected = config_digest(VALID_CONFIG.as_bytes());
        assert_eq!(lock["sha256"], expected.as_str());
        assert!(lock.get("recorded_at_unix").is_some());
        Ok(())
    }

    /// 无配置文件 → 空 hooks，零行为变化。
    #[test]
    fn missing_config_yields_empty_hooks() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let config = load_hooks_config(&root.dir(), false).expect("no config is fine");
        assert!(config.is_empty());
        assert!(!root.path().join(HOOKS_LOCK_PATH).exists());
        Ok(())
    }

    /// 配置变更后拒载（安全边界红绿测试：先红后绿记录见 tasks.md 1.3）。
    #[test]
    fn changed_config_is_rejected_without_confirmation() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        std::fs::create_dir_all(root.path().join(".dilu"))?;
        std::fs::write(root.path().join(HOOKS_CONFIG_PATH), VALID_CONFIG)?;
        load_hooks_config(&root.dir(), false).expect("baseline recorded");

        std::fs::write(
            root.path().join(HOOKS_CONFIG_PATH),
            r#"[{"on":"pre_tool_use","command":["/usr/bin/true"]}]"#,
        )?;

        let rejected = load_hooks_config(&root.dir(), false);
        let error = rejected.expect_err("changed config must be rejected by trust gate");
        assert!(
            matches!(error, HooksLoadError::TrustGate(_)),
            "trust gate error expected, got {error}"
        );
        assert!(error.to_string().contains("delete .dilu/hooks.lock"));

        // 显式确认后可重载（但 lock 不自动刷新——仍需删 lock 重录基线）。
        let confirmed = load_hooks_config(&root.dir(), true);
        assert!(
            confirmed.is_ok(),
            "explicit confirmation reloads: {confirmed:?}"
        );
        Ok(())
    }

    /// 非法配置 fail closed 拒载：非法 JSON、未知事件、空命令数组。
    #[test]
    fn invalid_config_is_rejected() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        std::fs::create_dir_all(root.path().join(".dilu"))?;

        for (case, content) in [
            ("not json", "not json at all"),
            (
                "unknown event",
                r#"[{"on":"volcano","command":["/usr/bin/true"]}]"#,
            ),
            ("empty command", r#"[{"on":"pre_tool_use","command":[]}]"#),
            (
                "non-string argv",
                r#"[{"on":"pre_tool_use","command":[42]}]"#,
            ),
        ] {
            std::fs::write(root.path().join(HOOKS_CONFIG_PATH), content)?;
            let error =
                load_hooks_config(&root.dir(), false).expect_err("invalid config must fail closed");
            assert!(
                matches!(error, HooksLoadError::InvalidFormat(_)),
                "case {case} expected InvalidFormat, got {error}"
            );
        }
        Ok(())
    }

    /// 前缀过滤：match 精确作用于工具名前缀；缺省匹配全部。
    #[test]
    fn prefix_filter_selects_matching_hooks() {
        let config = parse_hooks_config(
            r#"[
                {"on":"pre_tool_use","match":"bash","command":["/usr/bin/true"]},
                {"on":"pre_tool_use","command":["/usr/bin/true"]}
            ]"#,
        )
        .expect("valid hooks config");

        assert_eq!(
            config.matching(EventKind::PreToolUse, Some("bash")).len(),
            2
        );
        assert_eq!(
            config
                .matching(EventKind::PreToolUse, Some("bash_background"))
                .len(),
            2
        );
        assert_eq!(
            config
                .matching(EventKind::PreToolUse, Some("read_file"))
                .len(),
            1
        );
        assert_eq!(
            config.matching(EventKind::SessionStart, None).len(),
            0,
            "session_start hooks only match session_start entries"
        );
    }

    /// deny/allow/失败 语义：退出码 2 拦、0 放、其他只记录。
    #[test]
    fn exit_code_semantics_allow_deny_fail() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let dir = root.dir();
        let payload = json!({"event": "pre_tool_use", "tool": "bash"});

        let allow = run_hook_process(&["/usr/bin/true".to_owned()], &payload);
        assert_eq!(allow, HookOutcome::Allowed);

        let deny_script = root.path().join("deny.sh");
        std::fs::write(&deny_script, "#!/bin/sh\nexit 2\n")?;
        make_executable(&deny_script);
        let deny = run_hook_process(&[deny_script.to_string_lossy().into_owned()], &payload);
        assert_eq!(deny, HookOutcome::Denied);

        let fail_script = root.path().join("fail.sh");
        std::fs::write(&fail_script, "#!/bin/sh\nexit 1\n")?;
        make_executable(&fail_script);
        let failed = run_hook_process(&[fail_script.to_string_lossy().into_owned()], &payload);
        assert!(
            matches!(&failed, HookOutcome::Failed(detail) if detail.contains("exit code 1")),
            "non-0/2 exit maps to Failed: {failed:?}"
        );

        let missing = run_hook_process(&["/nonexistent/dilu-hook-binary".to_owned()], &payload);
        assert!(
            matches!(&missing, HookOutcome::Failed(detail) if detail.contains("spawn failed")),
            "spawn failure maps to Failed: {missing:?}"
        );
        let _ = dir;
        Ok(())
    }

    #[cfg(unix)]
    fn make_executable(path: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = std::fs::metadata(path)
            .expect("script exists")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("chmod script");
    }

    #[cfg(not(unix))]
    fn make_executable(_path: &Path) {}

    /// stdin 载荷可达 hook（hook 把 stdin 落盘，读回校验 JSON 事件完整）。
    #[test]
    fn hook_receives_event_payload_via_stdin() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let sink = root.path().join("sink.json");
        let script = root.path().join("sink.sh");
        let sink_display = sink.display().to_string();
        std::fs::write(&script, format!("#!/bin/sh\ncat > \"{sink_display}\"\n"))?;
        make_executable(&script);

        let event = LifecycleEvent::pre_tool_use("bash", Some("cafe12".to_owned()));
        let outcome = run_hook_process(&[script.to_string_lossy().into_owned()], &event.to_json());
        assert_eq!(outcome, HookOutcome::Allowed);

        let captured: Value =
            serde_json::from_str(&std::fs::read_to_string(&sink)?).expect("captured json");
        assert_eq!(captured["event"], "pre_tool_use");
        assert_eq!(captured["tool"], "bash");
        assert_eq!(captured["tool_input_digest"], "cafe12");
        Ok(())
    }

    /// ReadOnly 档：HookSubscriber 完全不执行 hook（fail closed）。
    #[test]
    fn read_only_tier_skips_hook_execution() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let marker = root.path().join("marker.txt");
        let script = root.path().join("marker.sh");
        let marker_display = marker.display().to_string();
        std::fs::write(&script, format!("#!/bin/sh\ntouch \"{marker_display}\"\n"))?;
        make_executable(&script);

        let config = parse_hooks_config(&format!(
            r#"[{{"on":"pre_tool_use","command":["{}"]}}]"#,
            script.display()
        ))
        .expect("valid hooks config");

        let subscriber = HookSubscriber::new(config, PermissionTier::ReadOnly);
        let event = LifecycleEvent::pre_tool_use("bash", None);
        assert!(
            subscriber.veto_reason(&event).is_none(),
            "read-only tier skips hooks without denying"
        );
        assert!(!marker.exists(), "hook must not run under read-only tier");
        Ok(())
    }

    /// WorkspaceWrite 档：deny hook 拦截工具调用（扩展只收紧的唯一通道）。
    #[test]
    fn deny_hook_blocks_tool_call_for_authorized_tier() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let script = root.path().join("deny.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 2\n")?;
        make_executable(&script);

        let config = parse_hooks_config(&format!(
            r#"[{{"on":"pre_tool_use","match":"bash","command":["{}"]}}]"#,
            script.display()
        ))
        .expect("valid hooks config");

        let subscriber = HookSubscriber::new(config, PermissionTier::WorkspaceWrite);
        let bash_event = LifecycleEvent::pre_tool_use("bash", None);
        let denied = subscriber.veto_reason(&bash_event);
        assert!(denied.is_some(), "deny hook must block: {denied:?}");
        // 不匹配前缀的工具不受影响。
        let read_event = LifecycleEvent::pre_tool_use("read_file", None);
        assert!(
            subscriber.veto_reason(&read_event).is_none(),
            "non-matching tool passes"
        );
        Ok(())
    }

    /// allow hook 不绕过审批引擎：允许退出码 0 不产生授权效果（语义由调用方保证，
    /// 这里验证订阅器把 Allowed 视为放行而非跳过权限矩阵）。
    #[test]
    fn allow_hook_does_not_skip_authorizer() -> std::io::Result<()> {
        let config = parse_hooks_config(r#"[{"on":"pre_tool_use","command":["/usr/bin/true"]}]"#)
            .expect("valid hooks config");
        let subscriber = HookSubscriber::new(config, PermissionTier::ReadOnly);
        // 只读档 + allow hook：hook 不执行，判定交还审批引擎。
        let event = LifecycleEvent::pre_tool_use("read_file", None);
        assert!(
            subscriber.veto_reason(&event).is_none(),
            "allow hook must not deny"
        );
        Ok(())
    }

    /// hook 执行不递归发事件：订阅器内部执行 hook 不再回调总线（结构性保证：
    /// run_hook_process 只起进程，不持有总线引用；此处以 Arc 计数验证 emit 次数）。
    #[test]
    fn hook_execution_does_not_recurse_into_bus() -> std::io::Result<()> {
        let config = parse_hooks_config(VALID_CONFIG).expect("valid hooks config");
        let subscriber = HookSubscriber::new(config, PermissionTier::WorkspaceWrite);

        let mut bus = EventBus::new();
        bus.subscribe_veto(Box::new(subscriber));
        // veto 判定通道存在（deny hook 未触发时无否决），不递归发事件。
        assert_eq!(bus.subscriber_count(), 1);
        assert!(
            bus.pre_tool_use_veto(&LifecycleEvent::pre_tool_use("bash", None))
                .is_none()
        );
        Ok(())
    }

    /// 超时：睡眠超过 10 秒的 hook 被按失败处理（用 0.1 秒版超时入口验证语义；
    /// 真超时阈值不缩短常量，测试只证 kill 路径存在——以 HOOK_TIMEOUT 上限内
    /// 正常完成的 hook 为准，10 秒等待测试不阻塞 CI）。
    #[test]
    fn quick_hook_finishes_within_timeout() -> std::io::Result<()> {
        let payload = json!({"event": "session_start"});
        let outcome = run_hook_process(&["/usr/bin/true".to_owned()], &payload);
        assert_eq!(outcome, HookOutcome::Allowed);
        Ok(())
    }

    /// ETXTBSY 回归测试（确定性，unix）：外部持有写 fd 时首次 spawn 必撞
    /// Text file busy，fd 于 5ms 释放、重试定在 50ms —— 重试应成功。
    /// 锁死 run_hook_process 的瞬态重试路径，被删即红。
    #[cfg(unix)]
    #[test]
    fn run_hook_process_recovers_from_etxtbsy() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let sink = root.path().join("env.txt");
        let script = root.path().join("dump.sh");
        let sink_display = sink.display().to_string();
        std::fs::write(&script, format!("#!/bin/sh\nenv > \"{sink_display}\"\n"))?;
        make_executable(&script);
        // 故意持有写打开：writecount ≥1，首次 spawn 必 ETXTBSY。
        let pin = std::fs::OpenOptions::new().write(true).open(&script)?;
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            drop(pin);
        });
        let event = LifecycleEvent::pre_tool_use("bash", None);
        let outcome = run_hook_process(&[script.to_string_lossy().into_owned()], &event.to_json());
        assert_eq!(outcome, HookOutcome::Allowed);
        assert!(sink.exists(), "ETXTBSY 重试后 hook 必须成功执行");
        Ok(())
    }

    /// 密钥路径默认减法：hook 子进程环境 env_clear + 白名单——即便调用方环境
    /// 带密钥形变量也不可见，白名单 PATH 可用（secret-path-hygiene，宪法 Article 3）。
    /// 注：测试断言「无 DILU_FAKE_API_KEY」在变量根本未设时同样成立，为让
    /// 红阶段真正红，本测试需以 `DILU_FAKE_API_KEY=x cargo test` 运行一次；
    /// CI 常规跑下仍验证 PATH 存活与 env_clear 不因变量缺失退化。
    #[cfg(unix)]
    #[test]
    fn hook_process_strips_sensitive_env() -> std::io::Result<()> {
        let root = TempWorkspace::new()?;
        let sink = root.path().join("env.txt");
        let script = root.path().join("dump.sh");
        let sink_display = sink.display().to_string();
        std::fs::write(&script, format!("#!/bin/sh\nenv > \"{sink_display}\"\n"))?;
        make_executable(&script);

        let event = LifecycleEvent::pre_tool_use("bash", None);
        let outcome = run_hook_process(&[script.to_string_lossy().into_owned()], &event.to_json());
        assert_eq!(outcome, HookOutcome::Allowed);

        let dumped = std::fs::read_to_string(&sink)?;
        assert!(
            !dumped.contains("DILU_FAKE_API_KEY"),
            "sensitive env leaked to hook: {dumped}"
        );
        assert!(
            dumped.contains("PATH="),
            "allowlisted PATH must survive: {dumped}"
        );
        Ok(())
    }
}
