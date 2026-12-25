use std::path::PathBuf;

use dilu_core::tools::{
    ApplicationAuthorizer, AuthorizationDecision, PermissionTier, ToolAction, ToolAuthorizer,
};

fn actions() -> Vec<ToolAction> {
    vec![
        ToolAction::ReadFile {
            path: PathBuf::from("src/lib.rs"),
        },
        ToolAction::SearchFiles {
            query: "needle".to_owned(),
        },
        ToolAction::WriteFile {
            path: PathBuf::from("src/lib.rs"),
        },
        ToolAction::EditFile {
            path: PathBuf::from("src/lib.rs"),
        },
        ToolAction::RunCommand {
            command: "cargo test".to_owned(),
            workspace: PathBuf::from("."),
        },
        ToolAction::WebSearch {
            query: "Rust documentation".to_owned(),
        },
        ToolAction::McpCall {
            server: "echo".to_owned(),
            tool: "echo_word".to_owned(),
        },
        ToolAction::Delegate {
            prompt: "子任务".to_owned(),
            tier: None,
            background: false,
            profile: None,
        },
    ]
}

#[test]
fn permission_tiers_match_the_read_write_execute_matrix() {
    let cases = [
        (
            PermissionTier::ReadOnly,
            [true, true, false, false, false, false, false, false],
        ),
        (
            PermissionTier::WorkspaceWrite,
            [true, true, true, true, false, false, false, false],
        ),
        (
            PermissionTier::CommandExecution,
            [true, true, true, true, true, true, true, true],
        ),
    ];

    for (tier, expected) in cases {
        let authorizer = ApplicationAuthorizer::new(tier);
        for (action, allowed) in actions().into_iter().zip(expected) {
            let decision = authorizer.authorize(&action);
            let expected_decision = if allowed {
                AuthorizationDecision::Allowed
            } else {
                AuthorizationDecision::Denied
            };
            assert_eq!(
                decision, expected_decision,
                "tier {tier:?}, action {action:?}"
            );
        }
    }
}

/// 记忆工具权限映射：read 走读类，write/index 走写类（memory-files spec 场景 4）。
/// 映射靠工具实现复用 ToolAction::ReadFile/WriteFile 动作，矩阵不新增动作。
#[test]
fn memory_tools_follow_the_read_write_matrix() -> Result<(), Box<dyn std::error::Error>> {
    use dilu_core::memory::{MemoryIndexTool, MemoryReadTool, MemoryWriteTool};
    use dilu_core::tools::Tool;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "dilu-memory-perm-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir(&path)?;

    let read_action = ToolAction::ReadFile {
        path: PathBuf::from(".dilu/memory/MEMORY.md"),
    };
    let write_action = ToolAction::WriteFile {
        path: PathBuf::from(".dilu/memory/topics/a.md"),
    };
    for (tier, read_allowed, write_allowed) in [
        (PermissionTier::ReadOnly, true, false),
        (PermissionTier::WorkspaceWrite, true, true),
        (PermissionTier::CommandExecution, true, true),
    ] {
        let authorizer = ApplicationAuthorizer::new(tier);
        assert_eq!(
            authorizer.authorize(&read_action),
            if read_allowed {
                AuthorizationDecision::Allowed
            } else {
                AuthorizationDecision::Denied
            },
            "memory read at {tier:?}"
        );
        assert_eq!(
            authorizer.authorize(&write_action),
            if write_allowed {
                AuthorizationDecision::Allowed
            } else {
                AuthorizationDecision::Denied
            },
            "memory write at {tier:?}"
        );
    }

    // 端到端：只读档下读工具成功、两个写工具被拒（真实 ToolContext 链路）。
    let memory_dir = path.join(".dilu/memory");
    std::fs::create_dir_all(memory_dir.join("topics"))?;
    std::fs::write(memory_dir.join("MEMORY.md"), "idx")?;
    let read_only = ApplicationAuthorizer::new(PermissionTier::ReadOnly);
    let context = dilu_core::tools::ToolContext::new(&path, std::sync::Arc::new(read_only))?;
    let read = MemoryReadTool.execute(&json!({"path": "MEMORY.md"}), &context);
    assert!(read.is_ok(), "read-only tier can read memory: {read:?}");
    let write = MemoryWriteTool.execute(&json!({"path": "topics/a.md", "content": "x"}), &context);
    assert!(matches!(
        write,
        Err(error) if error.kind == dilu_core::tools::ToolErrorKind::AuthorizationDenied
    ));
    let index = MemoryIndexTool.execute(&json!({"content": "x"}), &context);
    assert!(matches!(
        index,
        Err(error) if error.kind == dilu_core::tools::ToolErrorKind::AuthorizationDenied
    ));
    std::fs::remove_dir_all(&path)?;
    Ok(())
}

#[test]
fn default_permission_is_read_only() {
    assert_eq!(
        ApplicationAuthorizer::default().tier(),
        PermissionTier::ReadOnly
    );
}

/// 子代理档位单调序：请求更严→生效；请求更宽或缺失→压回继承档（subagent D1）。
#[test]
fn delegation_tier_never_escalates() {
    let cases = [
        (
            PermissionTier::ReadOnly,
            None,
            PermissionTier::ReadOnly,
            false,
        ),
        (
            PermissionTier::ReadOnly,
            Some(PermissionTier::WorkspaceWrite),
            PermissionTier::ReadOnly,
            true,
        ),
        (
            PermissionTier::ReadOnly,
            Some(PermissionTier::CommandExecution),
            PermissionTier::ReadOnly,
            true,
        ),
        (
            PermissionTier::WorkspaceWrite,
            Some(PermissionTier::ReadOnly),
            PermissionTier::ReadOnly,
            false,
        ),
        (
            PermissionTier::CommandExecution,
            Some(PermissionTier::WorkspaceWrite),
            PermissionTier::WorkspaceWrite,
            false,
        ),
        (
            PermissionTier::CommandExecution,
            Some(PermissionTier::CommandExecution),
            PermissionTier::CommandExecution,
            true,
        ),
    ];
    for (inherited, requested, expected, clamped) in cases {
        let (tier, clamped_actual) = PermissionTier::resolve_delegation_tier(inherited, requested);
        assert_eq!(
            tier, expected,
            "inherited {inherited:?}, requested {requested:?}"
        );
        assert_eq!(clamped_actual, clamped, "clamp flag for {requested:?}");
    }
}
