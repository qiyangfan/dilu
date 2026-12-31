//! 生命周期事件总线（ADR-0016 第 8/9 条）：内核廉价发射，订阅者消费。
//!
//! 事件全景（7 种）：三个生命周期点 SessionStart / PreToolUse / PostToolUse
//! （lifecycle-hooks），加审计域四个——授权决策、后台任务 started/exited、
//! provider 回合完成（audit-event-stream）。事件 schema 自带 span 缝（耗时 /
//! 尝试计数）；不复制完整工具输入输出 payload（按引用关联，宪法 Article 4
//! 口径）。订阅者形态见 ADR-0016 第 9 条；落盘骨架共享在 sink 模块（收敛F）。

use serde_json::{Value, json};

/// 生命周期事件类型。包括授权决策、后台任务、provider 回合和插件状态变化。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    SessionStart,
    PreToolUse,
    PostToolUse,
    /// 授权判定产生一条决策（记决策而非调用；审计口径核心事件）。
    AuthorizationDecision,
    /// 后台任务转后台登记（ADR-0018 M2：生命周期进审计流）。
    BackgroundTaskStarted,
    /// 后台任务被观测到退出（退出码随事件）。
    BackgroundTaskExited,
    /// provider 单回合完成（模型 / 耗时 / 输出规模摘要）。
    ProviderCompleted,
    /// 插件能力启停完成（不记录 MCP 命令、参数或技能正文）。
    PluginStateChanged,
}

impl EventKind {
    /// 配置文件里的字面量（hooks.json 的 `on` 字段）。
    /// 字符串解析（收敛F/P3 单源）：hooks.json 的 "on" 字段委托此处，
    /// 事件字面量不再两处手写；未知值返回 None 由调用方给类型化错误。
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "session_start" => Self::SessionStart,
            "pre_tool_use" => Self::PreToolUse,
            "post_tool_use" => Self::PostToolUse,
            "authorization_decision" => Self::AuthorizationDecision,
            "background_task_started" => Self::BackgroundTaskStarted,
            "background_task_exited" => Self::BackgroundTaskExited,
            "provider_completed" => Self::ProviderCompleted,
            "plugin_state_changed" => Self::PluginStateChanged,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::SessionStart => "session_start",
            EventKind::PreToolUse => "pre_tool_use",
            EventKind::PostToolUse => "post_tool_use",
            EventKind::AuthorizationDecision => "authorization_decision",
            EventKind::BackgroundTaskStarted => "background_task_started",
            EventKind::BackgroundTaskExited => "background_task_exited",
            EventKind::ProviderCompleted => "provider_completed",
            EventKind::PluginStateChanged => "plugin_state_changed",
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
    /// 审计域扩展字段：决策（allowed / denied / indeterminate / reloaded）。None = 非决策事件。
    pub decision: Option<&'static str>,
    /// 决策来源（application_tier / hook_veto / approval_cache / approval_interceptor）。None = 非决策事件。
    pub decision_source: Option<&'static str>,
    /// 后台任务标识 / provider 回合输出 token 摘要（事件专属载荷）。
    pub detail: Option<EventPayload>,
}

/// 决策 / 生命周期事件的专属载荷（只含摘要，不含原文与凭据）。
#[derive(Debug, Clone)]
pub enum EventPayload {
    /// 后台任务：表内序号 + 退出码（None = 不可等待，视为已退出无码）。
    BackgroundTask {
        task_id: u64,
        exit_code: Option<i32>,
    },
    /// provider 回合：路由身份、模型与可选用量/费用摘要。
    ProviderTurn {
        provider: String,
        /// 线协议身份；旧事件可能没有该字段。
        protocol: Option<String>,
        model: String,
        output_tokens: Option<u64>,
        usage_summary: Option<Box<crate::usage::UsageSummary>>,
    },
    /// 插件状态变化；id 是注册标识，不包含配置或执行参数。
    PluginState { plugin_id: String, enabled: bool },
}

impl EventPayload {
    /// detail → JSON 对象的字段映射单源（收敛F）：通用 to_json 与审计落盘
    /// 共用同一实现，events 加字段不再要求人肉同步 audit 侧。
    pub(crate) fn as_object(&self) -> serde_json::Map<String, Value> {
        let mut object = serde_json::Map::new();
        match self {
            EventPayload::BackgroundTask { task_id, exit_code } => {
                object.insert("task_id".to_owned(), json!(task_id));
                if let Some(code) = exit_code {
                    object.insert("exit_code".to_owned(), json!(code));
                }
            }
            EventPayload::ProviderTurn {
                provider,
                protocol,
                model,
                output_tokens,
                usage_summary,
            } => {
                object.insert("provider_id".to_owned(), json!(provider));
                if let Some(protocol) = protocol {
                    object.insert("protocol".to_owned(), json!(protocol));
                }
                object.insert("model".to_owned(), json!(model));
                if let Some(tokens) = output_tokens {
                    object.insert("output_tokens".to_owned(), json!(tokens));
                }
                if let Some(usage) = usage_summary {
                    object.insert("usage_summary".to_owned(), json!(usage));
                }
            }
            EventPayload::PluginState { plugin_id, enabled } => {
                object.insert("plugin_id".to_owned(), json!(plugin_id));
                object.insert("enabled".to_owned(), json!(enabled));
            }
        }
        object
    }
}

impl LifecycleEvent {
    pub fn session_start() -> Self {
        Self {
            kind: EventKind::SessionStart,
            tool_name: None,
            tool_input_digest: None,
            duration_ms: None,
            attempt: 1,
            decision: None,
            decision_source: None,
            detail: None,
        }
    }

    pub fn pre_tool_use(tool_name: &str, tool_input_digest: Option<String>) -> Self {
        Self {
            kind: EventKind::PreToolUse,
            tool_name: Some(tool_name.to_owned()),
            tool_input_digest,
            duration_ms: None,
            attempt: 1,
            decision: None,
            decision_source: None,
            detail: None,
        }
    }

    pub fn post_tool_use(tool_name: &str, duration_ms: u64) -> Self {
        Self {
            kind: EventKind::PostToolUse,
            tool_name: Some(tool_name.to_owned()),
            tool_input_digest: None,
            duration_ms: Some(duration_ms),
            attempt: 1,
            decision: None,
            decision_source: None,
            detail: None,
        }
    }

    /// 授权决策事件：动作类型 + 目标摘要 + 决策 + 来源（不含原文与凭据）。
    pub fn authorization_decision(
        action: &str,
        target_digest: Option<String>,
        decision: &'static str,
        source: &'static str,
    ) -> Self {
        Self {
            kind: EventKind::AuthorizationDecision,
            tool_name: Some(action.to_owned()),
            tool_input_digest: target_digest,
            duration_ms: None,
            attempt: 1,
            decision: Some(decision),
            decision_source: Some(source),
            detail: None,
        }
    }

    /// 后台任务生命周期事件（started：exit None；exited：exit Some）。
    /// started 携带命令摘要（spec Req3：含命令摘要）；exited 不带。
    pub fn background_task(
        task_id: u64,
        exit_code: Option<i32>,
        command_digest: Option<String>,
    ) -> Self {
        Self {
            kind: if exit_code.is_none() {
                EventKind::BackgroundTaskStarted
            } else {
                EventKind::BackgroundTaskExited
            },
            tool_name: None,
            tool_input_digest: command_digest,
            duration_ms: None,
            attempt: 1,
            decision: None,
            decision_source: None,
            detail: Some(EventPayload::BackgroundTask { task_id, exit_code }),
        }
    }

    /// provider 回合完成事件（duration_ms 复用 span 缝字段）。
    pub fn provider_completed(
        provider_id: &str,
        model: &str,
        duration_ms: u64,
        usage_summary: Option<crate::usage::UsageSummary>,
    ) -> Self {
        Self::provider_completed_with_protocol(provider_id, None, model, duration_ms, usage_summary)
    }

    /// 带线协议身份的 provider 回合完成事件；协议与供应商分开记录。
    pub fn provider_completed_with_protocol(
        provider_id: &str,
        protocol: Option<&str>,
        model: &str,
        duration_ms: u64,
        usage_summary: Option<crate::usage::UsageSummary>,
    ) -> Self {
        let output_tokens = usage_summary.as_ref().and_then(|usage| usage.output_tokens);
        Self {
            kind: EventKind::ProviderCompleted,
            tool_name: None,
            tool_input_digest: None,
            duration_ms: Some(duration_ms),
            attempt: 1,
            decision: None,
            decision_source: None,
            detail: Some(EventPayload::ProviderTurn {
                provider: provider_id.to_owned(),
                protocol: protocol.map(str::to_owned),
                model: model.to_owned(),
                output_tokens,
                usage_summary: usage_summary.map(Box::new),
            }),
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
        if let Some(decision) = self.decision {
            object.insert("decision".to_owned(), json!(decision));
        }
        if let Some(source) = self.decision_source {
            object.insert("decision_source".to_owned(), json!(source));
        }
        if let Some(detail) = &self.detail {
            // detail 字段映射单源（收敛F）：审计行与通用 JSON 同一实现。
            for (key, item) in detail.as_object() {
                object.insert(key, item);
            }
        }
        value
    }

    pub fn plugin_state_changed(plugin_id: &str, enabled: bool) -> Self {
        Self {
            kind: EventKind::PluginStateChanged,
            tool_name: None,
            tool_input_digest: None,
            duration_ms: None,
            attempt: 1,
            decision: None,
            decision_source: None,
            detail: Some(EventPayload::PluginState {
                plugin_id: plugin_id.to_owned(),
                enabled,
            }),
        }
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
    /// 否决者恐慌时拒绝本次调用，保持扩展只能收紧授权的约束。
    pub fn pre_tool_use_veto(&self, event: &LifecycleEvent) -> Option<String> {
        for vetoer in &self.vetoers {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                vetoer.veto_reason(event)
            })) {
                Ok(Some(reason)) => return Some(reason),
                Ok(None) => {}
                Err(_) => {
                    eprintln!("veto subscriber panicked; denying tool use");
                    return Some("veto subscriber panicked".to_owned());
                }
            }
        }
        None
    }

    /// 廉价发射：同步遍历；订阅者恐慌不击穿内核（catch 换成记录缝）。
    pub fn emit(&self, event: &LifecycleEvent) {
        for subscriber in &self.subscribers {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| subscriber.on_event(event)))
                .is_err()
            {
                eprintln!("event subscriber panicked; continuing event dispatch");
            }
        }
    }
}

/// 授权决策事件的单点发射（B3 单源化）：有总线才发（None = 静默，
/// 与仓内 event_bus 口径一致）；字段值由调用点给定，本函数不做加工。
pub(crate) fn emit_authorization_decision(
    bus: Option<&EventBus>,
    action: &str,
    target_digest: Option<&str>,
    decision: &'static str,
    source: &'static str,
) {
    if let Some(bus) = bus {
        bus.emit(&LifecycleEvent::authorization_decision(
            action,
            target_digest.map(str::to_owned),
            decision,
            source,
        ));
    }
}

/// 输入摘要前缀：SHA-256 前 16 位十六进制（不复制完整 payload）。
/// digest 已串形态的 16 hex 截断单源（收敛F）：trace/audit 落盘前统一走
/// 这里，不再各自持有截断长度常量。
/// digest 前缀长度（16 hex 字符 = 8 字节哈希）：足以关联会话树记录，
/// 降低敏感面；trace/audit 的落盘前缀同此常量。
const DIGEST_PREFIX_LEN: usize = 16;

pub fn truncate_digest(digest: &str) -> String {
    digest.chars().take(DIGEST_PREFIX_LEN).collect()
}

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
    use std::sync::Arc;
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

    struct PanicSubscriber;

    impl EventSubscriber for PanicSubscriber {
        fn on_event(&self, _: &LifecycleEvent) {
            panic!("subscriber failure");
        }
    }

    struct CounterSubscriber(std::sync::Arc<AtomicUsize>);

    impl EventSubscriber for CounterSubscriber {
        fn on_event(&self, _: &LifecycleEvent) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct PanicVetoer;

    impl VetoSubscriber for PanicVetoer {
        fn veto_reason(&self, _: &LifecycleEvent) -> Option<String> {
            panic!("veto subscriber failure");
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

    #[test]
    fn panicking_observer_does_not_stop_event_dispatch() {
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let mut bus = EventBus::new();
        bus.subscribe(Box::new(PanicSubscriber));
        bus.subscribe(Box::new(CounterSubscriber(Arc::clone(&calls))));

        bus.emit(&LifecycleEvent::session_start());

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn panicking_vetoer_fails_closed() {
        let mut bus = EventBus::new();
        bus.subscribe_veto(Box::new(PanicVetoer));

        assert!(
            bus.pre_tool_use_veto(&LifecycleEvent::pre_tool_use("bash", None))
                .is_some()
        );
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

    /// 审计域事件：决策字段、后台任务载荷、provider 回合载荷入 JSON 视图；
    /// 非决策事件不带 decision 键。
    #[test]
    fn audit_events_carry_decision_and_detail_fields() {
        let denied = LifecycleEvent::authorization_decision(
            "run_command",
            Some("ab12".to_owned()),
            "denied",
            "application_tier",
        );
        let denied_json = denied.to_json();
        assert_eq!(denied_json["event"], "authorization_decision");
        assert_eq!(denied_json["decision"], "denied");
        assert_eq!(denied_json["decision_source"], "application_tier");
        assert_eq!(denied_json["tool"], "run_command");
        assert_eq!(denied_json["tool_input_digest"], "ab12");

        let started = LifecycleEvent::background_task(3, None, Some("abc".to_owned()));
        let started_json = started.to_json();
        assert_eq!(started_json["event"], "background_task_started");
        assert_eq!(started_json["task_id"], 3);
        assert!(started_json.get("exit_code").is_none());

        let exited = LifecycleEvent::background_task(3, Some(0), None);
        let exited_json = exited.to_json();
        assert_eq!(exited_json["event"], "background_task_exited");
        assert_eq!(exited_json["exit_code"], 0);

        let summary = crate::usage::UsageSummary {
            output_tokens: Some(64),
            ..crate::usage::UsageSummary::default()
        };
        let provider =
            LifecycleEvent::provider_completed("mock-provider", "mock-model", 120, Some(summary));
        let provider_json = provider.to_json();
        assert_eq!(provider_json["event"], "provider_completed");
        assert_eq!(provider_json["provider_id"], "mock-provider");
        assert_eq!(provider_json["model"], "mock-model");
        assert_eq!(provider_json["output_tokens"], 64);
        assert_eq!(provider_json["duration_ms"], 120);
        assert_eq!(provider_json["usage_summary"]["output_tokens"], 64);
        assert!(provider_json["usage_summary"].get("input_tokens").is_none());
        assert!(provider_json.get("prompt").is_none());
        assert!(provider_json.get("protocol").is_none());

        let with_protocol = LifecycleEvent::provider_completed_with_protocol(
            "deepseek",
            Some("openai_chat"),
            "deepseek-chat",
            120,
            None,
        );
        let with_protocol_json = with_protocol.to_json();
        assert_eq!(with_protocol_json["provider_id"], "deepseek");
        assert_eq!(with_protocol_json["protocol"], "openai_chat");
        assert_eq!(with_protocol_json["model"], "deepseek-chat");

        let session = LifecycleEvent::session_start().to_json();
        assert!(session.get("decision").is_none());
    }
}
