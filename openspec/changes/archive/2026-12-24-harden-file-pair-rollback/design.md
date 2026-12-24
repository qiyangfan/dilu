# Design

## Context

See proposal.md and `openspec/specs/file-pair-rollback/spec.md`. Existing touch collection runs before `Tool::execute`, and the runtime writes snapshots through ambient filesystem paths. The current anchor shape already has optional `snap`, `oversize`, and `existed` fields, so old JSONL records can remain untouched.

## Goals / Non-Goals

**Goals:** keep prior-file reads behind the final authorization check; bound reads to the existing 1 MiB limit; distinguish a missing file from an existing file that could not be read; give each touch a separate snapshot; confine snapshot and rollback I/O to the workspace.

**Non-Goals:** change approval prompts, user tool arguments, file-write permissions, or git behavior; change the append-only session format or add dependencies.

## Decisions

1. **Capture prior state inside the authorized operation boundary.** `ToolContext::run_authorized` will invoke the capture hook only after the authorizer and approval interceptor allow the action. The hook applies the read policy to the resolved workspace path before opening it. A missing path records `existed=false`; any other metadata or read failure records `existed=true` with no snapshot, which makes rollback skip instead of treating the file as new. Reads use a 1 MiB + 1 byte bounded stream to handle size changes between metadata and open. This uses the existing authorization boundary rather than adding a second permission system.
2. **Store one file per touch.** New anchors use `.dilu/rollback/<anchor-record-id>/touch-<index>.bin`. The generated anchor ID is path-safe and separates turns; the numeric touch index prevents later writes from replacing earlier prior states. Files are created exclusively and synced. Old anchors without a touch index use their legacy `<user-record-id>/<original-path>` snapshot path only after capability-relative validation.
3. **Undo in reverse execution order.** Anchors are already ordered as recorded; rollback walks anchors and each anchor's touch array backward. This is the inverse of the successful action sequence and restores repeated writes through every intermediate snapshot.
4. **Use capability-relative filesystem operations.** Runtime opens the workspace as `cap_std::fs::Dir`; snapshot directory creation, snapshot reads, and target replacement all use that handle. Rollback rejects paths that cannot be canonicalized within the workspace and refuses protected read-policy paths. Temporary files use `create_new`, are written and synced in the target directory, and are renamed through the same directory handle. This prevents `..`, absolute paths, and symlink escapes from reaching ambient filesystem calls.
5. **Keep the session record append-only and backward-readable.** New records add a per-touch snapshot index and explicit existence evidence. The reader accepts old records with the legacy snapshot layout. If an old record has no existence evidence and no snapshot, rollback skips it; guessing that it was a new file could move user data into the recycle bin.

Alternatives considered: storing snapshot bytes in JSONL was rejected because it inflates raw session history; keeping one snapshot per original path was rejected because later touches overwrite earlier states; using `std::fs::canonicalize` plus ambient I/O was rejected because checks and writes can cross symlink boundaries after validation.

## Risks / Trade-offs

- [Snapshot write or read fails] → mark that touch non-restorable and report it; do not infer that an existing file was new.
- [An old anchor lacks existence evidence] → skip an ambiguous write touch; this favors preserving current files over an unsafe deletion.
- [A workspace-contained symlink points into `.dilu`] → resolve the effective path before policy checks and skip prior capture for protected paths.
- [A file changes concurrently after prior capture] → preserve current atomic-write behavior; the snapshot represents the state observed immediately before the authorized tool operation.

## Migration Plan

Write only the new per-touch layout. Read the new layout when `snapshot_index` is present; otherwise read the legacy layout after validating the user ID and relative path. Do not rewrite or delete existing snapshots or session records. A rollback of this code change can still read the previous layout because new fields are optional and old records remain unchanged.

## Open Questions

None.
