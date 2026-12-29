//! 审批门（宿主侧组装）：拦截器透传 + 问答网关桥到 UI 线程。
//! 网关 prompt 阻塞 worker 线程（respond 所在线程），不卡 UI；
//! 超时/通道断开视同拒绝（fail closed，design D2）。
//!
//! 从 runtime.rs 纯移动而来（B1 拆分）：行为等价，仅可见性按需放宽为 pub(crate)。

use std::sync::Arc;
use std::sync::Mutex;

use crate::question_gate::InteractionState;

/// 审批门（宿主侧组装）：拦截器透传 + 问答网关桥到 UI 线程。
/// 网关 prompt 阻塞 worker 线程（respond 所在线程），不卡 UI；
/// 超时/通道断开视同拒绝（fail closed，design D2）。
pub struct ApprovalGate {
    interceptor: Box<dyn dilu_core::approval::ApprovalInterceptor>,
    request_tx: std::sync::mpsc::Sender<String>,
    request_rx: Mutex<std::sync::mpsc::Receiver<String>>,
    reply_tx: std::sync::mpsc::Sender<dilu_core::approval::PromptOutcome>,
    reply_rx: Mutex<std::sync::mpsc::Receiver<dilu_core::approval::PromptOutcome>>,
    timeout: std::time::Duration,
    state: Arc<InteractionState>,
}

impl ApprovalGate {
    /// 测试专用门（file-pair-rollback 3.2）：任意拦截器 + 指定超时。
    #[cfg(test)]
    pub(crate) fn for_test(
        interceptor: Box<dyn dilu_core::approval::ApprovalInterceptor>,
        timeout_secs: u64,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::new(interceptor, timeout_secs))
    }

    /// 测试专用通道（channel 为私有 swap 接线，同 crate 测试可直接取）。
    #[cfg(test)]
    pub(crate) fn test_channel(self: &std::sync::Arc<Self>) -> ApprovalChannel {
        std::sync::Arc::clone(self).channel()
    }
    #[cfg(test)]
    pub(crate) fn new(
        interceptor: Box<dyn dilu_core::approval::ApprovalInterceptor>,
        timeout_secs: u64,
    ) -> Self {
        Self::new_with_state(
            interceptor,
            timeout_secs,
            Arc::new(InteractionState::default()),
        )
    }

    pub(crate) fn new_with_state(
        interceptor: Box<dyn dilu_core::approval::ApprovalInterceptor>,
        timeout_secs: u64,
        state: Arc<InteractionState>,
    ) -> Self {
        let (request_tx, request_rx) = std::sync::mpsc::channel();
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        Self {
            interceptor,
            request_tx,
            request_rx: Mutex::new(request_rx),
            reply_tx,
            reply_rx: Mutex::new(reply_rx),
            timeout: std::time::Duration::from_secs(timeout_secs),
            state,
        }
    }

    /// UI 侧接线：拿走请求接收端与结局发送端（ApprovalGate 保留反向两端）。
    /// mpsc Receiver 不可克隆，接管用 swap：锁内换出，审批只服务一次会话线程。
    pub(crate) fn channel(self: Arc<Self>) -> ApprovalChannel {
        let mut request_rx = self
            .request_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let request_rx = std::mem::replace(&mut *request_rx, std::sync::mpsc::channel().1);
        ApprovalChannel {
            request_rx,
            reply_tx: self.reply_tx.clone(),
        }
    }
}

impl dilu_core::approval::ApprovalInterceptor for ApprovalGate {
    fn decide(
        &self,
        action: &dilu_core::tools::ToolAction,
        tier: dilu_core::tools::PermissionTier,
    ) -> dilu_core::approval::ApprovalDecision {
        self.interceptor.decide(action, tier)
    }

    /// 缓存记账透传：批准后宿主网关回调，交给内层拦截器落盘。
    fn note_approval(
        &self,
        action: &dilu_core::tools::ToolAction,
        tier: dilu_core::tools::PermissionTier,
    ) {
        self.interceptor.note_approval(action, tier);
    }
}

impl dilu_core::approval::ApprovalGateway for ApprovalGate {
    fn prompt(
        &self,
        request: dilu_core::approval::PromptRequest,
    ) -> dilu_core::approval::PromptOutcome {
        // 只发展示文案（摘要 + 裁判理由），原文与凭据本就不在请求里。
        let mut text = request.summary.clone();
        if let Some(rationale) = &request.rationale {
            text.push_str("\nai reviewer: ");
            text.push_str(rationale);
        }
        self.state.begin_approval();
        if self.request_tx.send(text).is_err() {
            self.state.end_approval();
            return dilu_core::approval::PromptOutcome::Declined;
        }
        let outcome = {
            let receiver = self
                .reply_rx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match receiver.recv_timeout(self.timeout) {
                Ok(outcome) => outcome,
                Err(_) => dilu_core::approval::PromptOutcome::TimedOut,
            }
        };
        self.state.end_approval();
        outcome
    }
}

/// UI 侧审批句柄：run_tui 取一次，循环内 try_recv 文案、回发结局。
pub struct ApprovalChannel {
    request_rx: std::sync::mpsc::Receiver<String>,
    reply_tx: std::sync::mpsc::Sender<dilu_core::approval::PromptOutcome>,
}

impl ApprovalChannel {
    /// 非阻塞取一条待审批文案；None = 当前无审批。
    pub fn try_recv_request(&self) -> Option<String> {
        self.request_rx.try_recv().ok()
    }

    /// 回发用户结局（y/n）；UI 关闭导致发送失败时 worker 侧按超时拒。
    pub fn reply(&self, outcome: dilu_core::approval::PromptOutcome) {
        let _ = self.reply_tx.send(outcome);
    }
}
