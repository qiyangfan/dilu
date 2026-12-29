//! 结构化用户提问网关（宿主侧）：把 AgentLoop 的问题请求桥接到 TUI 线程，
//! 并用一次性应答端与共享交互状态保证互斥和断连结算。
//!
//! 审批与问题共用同一交互状态：审批待答时新问题立即返回 `InteractionBusy`，
//! 同一时刻只允许一个问题处于待答/冻结状态。等待期间不设超时，计时由 TUI 负责。

use std::sync::{Arc, Mutex};

use dilu_core::user_question::{
    UserQuestionGateway, UserQuestionOutcome, UserQuestionPolicy, UserQuestionRequest,
};

#[derive(Default)]
struct InteractionSnapshot {
    approval_waiters: usize,
    question_active: bool,
}

/// 审批门与问题门共享的互斥状态；所有判定在同一把锁内完成，避免审批开始与
/// 问题占用之间的竞态。
#[derive(Default)]
pub struct InteractionState {
    inner: Mutex<InteractionSnapshot>,
}

impl InteractionState {
    /// 审批开始等待用户输入；背景委托可并发发起审批，这里计数不拒绝。
    pub fn begin_approval(&self) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.approval_waiters += 1;
        true
    }

    pub fn end_approval(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.approval_waiters = inner.approval_waiters.saturating_sub(1);
    }

    pub fn approval_pending(&self) -> bool {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.approval_waiters > 0
    }

    /// 尝试占用问题通道：审批待答或已有问题（含冻结）时失败。
    fn try_begin_question(&self) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.approval_waiters > 0 || inner.question_active {
            return false;
        }
        inner.question_active = true;
        true
    }

    fn end_question(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.question_active = false;
    }
}

/// 发往 TUI 的一次性问题请求。
pub struct QuestionPrompt {
    pub call_id: String,
    pub request: UserQuestionRequest,
    pub policy: UserQuestionPolicy,
    reply: std::sync::mpsc::Sender<UserQuestionOutcome>,
}

impl QuestionPrompt {
    /// 回传用户结算；发送失败表示网关已因断连结算，忽略即可。
    pub fn reply(self, outcome: UserQuestionOutcome) {
        let _ = self.reply.send(outcome);
    }
}

#[cfg(test)]
impl QuestionPrompt {
    /// 测试用一次性请求与应答端（不经过网关占用状态）。
    pub(crate) fn for_test(
        call_id: &str,
        request: UserQuestionRequest,
        policy: UserQuestionPolicy,
    ) -> (Self, std::sync::mpsc::Receiver<UserQuestionOutcome>) {
        let (reply, receiver) = std::sync::mpsc::channel();
        (
            Self {
                call_id: call_id.to_owned(),
                request,
                policy,
                reply,
            },
            receiver,
        )
    }
}

/// 问题门（宿主侧组装）：实现 `UserQuestionGateway`，阻塞等待 TUI 一次性应答。
pub struct QuestionGate {
    policy: UserQuestionPolicy,
    request_tx: std::sync::mpsc::Sender<QuestionPrompt>,
    request_rx: Mutex<std::sync::mpsc::Receiver<QuestionPrompt>>,
    state: Arc<InteractionState>,
}

impl QuestionGate {
    pub fn new(policy: UserQuestionPolicy, state: Arc<InteractionState>) -> Self {
        let (request_tx, request_rx) = std::sync::mpsc::channel();
        Self {
            policy,
            request_tx,
            request_rx: Mutex::new(request_rx),
            state,
        }
    }

    /// UI 侧接线：拿走请求端（只服务一次 TUI 会话）。
    pub fn channel(self: Arc<Self>) -> QuestionChannel {
        let mut request_rx = self
            .request_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let request_rx = std::mem::replace(&mut *request_rx, std::sync::mpsc::channel().1);
        QuestionChannel { request_rx }
    }
}

impl UserQuestionGateway for QuestionGate {
    fn policy(&self) -> UserQuestionPolicy {
        self.policy
    }

    fn ask(&self, call_id: &str, request: UserQuestionRequest) -> UserQuestionOutcome {
        if !self.state.try_begin_question() {
            return UserQuestionOutcome::Busy;
        }
        let (reply, response) = std::sync::mpsc::channel();
        let prompt = QuestionPrompt {
            call_id: call_id.to_owned(),
            request,
            policy: self.policy,
            reply,
        };
        if self.request_tx.send(prompt).is_err() {
            self.state.end_question();
            return UserQuestionOutcome::Cancelled;
        }
        let outcome = response.recv().unwrap_or(UserQuestionOutcome::Cancelled);
        self.state.end_question();
        outcome
    }
}

/// TUI 侧问题通道：非阻塞取请求、通过每请求自带应答端回传结局。
pub struct QuestionChannel {
    request_rx: std::sync::mpsc::Receiver<QuestionPrompt>,
}

impl QuestionChannel {
    pub fn try_recv_request(&self) -> Option<QuestionPrompt> {
        self.request_rx.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;
    use std::time::Duration;

    use super::{InteractionState, QuestionGate};
    use dilu_core::user_question::{
        UserQuestionGateway, UserQuestionOutcome, UserQuestionPolicy, UserQuestionRequest,
        UserQuestionWaitMode,
    };
    use serde_json::json;

    fn request() -> UserQuestionRequest {
        UserQuestionRequest::parse(
            &json!({
                "questions": [{
                    "question": "Pick one",
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            UserQuestionWaitMode::WaitForever,
        )
        .unwrap()
    }

    fn new_gate() -> (Arc<QuestionGate>, super::QuestionChannel) {
        let gate = Arc::new(QuestionGate::new(
            UserQuestionPolicy::default(),
            Arc::new(InteractionState::default()),
        ));
        let channel = Arc::clone(&gate).channel();
        (gate, channel)
    }

    #[test]
    fn approval_pending_or_existing_question_returns_busy() {
        let state = Arc::new(InteractionState::default());
        state.begin_approval();
        let gate = Arc::new(QuestionGate::new(
            UserQuestionPolicy::default(),
            Arc::clone(&state),
        ));
        assert_eq!(gate.ask("a", request()), UserQuestionOutcome::Busy);

        state.end_approval();
        let channel = Arc::clone(&gate).channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || waiting_gate.ask("b", request()));
        let prompt = loop {
            if let Some(prompt) = channel.try_recv_request() {
                break prompt;
            }
            std::thread::yield_now();
        };
        // 第二个问题在第一个等待期间立即 Busy，不等应答。
        let busy_started = std::time::Instant::now();
        assert_eq!(gate.ask("c", request()), UserQuestionOutcome::Busy);
        assert!(busy_started.elapsed() < Duration::from_secs(1));
        // 丢弃请求端 = 断连，按 cancelled 结算而不是悬挂。
        drop(prompt);
        assert_eq!(waiting.join().unwrap(), UserQuestionOutcome::Cancelled);
    }

    #[test]
    fn dropped_channel_and_dropped_prompt_settle_cancelled() {
        let state = Arc::new(InteractionState::default());
        let gate = Arc::new(QuestionGate::new(
            UserQuestionPolicy::default(),
            Arc::clone(&state),
        ));
        let channel = Arc::clone(&gate).channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || waiting_gate.ask("a", request()));
        let prompt = loop {
            if let Some(prompt) = channel.try_recv_request() {
                break prompt;
            }
            std::thread::yield_now();
        };
        // 同一时刻第二个问题返回 Busy，不等第一个结束。
        let busy_started = std::time::Instant::now();
        assert_eq!(gate.ask("b", request()), UserQuestionOutcome::Busy);
        assert!(busy_started.elapsed() < Duration::from_secs(1));
        drop(prompt);
        assert_eq!(waiting.join().unwrap(), UserQuestionOutcome::Cancelled);

        // 断开 UI 请求端后发送失败，也按 cancelled 结算且不残留占用。
        drop(channel);
        assert_eq!(gate.ask("c", request()), UserQuestionOutcome::Cancelled);
        let (ch2_gate, ch2) = new_gate();
        let waiting_gate = Arc::clone(&ch2_gate);
        let waiting = std::thread::spawn(move || waiting_gate.ask("d", request()));
        let prompt = loop {
            if let Some(prompt) = ch2.try_recv_request() {
                break prompt;
            }
            std::thread::yield_now();
        };
        prompt.reply(UserQuestionOutcome::Answered {
            answers: vec![dilu_core::user_question::UserQuestionAnswer {
                selected: vec!["a".to_string()],
                other: None,
            }],
        });
        assert!(matches!(
            waiting.join().unwrap(),
            UserQuestionOutcome::Answered { .. }
        ));
    }
}
