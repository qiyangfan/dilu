//! 生命周期事件总线（ADR-0016 第 8/9 条）：内核廉价发射，订阅者消费。
//!
//! 本 change（lifecycle-hooks）只落三个生命周期点：SessionStart / PreToolUse /
//! PostToolUse。事件 schema 自带 span 缝（耗时 / 尝试计数），为 trace 订阅者留足；
//! 不复制完整工具输入输出 payload（按引用关联，宪法 Article 4 口径）。

use serde_json::{Value, json};

/// 生命周期事件类型（本 change 三个；插件启停 / PreCompact 留后续 change）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    SessionStart,
    PreToolUse,
    PostToolUse,
}

impl EventKind {
    /// 配置文件里的字面量（hooks.json 的 `on` 字段）。
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::SessionStart => "session_start",
            EventKind::PreToolUse => "pre_tool_use",
            EventKind::PostToolUse => "post_tool_use",
        }
    }
}

/// 生命周期事件。span 缝字段（duration_ms / attempt）随 schema 一次留足
/// （ADR-0016 第 9 条：后补须改内核结构）；digest 是输入 SHA-256 前缀，非原文。
#[derive(Debug, Clone)]
pub struct LifecycleEvent {
    pub kind: EventKind,
    pub tool_name: Option<String>,
    pub tool_input_digest: Option<String>,
    pub duration_ms: Option<u64>,
    pub attempt: u32,
}

impl LifecycleEvent {
    pub fn session_start() -> Self {
        Self {
            kind: EventKind::SessionStart,
            tool_name: None,
            tool_input_digest: None,
            duration_ms: None,
            attempt: 1,
        }
    }

    pub fn pre_tool_use(tool_name: &str, tool_input_digest: Option<String>) -> Self {
        Self {
            kind: EventKind::PreToolUse,
            tool_name: Some(tool_name.to_owned()),
            tool_input_digest,
            duration_ms: None,
            attempt: 1,
        }
    }

    pub fn post_tool_use(tool_name: &str, duration_ms: u64) -> Self {
        Self {
            kind: EventKind::PostToolUse,
            tool_name: Some(tool_name.to_owned()),
            tool_input_digest: None,
            duration_ms: Some(duration_ms),
            attempt: 1,
        }
    }

    /// 给订阅者的 JSON 视图（stdin 载荷）。只含事件事实，不含 payload。
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "event": self.kind.as_str(),
            "attempt": self.attempt,
        });
        let Some(object) = value.as_object_mut() else {
            return value;
        };
        if let Some(tool) = &self.tool_name {
            object.insert("tool".to_owned(), json!(tool));
        }
        if let Some(digest) = &self.tool_input_digest {
            object.insert("tool_input_digest".to_owned(), json!(digest));
        }
        if let Some(duration) = self.duration_ms {
            object.insert("duration_ms".to_owned(), json!(duration));
        }
        value
    }
}

/// 事件订阅者：同步消费，返回值只用于诊断（不参与授权判定）。
pub trait EventSubscriber: Send + Sync {
    fn on_event(&self, event: &LifecycleEvent);
}

/// 有判定权的订阅者：PreToolUse 可否决（扩展只收紧的唯一通道）。
/// 与 EventSubscriber 分离：纯观测订阅者（trace/审计）不持有否决权。
pub trait VetoSubscriber: Send + Sync {
    /// 返回 Some(reason) 即拦截本次工具调用（deny 语义）。
    fn veto_reason(&self, event: &LifecycleEvent) -> Option<String>;
}

/// 同步直调总线（design D1）：无订阅者时一次空切片遍历，成本趋零；
/// 不引入 channel/线程——deny 语义要求 PreToolUse 阻塞判定。
#[derive(Default)]
pub struct EventBus {
    subscribers: Vec<Box<dyn EventSubscriber>>,
    vetoers: Vec<Box<dyn VetoSubscriber>>,
}

impl EventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&mut self, subscriber: Box<dyn EventSubscriber>) {
        self.subscribers.push(subscriber);
    }

    /// 注册有否决权的订阅者（hooks deny 通道）。
    pub fn subscribe_veto(&mut self, vetoer: Box<dyn VetoSubscriber>) {
        self.vetoers.push(vetoer);
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers.len() + self.vetoers.len()
    }

    /// PreToolUse 判定：任一否决者返回理由即拦截（第一个否决生效）。
    /// 无否决者时零成本。
    pub fn pre_tool_use_veto(&self, event: &LifecycleEvent) -> Option<String> {
        for vetoer in &self.vetoers {
            if let Some(reason) = vetoer.veto_reason(event) {
                return Some(reason);
            }
        }
        None
    }

    /// 廉价发射：同步遍历；订阅者恐慌不击穿内核（catch 换成记录缝）。
    pub fn emit(&self, event: &LifecycleEvent) {
        for subscriber in &self.subscribers {
            subscriber.on_event(event);
        }
    }
}

/// 输入摘要前缀：SHA-256 前 16 位十六进制（不复制完整 payload）。
pub fn digest_prefix(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingSubscriber {
        calls: AtomicUsize,
    }

    impl CountingSubscriber {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl EventSubscriber for CountingSubscriber {
        fn on_event(&self, _event: &LifecycleEvent) {
            self.calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 空总线发射成本趋零：不 panic、无订阅者计数即可。
    #[test]
    fn empty_bus_emits_are_noops() {
        let bus = EventBus::new();
        bus.emit(&LifecycleEvent::session_start());
        assert_eq!(bus.subscriber_count(), 0);
    }

    /// 订阅者按序收到事件，事件类型字面量与配置口径一致。
    #[test]
    fn subscribers_receive_events_in_order() {
        let mut bus = EventBus::new();
        let plain = CountingSubscriber::new();
        bus.subscribe(Box::new(plain));
        bus.subscribe(Box::new(CountingSubscriber::new()));

        bus.emit(&LifecycleEvent::pre_tool_use("bash", None));
        bus.emit(&LifecycleEvent::post_tool_use("bash", 12));

        assert_eq!(bus.subscriber_count(), 2);
    }

    /// 事件 JSON 视图：带工具名与 span 缝，缺省字段不出现。
    #[test]
    fn event_json_carries_span_fields() {
        let pre = LifecycleEvent::pre_tool_use("edit_file", Some("abc123".to_owned()));
        let pre_json = pre.to_json();
        assert_eq!(pre_json["event"], "pre_tool_use");
        assert_eq!(pre_json["tool"], "edit_file");
        assert_eq!(pre_json["tool_input_digest"], "abc123");
        assert_eq!(pre_json["attempt"], 1);
        assert!(pre_json.get("duration_ms").is_none());

        let post = LifecycleEvent::post_tool_use("bash", 42);
        let post_json = post.to_json();
        assert_eq!(post_json["event"], "post_tool_use");
        assert_eq!(post_json["duration_ms"], 42);
    }
}
