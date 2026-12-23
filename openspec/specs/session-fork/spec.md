# session-fork Specification

## Purpose

会话分叉与导出能力域：树内兄弟分支分叉（原分支字节原样保留）、活跃分支显式标记与重开还原（末记录祖先链）、活跃分支纯读导出（含记录 ID、无凭据）。宪法 Article 4：分叉是加记录不是改历史。

## Requirements

### Requirement: Forking creates a sibling branch without deleting history

The session journal SHALL create a fork by appending new records whose parent chain starts at an existing record, and SHALL keep every existing record and byte unchanged.

#### Scenario: Fork from a message keeps prior bytes intact
- **WHEN** a session with recorded messages forks from an existing message record
- **THEN** the session file contains all prior records unchanged and the first forked append references the fork point as its parent

#### Scenario: Forked conversation excludes the abandoned tail
- **WHEN** a session forks from an earlier message and new messages are appended
- **THEN** reading the path of the new tip returns only the ancestors up to the fork point plus the new messages, and the abandoned records remain readable via their own path

### Requirement: The active branch is explicit and survives reopen

The session journal SHALL record an explicit branch marker when the active branch changes, SHALL reopen on the last record's ancestry chain (the marked branch including messages appended after the marker), and SHALL fall back to the trunk (the last record) when no record exists beyond the session root.

#### Scenario: Reopen lands on the marked branch
- **WHEN** a session with a branch marker is reopened
- **THEN** the restored conversation contains the marked branch's messages in root-to-tip order

#### Scenario: Reopen without markers uses the trunk
- **WHEN** a session created before branch markers exists is reopened
- **THEN** the restored conversation follows the last record's ancestry and no error is raised

### Requirement: Export is a read-only derivation

Exporting SHALL write a human-readable transcript of the active branch without appending, modifying, or deleting any session record, and SHALL include each message's record identifier.

#### Scenario: Export does not change the session
- **WHEN** a session is exported to a text file
- **THEN** the session file bytes are unchanged and the export contains one line per message on the active branch with record identifiers

#### Scenario: Export leaks no credentials
- **WHEN** a session whose store never contained provider credentials is exported
- **THEN** the export file contains no credential material
