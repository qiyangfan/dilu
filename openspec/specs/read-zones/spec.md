# read-zones Specification

## Purpose

通用读路径（read_file / search_files）的读禁区策略：保留区 `.dilu/**` 与
凭据形态路径默认拒读，项目可用 `.dilu/read-policy.json` 追加禁区（只增不减），
策略损坏即全拒（fail closed）。填补「写管得严、读基本不管」的行业失守点，
保证记忆、审计、hooks 配置与锁等机制数据不被通用读绕过各自的专用守护。

## Requirements

### Requirement: Reserved zone denied by default

The generic read tools (`read_file`, `search_files`) SHALL deny every path whose
first segment is `.dilu` (matched case-insensitively), in addition to the
credential-like path list. Long-term memory stays reachable only through the
dedicated memory tools, whose own guards (line caps, backup semantics) are not
bypassed by generic reads.

#### Scenario: Reading a reserved-zone file is denied

- **WHEN** `read_file` is called with `.dilu/hooks.lock`
- **THEN** the read is denied with a deterministic error naming the read policy
- **AND** a `read_policy_denial` audit record is written through the existing
  `authorization_decision` event kind with decision `denied` and source
  `read_policy`

#### Scenario: Disguised paths cannot reach the reserved zone

- **WHEN** `read_file` is called with `./.dilu/hooks.lock` or `a/../.dilu/hooks.lock`
- **THEN** the path is normalized before matching and the read is denied
  identically to the direct form

#### Scenario: Memory remains on its dedicated channel

- **WHEN** a read-only session calls `memory_read` for a memory topic file
- **THEN** the read follows the memory-files specification and succeeds

#### Scenario: Search skips reserved-zone files without listing them

- **WHEN** `search_files` would match content inside `.dilu/trash`
- **THEN** the file is skipped without its name appearing in results
- **AND** the result reports the number of policy-skipped files

### Requirement: Project policy only extends the deny list

WHEN `<workspace>/.dilu/read-policy.json` exists, the system SHALL merge its
`additional_denied` glob patterns (segment globs: `**` across segments, `*`
within a segment, case-insensitive) into the deny list as a union. The system
SHALL NOT provide any configuration that removes default or credential entries.

#### Scenario: Additional denied directory is unreadable

- **WHEN** the policy file contains `"additional_denied": ["vendor-secret/**"]`
  and `read_file` targets `vendor-secret/key.txt`
- **THEN** the read is denied and the audit event is recorded

#### Scenario: Defaults cannot be removed

- **WHEN** any configuration attempts to exempt `.dilu/**` or a credential-like
  path from the deny list
- **THEN** such configuration does not exist and the entries stay denied

### Requirement: Corrupted policy denies all generic reads

WHEN the policy file exists but cannot be parsed, contains an invalid pattern,
or cannot be read from disk, the system SHALL deny every `read_file` and
`search_files` call with a deterministic error naming the file and the reason,
until the file is fixed or removed. A mtime change reloads the policy without
restarting the session.

#### Scenario: Malformed JSON denies reads

- **WHEN** the policy file contains malformed JSON and `read_file` targets a
  normal workspace file
- **THEN** the read is denied with an error naming `read-policy.json`

#### Scenario: Fixing the file restores reads without restart

- **WHEN** the policy file is corrected on disk and `read_file` is called again
- **THEN** the new content takes effect and allowed reads succeed
