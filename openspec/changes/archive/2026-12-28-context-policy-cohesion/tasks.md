# Tasks

## 1. Establish the behavior baseline

- [x] 1.1 Run `cargo test -p dilu-core --locked` before structural edits; record whether existing compression and delegation tests pass.
- [x] 1.2 Add a `ContextPolicy` unit test for default values and component access; verify the new test fails before the implementation exists (compression is test-first per Article 9).

## 2. Unify policy ownership and delegation

- [x] 2.1 Implement `ContextPolicy` in `dilu-core::compression` and store it in AgentLoop, ToolContext and ToolContextBuilder; keep existing public setters/accessors and verify core unit tests pass.
- [x] 2.2 Store the policy as one value in RuntimeConfig, RuntimeBackend and InheritedSeams; verify existing environment parsing/default tests pass.
- [x] 2.3 Keep public `SubagentRunSpec` and `SubagentRunner::run` compatible, add the private policy-based execution path, and move synchronous/background delegation to it; verify both child paths inherit non-default policy values.

## 3. Verify the complete change

- [x] 3.1 Run `cargo test -p dilu-core --locked` and `cargo test -p dilu --locked`; verify all core and runtime tests pass.
- [x] 3.2 Run `make check`; verify every repository gate passes and inspect the final diff for unrelated changes.
