//! 的卢（dilu）——模型中立、安全优先、配置驱动的 AI coding agent harness。
//!
//! 入口负责读取配置并启动真实 agent 后端；终端界面仍接受可注入的对话后端。

pub mod approval_gate;
pub mod clipboard_image;
pub mod config;
pub mod instructions_compat;
pub mod pair_rollback;
pub mod question_gate;
pub mod runtime;
pub mod sandbox_setup;
pub mod selfupdate;
pub mod session_journal;
pub mod summary_provider;
pub mod tui;

/// 返回 Cargo 包版本。
#[must_use]
pub fn harness_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// runtime 与 tui 共用的会话错误文案（收敛J：断 tui→runtime 逆向 include）。
pub(crate) const SESSION_ERROR_TEXT: &str = "Session error; conversation may be incomplete.";

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn version_is_reported() {
        assert!(!harness_version().is_empty());
    }
}
