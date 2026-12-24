# approval-cache（delta）

## MODIFIED Requirements

### Requirement: Cache persists per workspace and fails closed on corruption

The cache SHALL persist approved entries under `<workspace>/.dilu/approvals.json`
and SHALL ignore the entire cache when the file is unreadable, malformed, or
carries an unrecognized version, recording the failure in the audit stream.
Persistence SHALL be atomic (see below) and concurrent approvals SHALL keep
every in-memory entry (see below).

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
