# approval-cache Specification

## Purpose

进程内授权缓存：同一动作（动作类型 + 目标摘要键）在较高权限档位获得用户批准后，
较低档位的重复请求免于再次询问。条目按档位分级（execution > write > read），
只允许高档位覆盖低档位；批准持久化到 `<workspace>/.dilu/approvals.json`，
损坏即整体失效（fail closed）。缓存命中与失效均发审计事件（source=approval_cache）；
宿主停用/启用插件时进程内批准即时失效，防止已停用插件凭旧批准继续工作。

## Requirements

### Requirement: Tier-ranked cache entries override downward only

The approval cache SHALL record the permission tier at which an action was approved. A cache entry SHALL satisfy a later request only when the requested action's tier ranks at or below the recorded tier (execution overrides write and read; write overrides read; read overrides neither).

#### Scenario: Read-tier approval does not satisfy a write request
- **WHEN** a file mutation was approved at workspace-write scope and a later command execution is requested
- **THEN** the cache does not satisfy the request and the approval flow prompts again

#### Scenario: Execution-tier approval satisfies a write request
- **WHEN** a command was approved at command-execution scope and a later workspace write with the same key is requested
- **THEN** the cache satisfies the request without prompting

### Requirement: Cache persists per workspace and fails closed on corruption

The cache SHALL persist approved entries under `<workspace>/.dilu/approvals.json`
and SHALL ignore the entire cache when the file is unreadable, malformed, or
carries an unrecognized version, recording the failure in the audit stream.
Persistence SHALL be atomic (see "Cache persistence is atomic") and concurrent
approvals SHALL keep every in-memory entry (see "Concurrent approvals keep
every entry").

#### Scenario: Corrupted cache file disables cache
- **WHEN** `approvals.json` exists but is malformed JSON or has an unknown version
- **THEN** no entry is satisfied from cache and the corruption is audited

#### Scenario: Cache hit skips the prompt
- **WHEN** an action matching a recorded cache key and tier is intercepted again
- **THEN** it is allowed without prompting and audited with the approval_cache source

#### Scenario: Interrupted persistence leaves no truncated cache file

- **GIVEN** a persist of `approvals.json` fails partway (write failure or crash)
- **WHEN** the cache is loaded again
- **THEN** either the previous complete cache file or a missing file is observed,
  never a truncated or partially written one

#### Scenario: Concurrent approvals keep every entry

- **WHEN** two actions are approved concurrently in the same process sharing the
  in-memory cache
- **THEN** both entries are visible in the shared cache afterwards

### Requirement: Cache invalidates when plugins change

Disabling or unloading a plugin SHALL clear the in-process approval cache so affected actions prompt again in the same session.

#### Scenario: Plugin disable clears in-process cache
- **WHEN** a plugin is disabled via plugin_manager and an action approved earlier in the session recurs
- **THEN** the cache does not satisfy it and the approval flow prompts again

### Requirement: Cache file hot reload

The approval cache SHALL detect external modifications of the persisted cache file when the shared in-process cache is consulted: if the file's modification time differs from the time it was loaded, the cache SHALL reload the file's contents in full; if the file can no longer be read, the in-process entries SHALL be cleared and the cache SHALL be treated as corrupted. Recording a new approval SHALL NOT itself trigger a reload.

#### Scenario: External cache clear takes effect in the same session

- **WHEN** the user empties `approvals.json` while a session holds the shared cache
- **THEN** a previously approved action prompts again instead of being satisfied from cache

#### Scenario: External corruption disables the cache

- **WHEN** the cache file is replaced with malformed JSON or an unknown version while a session holds the shared cache
- **THEN** no entry is satisfied from cache, the corruption is audited, and the approval flow prompts again

#### Scenario: Recording an approval does not trigger a reload

- **WHEN** a user approves an action and the approval is persisted
- **THEN** the next request with the same key is still satisfied from cache without prompting

#### Scenario: Deleted cache file clears the shared cache

- **WHEN** `approvals.json` is deleted while a session holds the shared cache
- **THEN** all in-process entries are cleared, the deletion is treated as corrupted, and every action that would consult the cache prompts again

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
