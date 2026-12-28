//! 守护超限无头端到端（context-guard-tier D4 收尾）：全程离线，钉住
//! config → 守护层 → `BackendError::ContextOverflow` 映射 → 无头原文直出
//! 的完整接线。12-27 评审曾实证该链路把错误文本压扁成 "Request failed."，
//! 单元覆盖（runtime match 分支 + TUI 展示）未能拦截拼接损耗，此处补端到端证据。
//!
//! 为什么两段调用：`compress_view_if_over_limit` 对 `view.len() < 3` 直接放行
//! （agent.rs「历史不足不压」），首回合视图只有 [system, user] 到不了守护路；
//! 第二次调用视图达 3 条才进入压缩/守护判定。端点指向本机拒绝端口，两次
//! 调用都不产生真实网络流量。
//!
//! 一次性会话语义：首次调用把用户消息落进会话 journal 后请求失败
//! （BackendError::Failed），第二次调用同会话累计视图触发守护层。

#![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）

use std::collections::HashMap;

use dilu::config::RuntimeConfig;
use dilu::runtime::RuntimeBackend;
use dilu::tui::BackendError;

#[test]
fn headless_overflow_terminates_with_verbatim_typed_error() {
    let mut variables = HashMap::new();
    variables.insert("DILU_PROVIDER".to_owned(), "openai-compatible".to_owned());
    variables.insert("DILU_MODEL".to_owned(), "overflow-e2e-dummy".to_owned());
    // 本机拒绝端口：连接即拒，无 TLS/DNS 等待，测试确定性离线。
    variables.insert(
        "DILU_OPENAI_COMPATIBLE_BASE_URL".to_owned(),
        "http://127.0.0.1:9".to_owned(),
    );
    // 极小硬窗：trigger = max(1, floor(1 * 0.9)) = 1；第二次调用视图估算必超线，
    // 且无完整工具轮次可移出 → 守护层类型化终止，不发请求（D4）。
    variables.insert("DILU_CONTEXT_TOKEN_LIMIT".to_owned(), "1".to_owned());
    // 凭据校验读 variables 映射：哑键占位即可通过解析，永不出网。
    variables.insert(
        "OPENAI_API_KEY".to_owned(),
        "overflow-e2e-dummy-key".to_owned(),
    );
    let config = RuntimeConfig::from_env_map(&variables).expect("config must parse");

    let workspace = std::env::temp_dir().join("dilu-headless-overflow-e2e");
    // 幂等起跑：清掉上次运行的会话残留，保证每次都走「首轮放行、次轮触发」路径。
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(&workspace).expect("workspace must create");
    let mut backend = RuntimeBackend::new(&config, workspace).expect("backend must build");

    // 提示词长度使视图估算远超 trigger=1（byte 上界估 token）。首次调用视图
    // 不足 3 条直放请求（本机拒绝端口瞬时失败），仅用于把首条消息落进会话。
    let prompt = "Fix the bug in calc.py: the add() helper must return the sum of its \
                  two arguments. Read the file first, then apply the minimal edit and \
                  report the line numbers you changed."
        .to_owned();
    let _ = backend.respond_headless(prompt);

    let error = backend
        .respond_headless("Second turn: please summarize what you tried so far.".to_owned())
        .expect_err("guard must terminate the turn with a typed overflow before any request");
    let BackendError::ContextOverflow(detail) = error else {
        panic!("expected BackendError::ContextOverflow, got {error:?}");
    };
    // 原文直出：AgentError::ContextOverflow 的 Display 全文未被拼接损耗。
    assert!(
        detail.contains("context exceeds the hard window limit"),
        "verbatim overflow text expected, got: {detail}"
    );
    assert!(detail.contains("trigger line 1"), "got: {detail}");
    // 负向钉：评审修复前的旧口径（错误文本被压成通用请求失败）不得回归。
    assert!(!detail.contains("Request failed"), "got: {detail}");
}
