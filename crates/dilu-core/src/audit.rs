//! 审计订阅者：决策事件流落盘（audit-event-stream；ADR-0016 第 9 条第三口径）。
//!
//! 与 trace 的关键差异：审计默认启用且不可配置关闭（安全口径，宪法 Article 2
//! ——能改项目文件的人不能顺手续掉审计）；`export` 值域锁死 `"none"`，
//! 无任何远端导出路径（宪法 Article 8 遥测红线）。写盘 fail-open：单条写失败
//! 丢条并告警，不阻断会话；但文件**创建**失败必须显式告警（不静默降级）。
//! 每行含单调递增序号，供下游（SIEM）检测丢条/乱序。

use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::events::{EventKind, EventSubscriber, LifecycleEvent};

/// digest 前缀长度（16 hex 字符）：与 trace、决策事件同口径。
const DIGEST_PREFIX_LEN: usize = 16;

const AUDIT_CONFIG_PATH: &str = ".dilu/audit.json";

/// 审计配置损坏详情（审计不受损坏影响：保持启用，仅告警口径不同）。
#[derive(Debug)]
pub enum AuditConfigError {
    InvalidFormat(String),
    Io(String),
}

impl std::fmt::Display for AuditConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuditConfigError::InvalidFormat(detail) => {
                write!(
                    formatter,
                    "audit config invalid, audit stays enabled: {detail}"
                )
            }
            AuditConfigError::Io(detail) => {
                write!(
                    formatter,
                    "audit config unreadable, audit stays enabled: {detail}"
                )
            }
        }
    }
}

/// 读审计配置。审计没有「关闭」态：无文件 = 启用（默认开）；
/// `enabled` 非 true、`export` 非 "none" 都是配置损坏——返回告警详情，
/// 审计照常启用。返回 (警告列表)；空列表 = 配置干净。
pub fn load_audit_config(workspace: &cap_std::fs::Dir) -> Result<Vec<String>, AuditConfigError> {
    let content = match workspace.open(AUDIT_CONFIG_PATH) {
        Ok(mut file) => {
            use std::io::Read;
            let mut text = String::new();
            file.read_to_string(&mut text)
                .map_err(|error| AuditConfigError::Io(error.to_string()))?;
            text
        }
        // 无配置文件 = 默认启用（审计与 trace 唯一的方向性差异）。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(AuditConfigError::Io(error.to_string())),
    };
    let value: Value = serde_json::from_str(&content)
        .map_err(|error| AuditConfigError::InvalidFormat(error.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| AuditConfigError::InvalidFormat("top level must be an object".to_owned()))?;
    let mut warnings = Vec::new();
    // enabled 值域锁 true：false 或其他值 = 有人试图关审计，保持启用并告警。
    match object.get("enabled") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(true)) => {}
        Some(other) => {
            warnings.push(format!(
                "audit config tried to disable auditing (enabled={other}); audit stays enabled"
            ));
        }
    }
    // export 值域锁 "none"：任何其他值按损坏处理，不产生外发路径。
    match object.get("export") {
        None | Some(Value::Null) => {}
        Some(export) if export == "none" => {}
        Some(other) => {
            warnings.push(format!(
                "audit config export value invalid ({other}); remote export does not exist, audit stays local"
            ));
        }
    }
    Ok(warnings)
}

/// AuditDetail → 审计行 detail 对象（与 events::to_json 的字段口径一致）。
fn detail_to_object(detail: &crate::events::AuditDetail) -> Value {
    match detail {
        crate::events::AuditDetail::BackgroundTask { task_id, exit_code } => {
            let mut object = serde_json::Map::new();
            object.insert("task_id".to_owned(), json!(task_id));
            if let Some(code) = exit_code {
                object.insert("exit_code".to_owned(), json!(code));
            }
            Value::Object(object)
        }
        crate::events::AuditDetail::ProviderTurn {
            model,
            output_tokens,
        } => {
            let mut object = serde_json::Map::new();
            object.insert("model".to_owned(), json!(model));
            if let Some(tokens) = output_tokens {
                object.insert("output_tokens".to_owned(), json!(tokens));
            }
            Value::Object(object)
        }
    }
}

fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or_default()
}

/// 审计订阅者：纯观测（无判定权，不实现 VetoSubscriber）。
/// 序号单调递增；写失败丢条不关 sink（与 trace 不同：审计要尽量继续落盘，
/// 磁盘满可能恢复，后续事件重新尝试）。
pub struct AuditSubscriber {
    sink: Mutex<Option<std::fs::File>>,
    sequence: AtomicU64,
    pub dropped_events: AtomicU64,
}

impl AuditSubscriber {
    /// 打开审计文件（append）；打开失败返回 Err——调用方必须显式告警
    /// 「audit stream unavailable」（不静默降级），会话照常运行。
    pub fn open(audit_path: &Path) -> std::io::Result<Self> {
        if let Some(parent) = audit_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(audit_path)?;
        Ok(Self {
            sink: Mutex::new(Some(file)),
            sequence: AtomicU64::new(0),
            dropped_events: AtomicU64::new(0),
        })
    }

    /// 事件 → 一行审计 JSON。审计只关心四类决策/生命周期事件；
    /// Pre/PostToolUse span 事件不落（审计记决策而非调用，design D5）。
    fn audit_json(&self, event: &LifecycleEvent) -> Option<Value> {
        let relevant = matches!(
            event.kind,
            EventKind::AuthorizationDecision
                | EventKind::BackgroundTaskStarted
                | EventKind::BackgroundTaskExited
                | EventKind::ProviderCompleted
        );
        if !relevant {
            return None;
        }
        let mut object = serde_json::Map::new();
        object.insert(
            "seq".to_owned(),
            json!(self.sequence.fetch_add(1, Ordering::Relaxed)),
        );
        object.insert("ts".to_owned(), json!(now_unix_millis()));
        object.insert("event".to_owned(), json!(event.kind.as_str()));
        if let Some(tool) = &event.tool_name {
            object.insert("action".to_owned(), json!(tool));
        }
        if let Some(digest) = &event.tool_input_digest {
            let prefix: String = digest.chars().take(DIGEST_PREFIX_LEN).collect();
            object.insert("target_digest".to_owned(), json!(prefix));
        }
        if let Some(decision) = event.decision {
            object.insert("decision".to_owned(), json!(decision));
        }
        if let Some(source) = event.decision_source {
            object.insert("source".to_owned(), json!(source));
        }
        if let Some(detail) = &event.detail {
            // 复用事件自带口径：字段与 events::to_json 一致（task_id/exit_code/model）。
            object.insert("detail".to_owned(), detail_to_object(detail));
        }
        Some(Value::Object(object))
    }
}

impl EventSubscriber for AuditSubscriber {
    fn on_event(&self, event: &LifecycleEvent) {
        let Some(line) = self.audit_json(event) else {
            return;
        };
        let mut sink = match self.sink.lock() {
            Ok(sink) => sink,
            // 锁毒化只可能来自本模块 panic；审计口径取回内部值继续落盘。
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut line = line.to_string();
        line.push('\n');
        if let Some(file) = sink.as_mut() {
            if let Err(error) = file.write_all(line.as_bytes()).and_then(|()| file.flush()) {
                // fail-open：丢该条、告警、会话继续；sink 保持打开，后续事件重试落盘。
                self.dropped_events.fetch_add(1, Ordering::Relaxed);
                eprintln!("audit write failed, event dropped: {error}");
            }
        } else {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl EventSubscriber for std::sync::Arc<AuditSubscriber> {
    fn on_event(&self, event: &LifecycleEvent) {
        (**self).on_event(event);
    }
}

impl Drop for AuditSubscriber {
    fn drop(&mut self) {
        // 最后一次尝试冲刷；flush 已在每条写入后做过，这里兜底关闭即可。
        if let Ok(mut sink) = self.sink.lock()
            && let Some(file) = sink.as_mut()
        {
            let _ = file.flush();
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use super::*;
    use crate::events::digest_prefix;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(label: &str) -> std::io::Result<Self> {
            // 每测试唯一目录：并行跑全套时固定名会互相 remove_dir_all（竞态）。
            let path =
                std::env::temp_dir().join(format!("dilu-audit-{label}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// enabled 值域锁 true：false 被拒并告警；export 非 "none" 告警；无文件 = 启用。
    #[test]
    fn config_cannot_disable_audit() -> std::io::Result<()> {
        let root = TempDir::new("config")?;
        let dir = cap_std::fs::Dir::open_ambient_dir(root.path(), cap_std::ambient_authority())?;

        // 无配置 = 启用，无告警。
        assert!(load_audit_config(&dir).unwrap().is_empty());

        std::fs::create_dir_all(root.path().join(".dilu"))?;
        std::fs::write(root.path().join(AUDIT_CONFIG_PATH), r#"{"enabled": false}"#)?;
        let warnings = load_audit_config(&dir).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("stays enabled"));

        std::fs::write(root.path().join(AUDIT_CONFIG_PATH), r#"{"export": "otlp"}"#)?;
        let warnings = load_audit_config(&dir).unwrap();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("remote export does not exist"));

        // 合法配置：无告警。
        std::fs::write(
            root.path().join(AUDIT_CONFIG_PATH),
            r#"{"enabled": true, "export": "none"}"#,
        )?;
        assert!(load_audit_config(&dir).unwrap().is_empty());
        Ok(())
    }

    /// 决策事件逐行落盘：序号单调、含 digest 与 decision/source；span 事件不落。
    #[test]
    fn decision_events_land_with_monotonic_sequence() -> std::io::Result<()> {
        let root = TempDir::new("decisions")?;
        let path = root.path().join(".dilu/audit-1.jsonl");
        let subscriber = AuditSubscriber::open(&path).expect("audit file opens");

        subscriber.on_event(&LifecycleEvent::authorization_decision(
            "bash",
            Some(digest_prefix("rm -rf /")),
            "denied",
            "application_tier",
        ));
        // PreToolUse span 不进审计（记决策不记调用）。
        subscriber.on_event(&LifecycleEvent::pre_tool_use("bash", Some("ab".to_owned())));
        subscriber.on_event(&LifecycleEvent::authorization_decision(
            "read_file",
            Some(digest_prefix("main.rs")),
            "allowed",
            "application_tier",
        ));

        let content = std::fs::read_to_string(&path)?;
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2, "span events must not land in audit");
        let first: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["seq"], json!(0));
        assert_eq!(first["decision"], json!("denied"));
        assert_eq!(first["source"], json!("application_tier"));
        assert_eq!(first["action"], json!("bash"));
        assert_eq!(first["target_digest"], json!(digest_prefix("rm -rf /")));
        let second: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["seq"], json!(1));
        // 命令原文永不落盘。
        assert!(!content.contains("rm -rf /"));
        Ok(())
    }

    /// 后台任务 started/exited 都落盘且含 detail；写失败丢条不 panic（fail-open）。
    #[test]
    fn background_and_fail_open() -> std::io::Result<()> {
        let root = TempDir::new("bg")?;
        let path = root.path().join(".dilu/audit-2.jsonl");
        let subscriber = AuditSubscriber::open(&path).expect("audit file opens");

        subscriber.on_event(&LifecycleEvent::background_task(
            7,
            None,
            Some(crate::events::digest_prefix("sleep 30")),
        ));
        subscriber.on_event(&LifecycleEvent::background_task(7, Some(0), None));

        let content = std::fs::read_to_string(&path)?;
        let lines: Vec<Value> = content
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["event"], json!("background_task_started"));
        // started 行携带命令摘要（spec Req3），不含原文。
        assert_eq!(
            lines[0]["target_digest"],
            json!(crate::events::digest_prefix("sleep 30"))
        );
        assert_eq!(lines[1]["event"], json!("background_task_exited"));
        assert_eq!(lines[1]["detail"]["exit_code"], json!(0));

        // sink 关闭后继续丢条不 panic。
        {
            let mut sink = subscriber.sink.lock().unwrap_or_else(|p| p.into_inner());
            *sink = None;
        }
        subscriber.on_event(&LifecycleEvent::authorization_decision(
            "bash",
            Some(digest_prefix("x")),
            "allowed",
            "application_tier",
        ));
        assert_eq!(subscriber.dropped_events.load(Ordering::Relaxed), 1);
        Ok(())
    }

    /// 创建失败返回 Err（调用方据此显式告警 audit stream unavailable）。
    #[test]
    fn open_failure_is_explicit_error() {
        let nonsense = if cfg!(windows) {
            "N:\\no\\such\\dir"
        } else {
            "/proc/definitely-not-writable/audit.jsonl"
        };
        assert!(AuditSubscriber::open(Path::new(nonsense)).is_err());
    }
}
