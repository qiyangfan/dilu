# approval-cache（delta）

## ADDED Requirements

### Requirement: Cache state stays inside the workspace

The approval cache SHALL only load entries from, and persist entries to, state that resolves inside the workspace. When the state directory or the cache file resolves outside the workspace (including through a symbolic link), the cache SHALL behave as corrupted: no entry is satisfied, the corruption is audited, and persisting SHALL fail without writing outside the workspace.

#### Scenario: Symbolic-link state directory fails closed
- **GIVEN** a workspace whose `.dilu` directory is a symbolic link pointing outside the workspace
- **WHEN** the approval cache is loaded or a new approval is persisted
- **THEN** the cache behaves as corrupted: no entry is satisfied, persisting fails, and the external target bytes are unchanged

#### Scenario: Symbolic-link cache file fails closed
- **GIVEN** `approvals.json` inside the workspace is a symbolic link to a file outside the workspace
- **WHEN** the approval cache is loaded or a new approval is persisted
- **THEN** the cache behaves as corrupted: no external content is read or written, and persisting fails without altering the external file

### Requirement: Cache file is size-capped

The cache file SHALL be size-capped at 1 MiB: a cache file larger than this cap SHALL be treated as corrupted instead of being read into memory in full.

#### Scenario: Oversized cache file fails closed
- **GIVEN** `approvals.json` inside the workspace exceeds 1 MiB
- **WHEN** the approval cache is loaded
- **THEN** the cache behaves as corrupted: no entry is satisfied and no full-file read into memory occurs

### Requirement: Cache persists per workspace and fails closed on corruption

The cache SHALL persist approved entries under `<workspace>/.dilu/approvals.json` and SHALL ignore the entire cache when the file is unreadable, malformed, or carries an unrecognized version, recording the failure in the audit stream.

#### Scenario: Corrupted cache file disables cache
- **WHEN** `approvals.json` exists but is malformed JSON or has an unknown version
- **THEN** no entry is satisfied from cache and the corruption is audited

#### Scenario: Cache hit skips the prompt
- **WHEN** an action matching a recorded cache key and tier is intercepted again
- **THEN** it is allowed without prompting and audited with the approval_cache source
