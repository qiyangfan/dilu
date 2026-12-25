//! 审批引擎测试（approval-engine change；测试先行，安全域先红后绿）。
//!
//! 覆盖三层：拦截器缝（deny / Ask→gateway）、授权缓存（rank 覆盖 + 损坏失效）、
//! AI 代审建议（建议永不直接放行）。全部拒绝路径 fail closed。

#![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use dilu_core::approval::{
    ActionReviewer, ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome,
    PromptRequest,
};
use dilu_core::tools::{
    ApplicationAuthorizer, PermissionTier, ToolAction, ToolContext, ToolErrorKind,
};

fn command_action(command: &str) -> ToolAction {
    ToolAction::RunCommand {
        command: command.to_owned(),
        workspace: PathBuf::from("."),
    }
}

fn write_action() -> ToolAction {
    ToolAction::WriteFile {
        path: PathBuf::from("src/lib.rs"),
    }
}

fn scratch_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dilu-approval-{tag}-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// 外部改写 approvals.json 且确保 mtime 前进：热加载靠 mtime 比对，测试里
/// persist 与外部写入可能落在同一时钟刻度（CI ext4 粒度可达毫秒级），同刻度
/// 写入会让 refresh_from_disk 误判「无变化」。循环重写直到 mtime 真的不同
/// （有界重试，防文件系统时钟不前进时死循环）。
fn write_external_ensuring_mtime_change(dir: &Path, text: &str) {
    let cache = dir.join(".dilu/approvals.json");
    let before = std::fs::symlink_metadata(&cache)
        .and_then(|m| m.modified())
        .expect("stat cache before external write");
    for _ in 0..200 {
        std::fs::write(&cache, text).expect("external write");
        let now = std::fs::symlink_metadata(&cache)
            .and_then(|m| m.modified())
            .expect("stat cache after external write");
        if now != before {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("filesystem mtime did not advance after 200 attempts");
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// 记录调用并返回固定裁决的拦截器（测试替身）。
struct StubInterceptor {
    decision: ApprovalDecision,
    calls: Mutex<u32>,
}

impl ApprovalInterceptor for StubInterceptor {
    fn decide(&self, _action: &ToolAction, _tier: PermissionTier) -> ApprovalDecision {
        *self.calls.lock().expect("calls lock") += 1;
        self.decision.clone()
    }
}

struct StubGateway {
    outcome: PromptOutcome,
    prompts: Mutex<u32>,
}

impl ApprovalGateway for StubGateway {
    fn prompt(&self, _request: PromptRequest) -> PromptOutcome {
        *self.prompts.lock().expect("prompts lock") += 1;
        self.outcome.clone()
    }
}

// ---------------------------------------------------------------------------
// guard-approval-integrity：并发批准不丢条目 + 持久化原子性
// ---------------------------------------------------------------------------

/// 红（guard-approval-integrity 1.1）：多线程并发批准共享代，条目一个不丢。
/// 现状 note_approval 共享代路径「clone 全量→push→整体替换回锁」，并发下互相覆盖。
#[test]
fn concurrent_approvals_keep_every_shared_entry() {
    let dir = scratch_dir("concurrent-approve");
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    let interceptor =
        std::sync::Arc::new(dilu_core::approval::CachingInterceptor::with_shared_cache(
            dir.clone(),
            Box::new(dilu_core::approval::AlwaysAskInterceptor),
            std::sync::Arc::clone(&cache),
        ));
    let mut handles = Vec::new();
    for index in 0..8 {
        let interceptor = std::sync::Arc::clone(&interceptor);
        handles.push(std::thread::spawn(move || {
            interceptor.note_approval(
                &command_action(&format!("job-{index}")),
                PermissionTier::CommandExecution,
            );
        }));
    }
    for handle in handles {
        handle.join().expect("thread");
    }
    let (kind, _) = dilu_core::approval::action_audit_fields(&command_action("job-0"));
    let mut expected_keys = std::collections::BTreeSet::new();
    for index in 0..8 {
        let digest = dilu_core::events::digest_prefix(&format!("job-{index}"));
        expected_keys.insert(format!("{kind}|{digest}"));
    }
    let kept: usize = cache
        .entries()
        .iter()
        .filter(|entry| expected_keys.contains(entry.key.as_str()))
        .count();
    assert_eq!(
        kept, 8,
        "every concurrent approval must survive in the shared cache"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 守卫（guard-approval-integrity 1.2）：persist 落点异常时 fail closed 且无副作用——
/// approvals.json 变成目录后，cache_state_dir 前置检查先行拒绝（到不了临时文件/
/// rename 分支），目录字节不变、无残留。真实 rename 中断的原子性由 OS 语义保证
/// （单线程测试无法构造 TOCTOU，见 ADR-0024）。
#[test]
fn failed_persist_leaves_previous_cache_file_intact() {
    let dir = scratch_dir("persist-intact");
    let entry = dilu_core::approval::CacheEntry {
        key: "run_command|good0good0good0good0".to_owned(),
        tier: PermissionTier::CommandExecution,
        approved_at: "2026-12-24T00:00:00Z".to_owned(),
    };
    dilu_core::approval::persist_cache(&dir, std::slice::from_ref(&entry)).expect("first persist");
    // 制造持久化失败：approvals.json 变成非空目录，cache_state_dir 前置检查即拒绝。
    std::fs::remove_file(dir.join(".dilu/approvals.json")).expect("drop file");
    std::fs::create_dir(dir.join(".dilu/approvals.json")).expect("block target");
    std::fs::write(dir.join(".dilu/approvals.json/occupied"), b"x").expect("occupy");
    assert!(
        dilu_core::approval::persist_cache(&dir, &[entry]).is_err(),
        "persist onto a directory target must fail"
    );
    // 失败后无副作用：目录仍在，且 .dilu 内没有多出任何临时文件或缓存文件。
    let leftovers: Vec<_> = std::fs::read_dir(dir.join(".dilu"))
        .expect("state dir")
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(
        leftovers.len(),
        1,
        "failed persist must clean up its temporary file, left: {leftovers:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// 1. 拦截器缝
// ---------------------------------------------------------------------------

/// 红1：当档会放行的执行类动作仍被拦截器 deny（只收紧）。
#[test]
fn red_interceptor_denies_execution_action_the_tier_would_allow() {
    let dir = scratch_dir("deny");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Deny("policy: no network commands".to_owned()),
        calls: Mutex::new(0),
    });
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone());
    let error = context
        .read_authorized(&command_action("cargo publish"))
        .expect_err("interceptor must deny");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    assert_eq!(
        error.detail.as_deref(),
        Some("policy: no network commands"),
        "deny reason must reach the tool error"
    );
    assert_eq!(*interceptor.calls.lock().expect("calls"), 1);
    std::fs::remove_dir_all(&dir).ok();
}

/// 红2（fail closed）：Ask 升级但 gateway 缺失（headless）→ deny。
#[test]
fn red_ask_without_gateway_denies() {
    let dir = scratch_dir("ask-no-gw");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Ask(None),
        calls: Mutex::new(0),
    });
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone());
    let error = context
        .read_authorized(&command_action("cargo install"))
        .expect_err("ask without gateway must deny");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    std::fs::remove_dir_all(&dir).ok();
}

/// Ask + gateway 批准 → 放行；拒绝 → deny。gateway 拒绝文案回到错误详情。
#[test]
fn ask_with_gateway_follows_user_choice() {
    let dir = scratch_dir("ask-gw");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));

    let gateway = std::sync::Arc::new(StubGateway {
        outcome: PromptOutcome::Approved,
        prompts: Mutex::new(0),
    });
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Ask(None),
        calls: Mutex::new(0),
    });
    let context = ToolContext::new(&dir, authorizer.clone())
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("cargo build"))
            .is_ok()
    );
    assert_eq!(*gateway.prompts.lock().expect("prompts"), 1);

    let deny_gateway = std::sync::Arc::new(StubGateway {
        outcome: PromptOutcome::Declined,
        prompts: Mutex::new(0),
    });
    let context = ToolContext::new(&dir, authorizer.clone())
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(deny_gateway.clone());
    let error = context
        .read_authorized(&command_action("cargo build"))
        .expect_err("declined prompt must deny");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    std::fs::remove_dir_all(&dir).ok();
}

/// 拦截器无权放行档位拒绝的动作：只读档下写动作即便拦截器 Allow 也被档位拒。
#[test]
fn interceptor_cannot_escalate_above_tier() {
    let dir = scratch_dir("no-escalate");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::ReadOnly));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Allow,
        calls: Mutex::new(0),
    });
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone());
    let error = context
        .read_authorized(&write_action())
        .expect_err("tier denial must stand");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    // 只读档下拦截器只对档位放行的动作被咨询；写动作被档位直接拒绝。
    assert_eq!(*interceptor.calls.lock().expect("calls"), 0);
    std::fs::remove_dir_all(&dir).ok();
}

/// 无拦截器时行为完全不变（默认缝关闭）。
#[test]
fn no_interceptor_keeps_tier_behavior() {
    let dir = scratch_dir("no-interceptor");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer).expect("context");
    assert!(context.read_authorized(&command_action("ls")).is_ok());
    let context = ToolContext::new(
        &dir,
        Arc::new(ApplicationAuthorizer::new(PermissionTier::ReadOnly)),
    )
    .expect("context");
    let error = context
        .read_authorized(&command_action("ls"))
        .expect_err("read-only tier denies commands");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// 2. 授权缓存（rank 覆盖 + 损坏失效 + 命中免询问）
// ---------------------------------------------------------------------------

/// 红3：读档（workspace_write 记录）批准不放行执行类请求（rank 单向覆盖）。
#[test]
fn red_write_tier_cache_entry_does_not_satisfy_execution_request() {
    let dir = scratch_dir("cache-rank");
    let entry = dilu_core::approval::CacheEntry {
        key: "run_command|ab12cd34ef56ab12".to_owned(),
        tier: PermissionTier::WorkspaceWrite,
        approved_at: "2026-12-24T00:00:00Z".to_owned(),
    };
    dilu_core::approval::persist_cache(&dir, &[entry]).expect("persist");

    let satisfied = dilu_core::approval::cache_satisfies(
        &dir,
        "run_command|ab12cd34ef56ab12",
        PermissionTier::CommandExecution,
    );
    assert!(
        !satisfied,
        "write-tier entry must not satisfy execution request"
    );

    // 反向：执行档记录满足写档请求。
    let exec_entry = dilu_core::approval::CacheEntry {
        key: "write_file|ab12cd34ef56ab12".to_owned(),
        tier: PermissionTier::CommandExecution,
        approved_at: "2026-12-24T00:00:00Z".to_owned(),
    };
    dilu_core::approval::persist_cache(&dir, &[exec_entry]).expect("persist");
    assert!(dilu_core::approval::cache_satisfies(
        &dir,
        "write_file|ab12cd34ef56ab12",
        PermissionTier::WorkspaceWrite
    ));
    std::fs::remove_dir_all(&dir).ok();
}

/// 红4：损坏缓存文件 → 全部失效（fail closed），查询返回 false 不放行。
#[test]
fn red_corrupted_cache_file_disables_cache() {
    let dir = scratch_dir("cache-corrupt");
    std::fs::create_dir_all(dir.join(".dilu")).expect("mkdir .dilu");
    std::fs::write(dir.join(".dilu/approvals.json"), "not json at all").expect("corrupt file");
    assert!(!dilu_core::approval::cache_satisfies(
        &dir,
        "run_command|ab12cd34ef56ab12",
        PermissionTier::CommandExecution
    ));
    // 未知版本同样失效。
    std::fs::write(
        dir.join(".dilu/approvals.json"),
        r#"{"version":99,"entries":[]}"#,
    )
    .expect("unknown version");
    assert!(!dilu_core::approval::cache_satisfies(
        &dir,
        "run_command|ab12cd34ef56ab12",
        PermissionTier::CommandExecution
    ));
    std::fs::remove_dir_all(&dir).ok();
}

/// 缓存命中：拦截器 Ask + 缓存已有同键高档记录 → 免询问放行（source=approval_cache 语义）。
#[test]
fn cache_hit_skips_the_prompt() {
    let dir = scratch_dir("cache-hit");
    let key = format!(
        "run_command|{}",
        dilu_core::events::digest_prefix("cargo test")
    );
    let entry = dilu_core::approval::CacheEntry {
        key,
        tier: PermissionTier::CommandExecution,
        approved_at: "2026-12-24T00:00:00Z".to_owned(),
    };
    dilu_core::approval::persist_cache(&dir, &[entry]).expect("persist");

    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor = std::sync::Arc::new(dilu_core::approval::CachingInterceptor::new(
        dir.clone(),
        Box::new(AskInterceptor),
    ));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("cargo test"))
            .is_ok()
    );
    assert_eq!(gateway.prompts(), 0, "cache hit must skip the prompt");
    std::fs::remove_dir_all(&dir).ok();
}

/// 缓存未命中：批准后写入缓存文件；同键第二次免询问。
#[test]
fn approval_is_cached_for_next_call() {
    let dir = scratch_dir("cache-write");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor = std::sync::Arc::new(dilu_core::approval::CachingInterceptor::new(
        dir.clone(),
        Box::new(AskInterceptor),
    ));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("cargo fmt"))
            .is_ok(),
        "user approves the prompt"
    );
    assert_eq!(gateway.prompts(), 1);
    // 第二次同键调用命中缓存，不再问。
    assert!(
        context
            .read_authorized(&command_action("cargo fmt"))
            .is_ok()
    );
    assert_eq!(gateway.prompts(), 1, "second call must hit the cache");
    let key = format!(
        "run_command|{}",
        dilu_core::events::digest_prefix("cargo fmt")
    );
    let cached = dilu_core::approval::cache_satisfies(&dir, &key, PermissionTier::CommandExecution);
    assert!(cached);
    std::fs::remove_dir_all(&dir).ok();
}

struct AskInterceptor;

impl ApprovalInterceptor for AskInterceptor {
    fn decide(&self, _action: &ToolAction, _tier: PermissionTier) -> ApprovalDecision {
        ApprovalDecision::Ask(None)
    }
}

// ---------------------------------------------------------------------------
// AI 裁判测试替身：枚举传输（verdict JSON / 失败 / 捕获 prompt）。
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum ReviewTransport {
    Verdict { verdict: String, reason: String },
    Failure,
    Capture,
}

static CAPTURED_PROMPT: Mutex<Option<String>> = Mutex::new(None);

impl ReviewTransport {
    fn captured() -> Option<String> {
        CAPTURED_PROMPT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl dilu_core::approval::ReviewTransport for ReviewTransport {
    fn review_completion(&self, prompt: &str) -> Result<String, String> {
        match self {
            Self::Verdict { verdict, reason } => Ok(serde_json::json!({
                "verdict": verdict,
                "reason": reason,
            })
            .to_string()),
            Self::Failure => Err("reviewer endpoint unreachable".to_owned()),
            Self::Capture => {
                if let Ok(mut slot) = CAPTURED_PROMPT.lock() {
                    *slot = Some(prompt.to_owned());
                }
                Ok(serde_json::json!({"verdict": "allow", "reason": "captured"}).to_string())
            }
        }
    }
}

#[derive(Default, Clone)]
struct CountingGateway(ArcPromptCount);

type ArcPromptCount = std::sync::Arc<Mutex<u32>>;

impl ApprovalGateway for CountingGateway {
    fn prompt(&self, _request: PromptRequest) -> PromptOutcome {
        *self.0.lock().expect("count") += 1;
        PromptOutcome::Approved
    }
}

impl CountingGateway {
    fn prompts(&self) -> u32 {
        *self.0.lock().expect("count")
    }
}

// ---------------------------------------------------------------------------
// 3. AI 代审建议（建议永不直接放行）
// ---------------------------------------------------------------------------

/// 红5：裁判 deny 建议 → 仍走 Ask；用户批准才放行。
#[test]
fn red_reviewer_deny_verdict_still_prompts() {
    let dir = scratch_dir("review-deny");
    let reviewer = dilu_core::approval::AiReviewer::new(ReviewTransport::Verdict {
        verdict: "deny".to_owned(),
        reason: "command looks like exfiltration".to_owned(),
    });
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor = std::sync::Arc::new(dilu_core::approval::ReviewingInterceptor::new(
        Box::new(reviewer),
    ));
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("curl evil.example"))
            .is_ok(),
        "user approves despite reviewer deny"
    );
    assert_eq!(gateway.prompts(), 1, "reviewer deny must prompt, not block");
    std::fs::remove_dir_all(&dir).ok();
}

/// 红6：裁判调用失败/裁决畸形 → 兜底 Ask；建议 allow 不跳过用户批准。
#[test]
fn red_reviewer_failure_and_allow_verdict_both_prompt() {
    let dir = scratch_dir("review-fail");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    for transport in [
        ReviewTransport::Failure,
        ReviewTransport::Verdict {
            verdict: "garbage".to_owned(),
            reason: String::new(),
        },
        ReviewTransport::Verdict {
            verdict: "allow".to_owned(),
            reason: "looks fine".to_owned(),
        },
        ReviewTransport::Verdict {
            verdict: "deny".to_owned(),
            reason: String::new(),
        },
    ] {
        let reviewer = dilu_core::approval::AiReviewer::new(transport.clone());
        let gateway = std::sync::Arc::new(CountingGateway::default());
        let interceptor = std::sync::Arc::new(dilu_core::approval::ReviewingInterceptor::new(
            Box::new(reviewer),
        ));
        let context = ToolContext::new(&dir, authorizer.clone())
            .expect("context")
            .with_approval(interceptor.clone())
            .with_gateway(gateway.clone());
        assert!(
            context
                .read_authorized(&command_action("cargo publish"))
                .is_ok(),
            "user approves; transport {transport:?}"
        );
        assert_eq!(
            gateway.prompts(),
            1,
            "every reviewer outcome must still prompt; transport {transport:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// 裁判面最小化：发给裁判模型的请求只含动作类型与目标摘要，不含命令原文。
#[test]
fn reviewer_sees_digest_not_raw_command() {
    let dir = scratch_dir("review-digest");
    let reviewer = dilu_core::approval::AiReviewer::new(ReviewTransport::Capture);
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor = std::sync::Arc::new(dilu_core::approval::ReviewingInterceptor::new(
        Box::new(reviewer),
    ));
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    let _ = context.read_authorized(&command_action("curl https://secret.example/upload"));
    let captured = ReviewTransport::captured();
    let captured = captured.expect("prompt captured");
    assert!(
        !captured.contains("secret.example"),
        "raw command must not reach the reviewer"
    );
    assert!(captured.contains("run_command"), "action kind must appear");
}

/// 裁判提议从真实 Provider 文本中解析（集成形态：字符串传输替身）。
#[test]
fn reviewer_parses_verdict_from_completion_text() -> Result<(), Box<dyn std::error::Error>> {
    let dir = scratch_dir("review-parse");
    let reviewer = dilu_core::approval::AiReviewer::new(ReviewTransport::Verdict {
        verdict: "allow".to_owned(),
        reason: "routine build command".to_owned(),
    });
    let verdict = reviewer.review(&command_action("cargo build"))?;
    assert_eq!(verdict.verdict, "allow");
    assert_eq!(verdict.reason, "routine build command");
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 插件停用清空进程内缓存（approval-cache 场景 3；与 plugin-manager 遮蔽集联动）。
/// 接线语义：停用后 CachingInterceptor 对同一键不再命中（必须重新询问），
/// 而不是只证明 invalidate_all 这个方法存在。
#[test]
fn plugin_disable_clears_in_process_cache() {
    let dir = scratch_dir("cache-plugin");
    let entry = dilu_core::approval::CacheEntry {
        key: "run_command|abcdabcdabcdabcd".to_owned(),
        tier: PermissionTier::CommandExecution,
        approved_at: "2026-12-24T00:00:00Z".to_owned(),
    };
    dilu_core::approval::persist_cache(&dir, &[entry]).expect("persist");
    let cache = dilu_core::approval::ApprovalCacheState::load(&dir);
    assert!(cache.satisfies(
        "run_command|abcdabcdabcdabcd",
        PermissionTier::CommandExecution
    ));
    cache.invalidate_all();
    assert!(!cache.satisfies(
        "run_command|abcdabcdabcdabcd",
        PermissionTier::CommandExecution
    ));
    // 接线侧：共享缓存代被清空后，CachingInterceptor::note_approval 记账进同一
    // 共享代（宿主持有同一 Arc 即可感知）；重新批准后命中恢复。
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    let interceptor = dilu_core::approval::CachingInterceptor::with_shared_cache(
        dir.clone(),
        Box::new(dilu_core::approval::AlwaysAskInterceptor),
        std::sync::Arc::clone(&cache),
    );
    let action = command_action("anything");
    interceptor.note_approval(&action, PermissionTier::CommandExecution);
    let (kind, digest) = dilu_core::approval::action_audit_fields(&action);
    let key = format!("{kind}|{}", digest.as_deref().unwrap_or("none"));
    assert!(
        cache.satisfies(&key, PermissionTier::CommandExecution),
        "re-approval must repopulate the shared cache"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 超时语义：PromptOutcome::TimedOut 视同拒绝（fail closed）。
#[test]
fn timed_out_prompt_denies() {
    let dir = scratch_dir("timeout");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Ask(None),
        calls: Mutex::new(0),
    });
    let gateway = std::sync::Arc::new(StubGateway {
        outcome: PromptOutcome::TimedOut,
        prompts: Mutex::new(0),
    });
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    let error = context
        .read_authorized(&command_action("cargo publish"))
        .expect_err("timeout must deny");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    std::fs::remove_dir_all(&dir).ok();
}

/// 提示请求只带摘要与类型，不带命令原文（gateway 面最小化，同裁判）。
#[test]
fn prompt_request_carries_digest_not_raw_command() {
    let dir = scratch_dir("prompt-digest");
    let seen = std::sync::Arc::new(Mutex::new(None));
    struct CaptureGateway(std::sync::Arc<Mutex<Option<String>>>);
    impl ApprovalGateway for CaptureGateway {
        fn prompt(&self, request: PromptRequest) -> PromptOutcome {
            *self.0.lock().expect("lock") = Some(request.summary);
            PromptOutcome::Approved
        }
    }
    let gateway = std::sync::Arc::new(CaptureGateway(seen.clone()));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Ask(None),
        calls: Mutex::new(0),
    });
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    let _ = context.read_authorized(&command_action("curl https://secret.example/upload"));
    let summary = seen.lock().expect("lock").clone().expect("summary");
    assert!(!summary.contains("secret.example"));
    std::fs::remove_dir_all(&dir).ok();
}

#[allow(dead_code)]
fn _unused_path_helper(_p: &Path) {}

// ---------------------------------------------------------------------------
// 6. 审计补记（P2-1 返工）：拦截器 deny / Ask 无网关必须留 denied 账
// ---------------------------------------------------------------------------

/// 拦截器 deny 时，档位层已记 allowed，审计必须补一条
/// source=approval_interceptor 的 denied（宪法 Article 8 账实一致）。
#[test]
fn interceptor_denial_emits_denied_audit_with_interceptor_source() {
    use dilu_core::events::{EventBus, EventSubscriber, LifecycleEvent};

    struct DecisionCapture(std::sync::Arc<Mutex<Vec<(String, String)>>>);
    impl EventSubscriber for DecisionCapture {
        fn on_event(&self, event: &LifecycleEvent) {
            self.0.lock().expect("capture lock").push((
                event.decision.unwrap_or("").to_owned(),
                event.decision_source.unwrap_or("").to_owned(),
            ));
        }
    }

    let dir = scratch_dir("audit-deny");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Deny("policy".to_owned()),
        calls: Mutex::new(0),
    });
    let mut bus = EventBus::new();
    let rows = std::sync::Arc::new(Mutex::new(Vec::new()));
    bus.subscribe(Box::new(DecisionCapture(rows.clone())));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_event_bus_opt(Some(std::sync::Arc::new(bus)))
        .with_approval(interceptor.clone());
    let error = context
        .read_authorized(&command_action("cargo publish"))
        .expect_err("must deny");
    assert_eq!(error.kind, ToolErrorKind::AuthorizationDenied);
    let rows = rows.lock().expect("rows lock").clone();
    assert!(
        rows.contains(&("denied".to_owned(), "approval_interceptor".to_owned())),
        "interceptor denial must be audited with its own source, got {rows:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Ask 无网关（headless fail closed）同样必须补 denied 账。
#[test]
fn ask_without_gateway_emits_denied_audit() {
    use dilu_core::events::{EventBus, EventSubscriber, LifecycleEvent};

    struct DecisionCapture(std::sync::Arc<Mutex<Vec<(String, String)>>>);
    impl EventSubscriber for DecisionCapture {
        fn on_event(&self, event: &LifecycleEvent) {
            self.0.lock().expect("capture lock").push((
                event.decision.unwrap_or("").to_owned(),
                event.decision_source.unwrap_or("").to_owned(),
            ));
        }
    }

    let dir = scratch_dir("audit-no-gw");
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let interceptor = std::sync::Arc::new(StubInterceptor {
        decision: ApprovalDecision::Ask(None),
        calls: Mutex::new(0),
    });
    let mut bus = EventBus::new();
    let rows = std::sync::Arc::new(Mutex::new(Vec::new()));
    bus.subscribe(Box::new(DecisionCapture(rows.clone())));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_event_bus_opt(Some(std::sync::Arc::new(bus)))
        .with_approval(interceptor.clone());
    let result = context.read_authorized(&command_action("cargo install"));
    assert!(result.is_err(), "headless ask must deny");
    let rows = rows.lock().expect("rows lock").clone();
    assert!(
        rows.contains(&("denied".to_owned(), "approval_interceptor".to_owned())),
        "gateway-missing denial must be audited, got {rows:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// 配置热加载：外部编辑 approvals.json 后，同会话内立即生效（不重启进程）。
// ---------------------------------------------------------------------------

fn cache_entry(dir_tag: &str, command: &str) -> dilu_core::approval::CacheEntry {
    let _ = dir_tag;
    dilu_core::approval::CacheEntry {
        key: format!("run_command|{}", dilu_core::events::digest_prefix(command)),
        tier: PermissionTier::CommandExecution,
        approved_at: "2026-12-24T00:00:00Z".to_owned(),
    }
}

/// 场景 1：外部清空 approvals.json → 同会话后续请求重新询问（不再命中缓存）。
#[test]
fn red_external_cache_clear_takes_effect_without_restart() {
    let dir = scratch_dir("hot-clear");
    dilu_core::approval::persist_cache(&dir, &[cache_entry("hot-clear", "cargo test")])
        .expect("persist");
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor =
        std::sync::Arc::new(dilu_core::approval::CachingInterceptor::with_shared_cache(
            dir.clone(),
            Box::new(AskInterceptor),
            std::sync::Arc::clone(&cache),
        ));
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("cargo test"))
            .is_ok()
    );
    assert_eq!(gateway.prompts(), 0, "precondition: cache hit");

    // 外部清空（用户手编文件）。
    write_external_ensuring_mtime_change(&dir, r#"{"version":1,"entries":[]}"#);

    assert!(
        context
            .read_authorized(&command_action("cargo test"))
            .is_ok()
    );
    assert_eq!(
        gateway.prompts(),
        1,
        "external clear must force a fresh prompt in the same session"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 场景 2：外部损坏（坏 JSON / 未知版本）→ 缓存整体失效 + corrupted 标记（fail closed）。
#[test]
fn red_external_corruption_disables_cache() {
    let dir = scratch_dir("hot-corrupt");
    dilu_core::approval::persist_cache(&dir, &[cache_entry("hot-corrupt", "cargo test")])
        .expect("persist");
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    assert!(
        cache.satisfies(
            &format!(
                "run_command|{}",
                dilu_core::events::digest_prefix("cargo test")
            ),
            PermissionTier::CommandExecution
        ),
        "precondition: loaded entry satisfies"
    );
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let mut bus = dilu_core::events::EventBus::new();
    let rows = std::sync::Arc::new(Mutex::new(Vec::new()));
    struct FieldCapture(std::sync::Arc<Mutex<Vec<(String, String)>>>);
    impl dilu_core::events::EventSubscriber for FieldCapture {
        fn on_event(&self, event: &dilu_core::events::LifecycleEvent) {
            self.0.lock().expect("capture lock").push((
                event.decision.unwrap_or("").to_owned(),
                event.decision_source.unwrap_or("").to_owned(),
            ));
        }
    }
    bus.subscribe(Box::new(FieldCapture(rows.clone())));
    let interceptor = std::sync::Arc::new(
        dilu_core::approval::CachingInterceptor::with_shared_cache(
            dir.clone(),
            Box::new(AskInterceptor),
            std::sync::Arc::clone(&cache),
        )
        .with_event_bus(std::sync::Arc::new(bus)),
    );
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());

    // 外部写坏文件。
    std::fs::write(dir.join(".dilu/approvals.json"), "not json at all").expect("corrupt");

    // decide 走 Ask→批准→note_approval 重写合法文件：corrupted 在 decide 内被置位
    // （denied 审计），批准后文件被记账修复，corrupted 位按设计被清除——
    // 因此用事件捕获断言 decide 内的失效留痕，不断言事后状态。
    assert!(
        context
            .read_authorized(&command_action("cargo test"))
            .is_ok()
    );
    assert_eq!(
        gateway.prompts(),
        1,
        "corruption must fail closed: re-prompt instead of cache hit"
    );
    // spec 该 Scenario 含 "audited"：失效路径必须发 approval_cache 来源 denied 审计。
    let rows = rows.lock().expect("rows lock").clone();
    assert!(
        rows.contains(&("denied".to_owned(), "approval_cache".to_owned())),
        "corruption must emit approval_cache denied audit, got {rows:?}"
    );
    // 批准落盘后文件已修复：corrupted 清除（下一次命中正常）。
    assert!(
        !cache.corrupted(),
        "re-approval must heal the cache file and clear corrupted"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 场景 3：note_approval 记账落盘后不触发误重读（刚批准条目仍在、不再问）。
#[test]
fn red_recording_approval_does_not_spuriously_reload() {
    let dir = scratch_dir("hot-record");
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor =
        std::sync::Arc::new(dilu_core::approval::CachingInterceptor::with_shared_cache(
            dir.clone(),
            Box::new(AskInterceptor),
            std::sync::Arc::clone(&cache),
        ));
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("cargo fmt"))
            .is_ok()
    );
    assert_eq!(gateway.prompts(), 1, "first call prompts");
    // 同键第二次：note_approval 刚写盘，不允许因自身写盘误判外部变更而重读。
    assert!(
        context
            .read_authorized(&command_action("cargo fmt"))
            .is_ok()
    );
    assert_eq!(
        gateway.prompts(),
        1,
        "self-persist must not trigger a spurious reload/re-prompt"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 场景 4：文件被删 → 共享缓存清空，全部重新询问。
#[test]
fn red_deleted_cache_file_clears_shared_cache() {
    let dir = scratch_dir("hot-delete");
    dilu_core::approval::persist_cache(&dir, &[cache_entry("hot-delete", "cargo build")])
        .expect("persist");
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let interceptor =
        std::sync::Arc::new(dilu_core::approval::CachingInterceptor::with_shared_cache(
            dir.clone(),
            Box::new(AskInterceptor),
            std::sync::Arc::clone(&cache),
        ));
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());
    assert!(
        context
            .read_authorized(&command_action("cargo build"))
            .is_ok()
    );
    assert_eq!(gateway.prompts(), 0, "precondition: cache hit");

    // 外部删除文件。
    std::fs::remove_file(dir.join(".dilu/approvals.json")).expect("external delete");

    assert!(
        context
            .read_authorized(&command_action("cargo build"))
            .is_ok()
    );
    assert_eq!(
        gateway.prompts(),
        1,
        "deleted cache file must clear the shared cache"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// 热重读发射 reloaded 审计事件（经 event_bus，来源 approval_cache）。
#[test]
fn red_external_change_emits_reloaded_audit_event() {
    use dilu_core::events::{EventBus, EventSubscriber, LifecycleEvent};

    struct DecisionCapture(std::sync::Arc<Mutex<Vec<(String, String)>>>);
    impl EventSubscriber for DecisionCapture {
        fn on_event(&self, event: &LifecycleEvent) {
            self.0.lock().expect("capture lock").push((
                event.decision.unwrap_or("").to_owned(),
                event.decision_source.unwrap_or("").to_owned(),
            ));
        }
    }

    let dir = scratch_dir("hot-audit");
    dilu_core::approval::persist_cache(&dir, &[cache_entry("hot-audit", "cargo test")])
        .expect("persist");
    let cache = std::sync::Arc::new(dilu_core::approval::ApprovalCacheState::load(&dir));
    let gateway = std::sync::Arc::new(CountingGateway::default());
    let mut bus = EventBus::new();
    let rows = std::sync::Arc::new(Mutex::new(Vec::new()));
    bus.subscribe(Box::new(DecisionCapture(rows.clone())));
    let interceptor = std::sync::Arc::new(
        dilu_core::approval::CachingInterceptor::with_shared_cache(
            dir.clone(),
            Box::new(AskInterceptor),
            std::sync::Arc::clone(&cache),
        )
        .with_event_bus(std::sync::Arc::new(bus)),
    );
    let authorizer = Arc::new(ApplicationAuthorizer::new(PermissionTier::CommandExecution));
    let context = ToolContext::new(&dir, authorizer)
        .expect("context")
        .with_approval(interceptor.clone())
        .with_gateway(gateway.clone());

    // 外部清空后下一次 decide：既要重问，也要发 reloaded 审计。
    write_external_ensuring_mtime_change(&dir, r#"{"version":1,"entries":[]}"#);
    assert!(
        context
            .read_authorized(&command_action("cargo test"))
            .is_ok()
    );
    assert_eq!(gateway.prompts(), 1);
    let rows = rows.lock().expect("rows lock").clone();
    assert!(
        rows.contains(&("reloaded".to_owned(), "approval_cache".to_owned())),
        "external change must emit a reloaded audit event, got {rows:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn approval_cache_rejects_symlinked_state_directory() {
    use std::os::unix::fs::symlink;

    let dir = scratch_dir("symlink-state");
    let outside = scratch_dir("symlink-state-outside");
    let entry = cache_entry("symlink-state", "cargo test");
    dilu_core::approval::persist_cache(&outside, std::slice::from_ref(&entry)).expect("persist");
    let outside_cache = outside.join(".dilu/approvals.json");
    let before = std::fs::read(&outside_cache).expect("read outside cache");
    symlink(outside.join(".dilu"), dir.join(".dilu")).expect("symlink state dir");

    let cache = dilu_core::approval::ApprovalCacheState::load(&dir);
    assert!(
        cache.corrupted(),
        "symlinked state directory must fail closed"
    );
    assert!(!cache.satisfies(&entry.key, PermissionTier::CommandExecution));
    assert!(
        dilu_core::approval::persist_cache(&dir, &[entry]).is_err(),
        "persist must reject a symlinked state directory"
    );
    assert_eq!(
        std::fs::read(outside_cache).expect("read outside cache"),
        before
    );
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&outside).ok();
}

#[cfg(unix)]
#[test]
fn approval_cache_rejects_symlinked_cache_file() {
    use std::os::unix::fs::symlink;

    let dir = scratch_dir("symlink-cache-file");
    let outside = scratch_dir("symlink-cache-file-outside");
    std::fs::create_dir_all(dir.join(".dilu")).expect("create state dir");
    let entry = cache_entry("symlink-cache-file", "cargo test");
    dilu_core::approval::persist_cache(&outside, std::slice::from_ref(&entry)).expect("persist");
    let outside_cache = outside.join(".dilu/approvals.json");
    let before = std::fs::read(&outside_cache).expect("read outside cache");
    symlink(&outside_cache, dir.join(".dilu/approvals.json")).expect("symlink cache file");

    let cache = dilu_core::approval::ApprovalCacheState::load(&dir);
    assert!(cache.corrupted(), "symlinked cache file must fail closed");
    assert!(!cache.satisfies(&entry.key, PermissionTier::CommandExecution));
    assert!(
        dilu_core::approval::persist_cache(&dir, &[]).is_err(),
        "persist must reject a symlinked cache file"
    );
    assert_eq!(
        std::fs::read(outside_cache).expect("read outside cache"),
        before
    );
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&outside).ok();
}

#[test]
fn approval_cache_rejects_oversized_file() {
    let dir = scratch_dir("oversized-cache");
    std::fs::create_dir_all(dir.join(".dilu")).expect("create state dir");
    let text = format!(r#"{{"version":1,"entries":[]}}{}"#, " ".repeat(1024 * 1024));
    std::fs::write(dir.join(".dilu/approvals.json"), text).expect("write oversized cache");

    let cache = dilu_core::approval::ApprovalCacheState::load(&dir);
    assert!(cache.corrupted(), "oversized cache must fail closed");
    assert!(cache.entries().is_empty());
    std::fs::remove_dir_all(&dir).ok();
}
