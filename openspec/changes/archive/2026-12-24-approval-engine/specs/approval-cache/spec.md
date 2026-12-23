# 规格：授权缓存（approval-cache）

## ADDED Requirements

### Requirement: Tier-ranked cache entries override downward only

The approval cache SHALL record the permission tier at which an action was approved. A cache entry SHALL satisfy a later request only when the requested action's tier ranks at or below the recorded tier (execution overrides write and read; write overrides read; read overrides neither).

#### Scenario: Read-tier approval does not satisfy a write request
- **WHEN** a file mutation was approved at workspace-write scope and a later command execution is requested
- **THEN** the cache does not satisfy the request and the approval flow prompts again

#### Scenario: Execution-tier approval satisfies a write request
- **WHEN** a command was approved at command-execution scope and a later workspace write with the same key is requested
- **THEN** the cache satisfies the request without prompting

### Requirement: Cache persists per workspace and fails closed on corruption

The cache SHALL persist approved entries under `<workspace>/.dilu/approvals.json` and SHALL ignore the entire cache when the file is unreadable, malformed, or carries an unrecognized version, recording the failure in the audit stream.

#### Scenario: Corrupted cache file disables cache
- **WHEN** `approvals.json` exists but is malformed JSON or has an unknown version
- **THEN** no entry is satisfied from cache and the corruption is audited

#### Scenario: Cache hit skips the prompt
- **WHEN** an action matching a recorded cache key and tier is intercepted again
- **THEN** it is allowed without prompting and audited with the approval_cache source

### Requirement: Cache invalidates when plugins change

Disabling or unloading a plugin SHALL clear the in-process approval cache so affected actions prompt again in the same session.

#### Scenario: Plugin disable clears in-process cache
- **WHEN** a plugin is disabled via plugin_manager and an action approved earlier in the session recurs
- **THEN** the cache does not satisfy it and the approval flow prompts again
