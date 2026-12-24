# 规格：授权缓存（approval-cache）——热加载增量

## ADDED Requirements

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
