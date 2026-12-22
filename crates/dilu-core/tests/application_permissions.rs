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
    ]
}

#[test]
fn permission_tiers_match_the_read_write_execute_matrix() {
    let cases = [
        (
            PermissionTier::ReadOnly,
            [true, true, false, false, false, false],
        ),
        (
            PermissionTier::WorkspaceWrite,
            [true, true, true, true, false, false],
        ),
        (
            PermissionTier::CommandExecution,
            [true, true, true, true, true, true],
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

#[test]
fn default_permission_is_read_only() {
    assert_eq!(
        ApplicationAuthorizer::default().tier(),
        PermissionTier::ReadOnly
    );
}
