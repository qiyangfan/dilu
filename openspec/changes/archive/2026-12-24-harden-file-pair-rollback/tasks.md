# Tasks

## 1. Authorized prior-state capture

- [x] 1.1 Add failing tests proving denied writes do not capture prior bytes, outside-workspace paths are not read, and an unreadable existing file is recorded as existing; verify the focused tests fail on the current implementation. — `denied_write_does_not_capture_prior_bytes` / `write_capture_respects_read_policy`（crates/dilu-core/src/tools.rs tests）
- [x] 1.2 Move prior capture behind the final authorization check, use workspace capability I/O and the read policy, bound reads to 1 MiB, and carry explicit existence evidence; verify the new capture tests and existing file-touch tests pass. — `capture_file_touch_prior` 位于 `run_authorized`→`with_authorization` 内，cap-std 句柄 + read_policy + `FILE_TOUCH_SNAPSHOT_LIMIT` 限长。

## 2. Snapshot persistence and rollback

- [x] 2.1 Store each touch in its own exclusively created snapshot file under the anchor record ID and keep a validated reader for legacy snapshots; verify repeated-touch snapshot and symlink-escape tests pass. — `persist_file_anchor` 写 `touch-<index>.bin`（create_new）；旧锚点无 `snapshot_index` 时走 `<user>/<path>` 读取。测试：`turn_with_file_touches_writes_anchor_and_snapshot`、`rewind_reverses_repeated_touches_within_turn`、`file_anchor_snapshot_does_not_follow_symlink_outside_workspace`。
- [x] 2.2 Confine snapshot and target I/O to the workspace, use safe temporary files, and skip ambiguous legacy touches; verify traversal, symlink, missing-snapshot, and unreadable-prior tests pass. — `safe_rollback_path`/`safe_record_component`/`ensure_snapshot_dir`（symlink 拒绝）+ `write_via_rename`（同目录独占临时文件）。测试：`rollback_rejects_path_outside_workspace`、`rewind_write_overwrite_without_snapshot_is_skipped`、`rewind_skips_existing_file_when_prior_read_fails`。
- [x] 2.3 Reverse anchor and touch order during rollback; verify the repeated-write rollback test restores the original bytes. — `pair_rollback` 中 anchors 与 touches 均 `.rev()`；测试 `rewind_reverses_repeated_touches_within_turn` 还原 v1。

## 3. Review and verification

- [x] 3.1 Review the complete change diff and its call sites for security, compatibility, and error handling; verify `git diff --check` is clean. — 独立复查无越界残留；`git diff --check` clean。
- [x] 3.2 Run `cargo test --locked -p dilu runtime::tests::`, `cargo test --workspace --locked`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `openspec validate --strict --change harden-file-pair-rollback`; record each command's result. — runtime::tests 49 passed/0 failed；workspace 452 passed/0 failed/3 ignored；clippy -D warnings 通过；strict 校验通过。

## Workflow follow-up

- [x] Independently review the implementation diff and fix any confirmed defect before final validation. — approval-cache 加固与 file.rs 两处 clippy 修复一并复查，无新缺陷。
- [x] Archive the change and verify the main specification matches the archived delta. — 归档至 `openspec/changes/archive/2026-12-24-harden-file-pair-rollback/`，主 spec 由归档 delta 同步。
