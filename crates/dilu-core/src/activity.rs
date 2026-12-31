//! 运行中工具活动摘要：只记录工具名、开始时刻与耗时，不保存参数/结果。
//!
//! 供 TUI 底栏在回合进行中显示当前工具与耗时；事件总线订阅者增量维护，
//! TUI 逐帧只读常量体积状态，不落盘、不参与授权。

use std::sync::Mutex;
use std::time::Instant;

use crate::events::{EventKind, EventSubscriber, LifecycleEvent};

#[derive(Clone, Debug)]
pub struct ActiveTool {
    pub name: String,
    pub started_at: Instant,
}

#[derive(Clone, Debug, Default)]
pub struct ToolActivityStatus {
    pub current: Option<ActiveTool>,
    pub last_tool: Option<String>,
    pub last_duration_ms: Option<u64>,
    pub completed_count: u64,
}

#[derive(Default)]
struct Inner {
    active: Vec<ActiveTool>,
    last_tool: Option<String>,
    last_duration_ms: Option<u64>,
    completed_count: u64,
}

#[derive(Default)]
pub struct ToolActivityStore {
    inner: Mutex<Inner>,
}

impl ToolActivityStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> ToolActivityStatus {
        let Ok(guard) = self.inner.lock() else {
            return ToolActivityStatus::default();
        };
        ToolActivityStatus {
            current: guard.active.last().cloned(),
            last_tool: guard.last_tool.clone(),
            last_duration_ms: guard.last_duration_ms,
            completed_count: guard.completed_count,
        }
    }

    fn on_pre(&self, name: &str) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.active.push(ActiveTool {
                name: name.to_owned(),
                started_at: Instant::now(),
            });
        }
    }

    fn on_post(&self, name: &str, duration_ms: Option<u64>) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(index) = guard.active.iter().rposition(|tool| tool.name == name) {
                guard.active.remove(index);
            } else if !guard.active.is_empty() {
                guard.active.pop();
            }
            guard.last_tool = Some(name.to_owned());
            guard.last_duration_ms = duration_ms;
            guard.completed_count = guard.completed_count.saturating_add(1);
        }
    }

    fn drop_active(&self, name: Option<&str>) {
        if let Ok(mut guard) = self.inner.lock()
            && let Some(name) = name
            && let Some(index) = guard.active.iter().rposition(|tool| tool.name == name)
        {
            guard.active.remove(index);
        }
    }
}

impl EventSubscriber for ToolActivityStore {
    fn on_event(&self, event: &LifecycleEvent) {
        match event.kind {
            EventKind::PreToolUse => {
                if let Some(name) = event.tool_name.as_deref() {
                    self.on_pre(name);
                }
            }
            EventKind::PostToolUse => {
                if let Some(name) = event.tool_name.as_deref() {
                    self.on_post(name, event.duration_ms);
                }
            }
            EventKind::AuthorizationDecision
                if event.decision == Some("denied")
                    && event.decision_source == Some("hook_veto") =>
            {
                // PreToolUse 被 hook 否决时不会发 PostToolUse，主动摘掉活动项。
                self.drop_active(event.tool_name.as_deref());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;
    use crate::events::LifecycleEvent;

    #[test]
    fn tracks_current_and_last_tool_without_payload() {
        let store = ToolActivityStore::new();
        store.on_event(&LifecycleEvent::pre_tool_use(
            "bash",
            Some("abc".to_owned()),
        ));
        let status = store.status();
        assert_eq!(
            status.current.as_ref().map(|tool| tool.name.as_str()),
            Some("bash")
        );
        assert_eq!(status.completed_count, 0);

        store.on_event(&LifecycleEvent::post_tool_use("bash", 42));
        let status = store.status();
        assert!(status.current.is_none());
        assert_eq!(status.last_tool.as_deref(), Some("bash"));
        assert_eq!(status.last_duration_ms, Some(42));
        assert_eq!(status.completed_count, 1);
    }

    #[test]
    fn hook_veto_removes_active_tool() {
        let store = ToolActivityStore::new();
        store.on_event(&LifecycleEvent::pre_tool_use("bash", None));
        store.on_event(&LifecycleEvent::authorization_decision(
            "bash",
            None,
            "denied",
            "hook_veto",
        ));
        assert!(store.status().current.is_none());
        assert_eq!(store.status().completed_count, 0);
    }
}
