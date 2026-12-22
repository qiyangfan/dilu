# Tasks

## 1. Prerequisites and Context View

- [x] 1.1 Session-store failure semantics verified after the runtime session repair: append/sync failure poisons reads and writes, and reopen keeps the original bytes. `cargo test -p dilu-session --locked` passes (2 unit + 7 integration). Unblocked by the `agent-runtime` session work; rework was authorized later by the user.
- [x] 1.2 Add typed context entries and an injectable token counter; verify a prepared view preserves order and reports removed scaffold tokens without mutating source entries.

## 2. Lossless Context Preparation

- [x] 2.1 Test-first oversized-result offload is wired into the agent loop: 50,000/50,001 boundaries, UTF-8 preview, recovery through `read_file`, and denied-write behavior are covered by focused tests (`failed_staged_result_commit_does_not_leave_a_readable_partial_file`, `oversized_tool_results_are_offloaded_and_recoverable_through_the_file_tool`). Staged writes rename into place only after `sync_all` succeeds, so a failed write no longer leaves a readable partial file.
- [x] 2.2 Add test-first scaffold marking and duplicate removal; verify only identical marked scaffolds are removed and the original entries remain unchanged.

## 3. Fallback Summary

- [x] 3.1 Versioned overlay serialization and source-range validation; session appends `agent.summary_overlay` records, reopen replays them, raw message bytes remain unchanged (`summary_overlays_append_without_changing_raw_messages`, `invalid_summary_overlay_is_rejected_without_appending`).
- [x] 3.2 Native summary executor plugin, context restoration, and three-failure circuit breaker exist with success/failure sequence tests; the executor is registered through the shared plugin registry.

## 4. Integration and Review

- [x] 4.1 Add compression/file end-to-end tests that exercise offload, session overlay, and a model-facing context view; verify the originals remain readable. `compression_end_to_end_offloads_overlays_and_keeps_originals_readable` covers oversized-result offload, lossless recovery through `read_file`, overlay append/replay, and unchanged raw bytes.
- [x] 4.2 Focused proof recorded: `cargo test -p dilu-core --locked` 50+2 pass, `cargo clippy -p dilu-core --all-targets --locked -- -D warnings` clean, `cargo fmt --all -- --check` clean, `openspec validate context-compression --strict` valid, workspace totals 118 pass / 0 fail. Independent review: reviewer verdict "merge-worthy" with no blocking findings; the two nits (CLAUDE-style marker text, summary length wording) were folded into later edits.

## Context limit wiring

- [x] Wire the summary trigger through `DILU_CONTEXT_TOKEN_LIMIT` (config parsing + validation `InvalidContextTokenLimit`, `RuntimeBackend` passes it via `AgentLoop::with_context_token_limit`); core trigger fires at the configured limit with the three-failure fallback. Default remains unset (no compression) until a model-specific context window lands.
