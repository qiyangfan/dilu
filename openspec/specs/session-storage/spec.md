# session-storage Specification

## Purpose

为恢复、分叉与后续压缩提供可回放的会话事实源：会话事件以 JSONL 追加落盘（含父指针与环检测），
写入失败后毒化读写以防半截记录被静默复用，原始字节永不改写；使新增记录保留历史字节，并能沿父节点还原会话路径。

## Requirements

### Requirement: Session records are append-only
The system SHALL append each valid session record as a separate JSONL record and SHALL preserve every previously written record byte-for-byte.

#### Scenario: Append a session record
- **WHEN** a valid record is appended to a session
- **THEN** the new record is added after existing records and the earlier bytes remain unchanged

#### Scenario: Reject a record with a missing parent
- **WHEN** a record names a parent that does not exist in the session
- **THEN** the append is rejected and the session file remains unchanged

### Requirement: Session records form a parent-linked tree
The system SHALL allow one parentless root record, and each later record SHALL reference an existing parent. The system SHALL return the selected record's ancestry from root to that record.

#### Scenario: Reject an additional root
- **WHEN** a session already has a root and another record is appended without a parent
- **THEN** the append is rejected and the session file remains unchanged

#### Scenario: Read one branch from a session tree
- **WHEN** a session has records on two branches and a caller selects a record on one branch
- **THEN** the returned path contains only that record and its ancestors in root-to-leaf order

#### Scenario: Reject a duplicate record identifier
- **WHEN** an append uses an identifier already present in the session
- **THEN** the append is rejected without changing existing records

### Requirement: Session store stops serving stale state after append I/O failure
The system SHALL reject reads and further appends from a store instance after its record write or data sync fails, and SHALL require reopening the file to reconcile persisted bytes. Reopening MUST preserve all bytes and either load the complete valid records or return a format error for a partial record.

#### Scenario: Partial write or sync failure poisons the current store
- **WHEN** writing a record or syncing its bytes fails
- **THEN** subsequent reads and appends on that store return a typed poisoned-store error

#### Scenario: A reopened valid session preserves records and ancestry
- **WHEN** a valid session is closed and reopened
- **THEN** the reopened store returns the same records and root-to-leaf parent path

### Requirement: Session formats remain versioned and readable
The system SHALL write records using the current explicit format version and SHALL read every format version it has previously written through a deterministic migration chain. Unknown versions and malformed records MUST return an error without truncating or rewriting the session file.

#### Scenario: Read the current format version
- **WHEN** a valid record uses the current format version
- **THEN** the reader returns its identifier, parent, kind, and payload

#### Scenario: Reject an unknown or malformed record
- **WHEN** a session contains an unknown format version or malformed JSONL record
- **THEN** reading returns a format error and preserves the file bytes
