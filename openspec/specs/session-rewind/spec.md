# session-rewind Specification

## Purpose

对话级回溯：树内分支切换（Ctrl+R 单步回退），原分支保留；branch 标记重开按末记录祖先链还原；busy 时拦截（ADR-0017）。

## Requirements

### Requirement: Rewinding switches the active branch without deleting history

The session journal SHALL move the conversation view to an earlier user message by switching the active branch, and SHALL keep every existing record and byte unchanged.

#### Scenario: Rewind drops the last exchange from the view but not from the file

- **WHEN** a session with user and assistant messages rewinds to the previous user message
- **THEN** the active view contains only messages up to that user message, the rewound records remain readable in the session file, and the file bytes prior to the rewind are a prefix of the bytes after

#### Scenario: Rewind requires an earlier user message

- **WHEN** the active branch has fewer than two user messages
- **THEN** rewinding fails without appending any record

### Requirement: Rewinding marks the active branch for reopen

The session journal SHALL append an explicit branch marker after rewinding so reopening lands on the rewound branch.

#### Scenario: Reopen after rewind lands on the rewound branch

- **WHEN** a session rewinds to an earlier user message and is reopened
- **THEN** the reopened view matches the rewound branch view and excludes the records after the rewind point

### Requirement: Rewind targets must be user messages

The journal SHALL reject rewinding to a record that is not a user message record.

#### Scenario: Rewind to a non-user record is rejected

- **WHEN** rewinding targets an assistant, tool, or non-message record
- **THEN** the operation fails without changing the view or appending records
