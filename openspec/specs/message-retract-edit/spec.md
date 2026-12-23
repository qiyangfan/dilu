# message-retract-edit Specification

## Purpose

消息撤回与编辑：Ctrl+U 撤回 / Ctrl+W 编辑走新分支语义，原文永存（append-only）；活跃 turn 先打断、动作严格在回合间执行、编辑权在用户；文件副作用不自动回滚（ADR-0017）。

## Requirements

### Requirement: Retracting the last user message switches branch without deleting

The session journal SHALL retract the latest user message by switching the active branch to the previous user message, returning the retracted text, and keeping every record and byte unchanged.

#### Scenario: Retract drops the latest exchange and returns its text

- **WHEN** a session with at least two user messages retracts the last user message
- **THEN** the returned text equals the retracted message content, the active view excludes the retracted exchange, and the session file bytes are unchanged apart from appended records

#### Scenario: Retract requires a retractable message

- **WHEN** the active branch has fewer than two user messages
- **THEN** retracting fails without appending records

### Requirement: Editing creates a new user record on the new branch

The session journal SHALL edit the latest user message by retracting it and appending a new user record with the edited content, marking the branch; the original record remains readable.

#### Scenario: Edit keeps the original text readable

- **WHEN** a user message is edited to new content
- **THEN** the active view ends with the edited content as a user message, the original message record remains readable via its own path, and reopening lands on the edited branch

#### Scenario: Blank edits are rejected

- **WHEN** the edited content is empty or whitespace
- **THEN** the edit fails without appending records

### Requirement: Retract or edit interrupts an active turn first

The backend SHALL trigger the interrupt flag before retracting or editing while a turn is active.

#### Scenario: Busy backend interrupts before retracting

- **WHEN** a retract or edit action is requested while a turn is running
- **THEN** the interrupt flag is triggered before the action executes

### Requirement: File side effects are not rolled back

The retract and edit actions SHALL NOT modify, delete, or restore any workspace file.

#### Scenario: Workspace files survive retraction

- **WHEN** prior turns wrote workspace files and the conversation is retracted or edited
- **THEN** the workspace files remain exactly as written
