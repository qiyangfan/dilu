//! trace 订阅者：诊断口径的事件落盘插件（ADR-0016 第 9 条）。
//!
//! 订阅事件总线，逐事件一行 JSONL span 落项目内本地文件；按引用关联会话树
//! （会话短 id + 回合序号 + 工具名 + 输入摘要前缀），不复制 payload 原文。
//! 遥测红线（宪法 Article 8）：只落本地，无任何远端导出路径（配置值域锁死）；
//! 默认关闭（零行为），显式开启才挂载。写入 fail-open：诊断数据丢条不阻断会话，
//! 与会话 JSONL（原始记录，fail closed）严格区分。

use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::events::{EventKind, EventSubscriber, LifecycleEvent};
use crate::sink::{DropPolicy, JsonlSink};

/// trace 配置（`.dilu/trace.json`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceConfig {
    pub enabled: bool,
}

#[derive(Debug)]
pub enum TraceConfigError {
    /// 配置存在但损坏（非法 JSON / export 值越界 / 字段类型错）——只拒启用 trace。
    InvalidFormat(String),
    /// 读文件的 IO 错误（权限等）。同样只拒启用。
    Io(String),
}

impl std::fmt::Display for TraceConfigError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TraceConfigError::InvalidFormat(detail) => {
                write!(
                    formatter,
                    "trace config invalid, trace stays disabled: {detail}"
                )
            }
            TraceConfigError::Io(detail) => {
                write!(
                    formatter,
                    "trace config unreadable, trace stays disabled: {detail}"
                )
            }
        }
    }
}

const TRACE_CONFIG_PATH: &str = ".dilu/trace.json";

/// 解析配置内容。export 字段只接受缺省或 "none"（无外发路径是红线，
/// 出现任何其他值按损坏处理拒启用）。
fn parse_trace_config(content: &str) -> Result<TraceConfig, TraceConfigError> {
    let value: Value = serde_json::from_str(content)
        .map_err(|error| TraceConfigError::InvalidFormat(error.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| TraceConfigError::InvalidFormat("top level must be an object".to_owned()))?;
    match object.get("export") {
        None | Some(Value::Null) => {}
        Some(export) if export == "none" => {}
        Some(other) => {
            return Err(TraceConfigError::InvalidFormat(format!(
                "export must be \"none\" (remote export is not allowed), got {other}"
            )));
        }
    }
    let enabled = match object.get("enabled") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(other) => {
            return Err(TraceConfigError::InvalidFormat(format!(
                "enabled must be a boolean, got {other}"
            )));
        }
    };
    Ok(TraceConfig { enabled })
}

/// 读配置；无文件 = 关闭（零行为），损坏 = 拒启用（会话不受影响）。
pub fn load_trace_config(workspace: &cap_std::fs::Dir) -> Result<TraceConfig, TraceConfigError> {
    let content = match workspace.open(TRACE_CONFIG_PATH) {
        Ok(mut file) => {
            use std::io::Read;
            let mut text = String::new();
            file.read_to_string(&mut text)
                .map_err(|error| TraceConfigError::Io(error.to_string()))?;
            text
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TraceConfig { enabled: false });
        }
        Err(error) => return Err(TraceConfigError::Io(error.to_string())),
    };
    parse_trace_config(&content)
}

fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or_default()
}

/// trace 订阅者：纯观测（不实现 VetoSubscriber——诊断口径无判定权）。
/// sink 骨架走共享 JsonlSink（收敛F）；写失败丢条并关 sink（连续失败
/// 不刷屏），不向会话传播。
pub struct TraceSubscriber {
    sink: JsonlSink,
    turn: std::sync::atomic::AtomicU32,
    pub dropped_events: AtomicU64,
}

impl TraceSubscriber {
    /// 打开 trace 文件（append）；打开失败返回 Err（装配期失败 = 不启用 trace）。
    pub fn open(trace_path: &Path) -> std::io::Result<Self> {
        Ok(Self {
            sink: JsonlSink::open(trace_path)?,
            turn: std::sync::atomic::AtomicU32::new(0),
            dropped_events: AtomicU64::new(0),
        })
    }

    /// 事件 → 一行 span JSON。digest 截 16 hex；turn 由 SessionStart 推进。
    fn span_json(&self, event: &LifecycleEvent) -> Value {
        if event.kind == EventKind::SessionStart {
            self.turn.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let turn = self.turn.load(std::sync::atomic::Ordering::Relaxed);
        let mut object = serde_json::Map::new();
        object.insert("ts".to_owned(), json!(now_unix_millis()));
        object.insert("event".to_owned(), json!(event.kind.as_str()));
        object.insert("attempt".to_owned(), json!(event.attempt));
        object.insert("turn".to_owned(), json!(turn));
        let mut span = Value::Object(object);
        let object = match span.as_object_mut() {
            Some(object) => object,
            // 上一行刚按 Object 构造，此分支不可达。
            None => unreachable!("span is built as an object"),
        };
        if let Some(tool) = &event.tool_name {
            object.insert("tool".to_owned(), json!(tool));
        }
        if let Some(digest) = &event.tool_input_digest {
            // 只落 16 hex 前缀（截断单源 events::truncate_digest）；短于
            // 16（测试注入）按原样。
            object.insert(
                "tool_input_digest".to_owned(),
                json!(crate::events::truncate_digest(digest)),
            );
        }
        if let Some(duration) = event.duration_ms {
            object.insert("duration_ms".to_owned(), json!(duration));
        }
        if let Some(crate::events::EventPayload::ProviderTurn {
            provider,
            protocol,
            model,
            usage_summary,
            ..
        }) = &event.detail
        {
            object.insert("provider_id".to_owned(), json!(provider));
            if let Some(protocol) = protocol {
                object.insert("protocol".to_owned(), json!(protocol));
            }
            object.insert("model".to_owned(), json!(model));
            if let Some(usage) = usage_summary {
                object.insert("usage_summary".to_owned(), json!(usage));
            }
        }
        span
    }
}

impl EventSubscriber for TraceSubscriber {
    fn on_event(&self, event: &LifecycleEvent) {
        let span = self.span_json(event);
        // fail-open：写失败丢条（含本条）计数，sink 关闭防连续失败刷屏
        // （骨架共享，方向差异见 sink::DropPolicy）。
        if !self
            .sink
            .write_line(&span.to_string(), DropPolicy::CloseSink)
        {
            self.dropped_events
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

impl crate::plugins::NativePlugin for TraceSubscriber {
    fn descriptor(&self) -> crate::plugins::PluginDescriptor {
        crate::plugins::PluginDescriptor {
            id: "trace",
            permissions: &[],
        }
    }

    fn capability(&self) -> crate::plugins::PluginCapability<'_> {
        crate::plugins::PluginCapability::Subscriber(self)
    }
}

impl EventSubscriber for std::sync::Arc<TraceSubscriber> {
    fn on_event(&self, event: &LifecycleEvent) {
        (**self).on_event(event);
    }
}

impl Drop for TraceSubscriber {
    fn drop(&mut self) {
        // 最后一次 flush 尽力而为；进程退出未 flush 最多丢尾部事件（诊断可容忍）。
        self.sink.flush();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::events::LifecycleEvent;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> std::io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-trace-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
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

    /// 配置解析：无文件 = 关闭；enabled true/false；损坏拒启用。
    #[test]
    fn config_defaults_and_rejections() -> std::io::Result<()> {
        let root = TempDir::new()?;
        let dir = cap_std::fs::Dir::open_ambient_dir(root.path(), cap_std::ambient_authority())?;

        let missing = load_trace_config(&dir).expect("missing file is fine");
        assert!(!missing.enabled);

        std::fs::create_dir_all(root.path().join(".dilu"))?;
        std::fs::write(root.path().join(TRACE_CONFIG_PATH), r#"{"enabled": true}"#)?;
        let enabled = load_trace_config(&dir).expect("valid config");
        assert!(enabled.enabled);

        std::fs::write(root.path().join(TRACE_CONFIG_PATH), r#"{"enabled": false}"#)?;
        assert!(!load_trace_config(&dir).expect("valid config").enabled);

        // export 值域锁死：非 "none" 拒启用。
        for (case, content) in [
            ("otlp export", r#"{"enabled": true, "export": "otlp"}"#),
            ("not json", "not json"),
            ("enabled not bool", r#"{"enabled": "yes"}"#),
            ("top level array", r#"[{"enabled": true}]"#),
        ] {
            std::fs::write(root.path().join(TRACE_CONFIG_PATH), content)?;
            let error = load_trace_config(&dir)
                .expect_err("invalid or out-of-domain config must be rejected");
            assert!(
                matches!(error, TraceConfigError::InvalidFormat(_)),
                "case {case} expected InvalidFormat, got {error}"
            );
            assert!(
                error.to_string().contains("trace stays disabled"),
                "case {case} must say trace stays disabled: {error}"
            );
        }

        // "none" 合法。
        std::fs::write(
            root.path().join(TRACE_CONFIG_PATH),
            r#"{"enabled": true, "export": "none"}"#,
        )?;
        assert!(
            load_trace_config(&dir)
                .expect("none export is legal")
                .enabled
        );
        Ok(())
    }

    /// 逐事件一行 JSONL：工具调用两行 span，字段齐全，digest 截 16 hex。
    #[test]
    fn spans_written_per_event_without_payload() -> std::io::Result<()> {
        let root = TempDir::new()?;
        let trace_path = root.path().join("trace-test.jsonl");
        let subscriber = TraceSubscriber::open(&trace_path)?;

        subscriber.on_event(&LifecycleEvent::session_start());
        let full_digest = "a".repeat(64);
        subscriber.on_event(&LifecycleEvent::pre_tool_use(
            "bash",
            Some(full_digest.clone()),
        ));
        subscriber.on_event(&LifecycleEvent::post_tool_use("bash", 42));

        drop(subscriber);
        let content = std::fs::read_to_string(&trace_path)?;
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 3, "three events, three lines: {content}");

        let spans: Vec<Value> = lines
            .iter()
            .map(|line| serde_json::from_str(line).expect("each line is json"))
            .collect();
        assert_eq!(spans[0]["event"], "session_start");
        assert_eq!(spans[0]["turn"], 1);
        assert_eq!(spans[1]["event"], "pre_tool_use");
        assert_eq!(spans[1]["tool"], "bash");
        let digest = spans[1]["tool_input_digest"].as_str().expect("digest");
        assert_eq!(digest.len(), 16, "digest must be 16 hex prefix: {digest}");
        assert_ne!(digest, full_digest, "digest must not carry full hash");
        assert_eq!(spans[2]["event"], "post_tool_use");
        assert_eq!(spans[2]["duration_ms"], 42);
        assert_eq!(spans[2]["turn"], 1, "same turn within one session");

        // 无 payload 原文：全文不含 64 位完整摘要。
        assert!(
            !content.contains(&full_digest),
            "trace must not contain full digest"
        );
        Ok(())
    }

    /// fail-open：sink 失效（模拟写失败后关闭）后事件照常消费，丢条计数增长，
    /// on_event 不 panic、不传播错误。
    #[test]
    fn write_failure_is_fail_open() -> std::io::Result<()> {
        let root = TempDir::new()?;
        let trace_path = root.path().join("trace-fail.jsonl");
        let subscriber = TraceSubscriber::open(&trace_path)?;

        // 直接关闭 sink 模拟「写失败后 sink 置 None」的后续路径。
        subscriber.sink.close();
        subscriber.on_event(&LifecycleEvent::session_start());
        subscriber.on_event(&LifecycleEvent::post_tool_use("bash", 1));

        assert_eq!(
            subscriber
                .dropped_events
                .load(std::sync::atomic::Ordering::Relaxed),
            2,
            "both events dropped and counted"
        );
        Ok(())
    }

    /// append 语义：重开同一文件继续追加，不截断旧 span。
    #[test]
    fn reopen_appends_without_truncation() -> std::io::Result<()> {
        let root = TempDir::new()?;
        let trace_path = root.path().join("trace-append.jsonl");

        {
            let subscriber = TraceSubscriber::open(&trace_path)?;
            subscriber.on_event(&LifecycleEvent::session_start());
        }
        {
            let subscriber = TraceSubscriber::open(&trace_path)?;
            subscriber.on_event(&LifecycleEvent::session_start());
        }
        let content = std::fs::read_to_string(&trace_path)?;
        assert_eq!(
            content.lines().count(),
            2,
            "append, not truncate: {content}"
        );
        Ok(())
    }

    #[test]
    fn provider_usage_summary_written_without_payload() -> std::io::Result<()> {
        let root = TempDir::new()?;
        let trace_path = root.path().join("trace-usage.jsonl");
        let subscriber = TraceSubscriber::open(&trace_path)?;
        let mut usage = crate::TokenUsage {
            input_tokens: 100,
            output_tokens: 20,
            ..crate::TokenUsage::default()
        };
        usage.cache_read_tokens = Some(60);
        usage.reasoning_tokens = Some(5);
        let metadata = crate::ModelMetadata {
            context_window: Some(200_000),
            context_window_scope: Some(crate::usage::ContextWindowScope::InputOnly),
            ..crate::ModelMetadata::default()
        };
        let summary =
            crate::usage::UsageSummary::from_token_usage(&usage, &metadata, 50).expect("summary");
        subscriber.on_event(&crate::events::LifecycleEvent::provider_completed(
            "anthropic",
            "claude",
            50,
            Some(summary),
        ));
        drop(subscriber);
        let content = std::fs::read_to_string(&trace_path)?;
        assert!(!content.contains("prompt"));
        let line: Value = serde_json::from_str(content.trim()).expect("json");
        assert_eq!(line["provider_id"], "anthropic");
        assert_eq!(line["usage_summary"]["total_tokens"], 120);
        assert_eq!(line["usage_summary"]["reasoning_tokens"], 5);
        Ok(())
    }

    #[test]
    fn provider_cost_summary_written_in_trace_without_payload() -> std::io::Result<()> {
        let root = TempDir::new()?;
        let trace_path = root.path().join("trace-cost.jsonl");
        let subscriber = TraceSubscriber::open(&trace_path)?;
        let usage = crate::TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            ..crate::TokenUsage::default()
        };
        let summary = crate::usage::UsageSummary::from_token_usage(
            &usage,
            &crate::ModelMetadata::default(),
            25,
        )
        .expect("summary")
        .with_cost(Some(crate::usage::CostSummary {
            amount_microusd: 3_000_000,
            currency: "USD".to_owned(),
            kind: crate::usage::CostKind::LocalEstimate,
            source: "https://platform.claude.com/docs/en/about-claude/pricing".to_owned(),
            verified_at: Some("2026-12-29".to_owned()),
            conditions: vec!["service_tier:standard".to_owned()],
        }));
        subscriber.on_event(&crate::events::LifecycleEvent::provider_completed(
            "anthropic",
            "claude-sonnet-4-5-20250929",
            25,
            Some(summary),
        ));
        drop(subscriber);
        let content = std::fs::read_to_string(&trace_path)?;
        let line: Value = serde_json::from_str(content.trim()).expect("json");
        assert_eq!(line["provider_id"], "anthropic");
        assert_eq!(line["usage_summary"]["total_tokens"], 1_000_000);
        assert_eq!(
            line["usage_summary"]["cost_summary"]["amount_microusd"],
            3_000_000
        );
        assert_eq!(
            line["usage_summary"]["cost_summary"]["kind"],
            "local_estimate"
        );
        assert_eq!(
            line["usage_summary"]["cost_summary"]["verified_at"],
            "2026-12-29"
        );
        for forbidden in ["prompt", "response", "api_key", "authorization"] {
            assert!(
                !content.contains(forbidden),
                "trace leaked {forbidden}: {content}"
            );
        }
        Ok(())
    }
}
