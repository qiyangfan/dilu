# Tasks

## 1. Permission Policy

- [x] 1.1 Write the full read/write/execute authorization matrix before implementation and verify `cargo test -p dilu-core --locked` fails because the application policy is missing.
- [x] 1.2 Implement the default read-only application policy and verify all allowed and denied matrix cases pass through `ToolAuthorizer`.

## 2. Review and Local Gates

- [x] 2.1 Independently review action classification, default tier, and denial behavior; record findings and verify any fixes with focused tests.
- [x] 2.2 Run `cargo clippy -p dilu-core --all-targets --locked -- -D warnings`, `cargo fmt --all -- --check`, and `openspec validate application-permissions --strict`.

## Workflow follow-up

- Sync the archived spec into `openspec/specs/application-permissions/spec.md` and check the M0 permissions roadmap item only after the M0 full gate passes.
- Archive this change only after the required full gate passes.
