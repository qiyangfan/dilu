# file-pair-rollback Specification

## Purpose

会话回溯 / 撤回 / 消息编辑把对话切回过去时，模型在这些回合里写过的文件原本留
在工作区，对话与文件状态脱节。本能力域把被回退回合的文件副作用一并回滚：回合
触达留痕（含执行前快照），回溯后经确认问答逐文件恢复（快照写回、新建进回收
站、删除从回收站恢复），覆写但快照缺失的路径不可恢复、跳过并如实上报；git
sha 仅作回溯上下文记录，回滚不执行任何 git 写操作。结局落 append-only 会话
记录，拒绝 / 无通道时文件不动（fail closed）。

## Requirements

### Requirement: File Pair Rollback on Conversation Rewind

The system SHALL append an `agent.file_anchor` record for every completed turn with successful file touches. Each restorable prior state SHALL have its own snapshot under `<workspace>/.dilu/rollback/`, tied to the anchor record and touch index, with a maximum of 1 MiB per file. Oversized or unreadable prior content SHALL be marked non-restorable.

#### Scenario: Turn with file writes leaves an anchor record

- **WHEN** a turn completes after the model writes or edits a workspace file
- **THEN** an `agent.file_anchor` record is appended with the turn's user record ID and each touch in execution order
- **AND** each readable prior state is stored in a distinct snapshot tied to that anchor

#### Scenario: Turn without file changes leaves no anchor record

- **WHEN** a turn completes with no successful WriteFile, EditFile, DeleteFile, or RestoreFile execution
- **THEN** no `agent.file_anchor` record is appended

#### Scenario: Oversized prior content is not restorable

- **WHEN** the file modified during a turn exceeded 1 MiB before modification
- **THEN** the anchor records the touch as non-restorable and no snapshot content is stored

### Requirement: Rollback Requires Explicit Confirmation

WHEN a rewind, retract, or edit removes turns that have `agent.file_anchor`
records, the system SHALL collect the anchors of the removed turns and ask for
explicit confirmation through the approval prompt channel before touching any
workspace file; without confirmation (declined, no channel, or timeout) file
state SHALL remain unchanged and the outcome SHALL be reported verbatim.

#### Scenario: Approved rollback restores prior state

- **WHEN** the user confirms the rollback of a rewound turn that modified
  `a.txt` (edited), created `b.txt`, and deleted `c.txt`
- **THEN** `a.txt` content is restored from the snapshot, `b.txt` is moved to
  the recycle bin, `c.txt` is restored from its recycle-bin entry
- **AND** an `agent.file_rollback` record with per-file outcomes is appended

#### Scenario: Declined rollback changes nothing

- **WHEN** the user declines the rollback confirmation
- **THEN** no workspace file is modified
- **AND** the response states that files were not rolled back

#### Scenario: No approval channel fails closed to no rollback

- **WHEN** a rewind with pending anchors runs without an approval prompt channel
- **THEN** no workspace file is modified
- **AND** the response states that files were not rolled back

#### Scenario: Non-restorable paths are reported

- **WHEN** a rollback encounters a touch recorded as non-restorable or whose
  snapshot is missing
- **THEN** that path is skipped
- **AND** the response lists the path as not restorable

### Requirement: Rollback Restores Only Provably Restorable Touches

Rollback SHALL use only the per-touch snapshot and recycle-bin data recorded in the anchor, process touches in reverse execution order, and SHALL NOT run git write operations.

#### Scenario: Overwrite with missing snapshot is skipped verbatim

- **WHEN** a rollback encounters a write touch whose `existed` flag is true and whose snapshot is missing
- **THEN** the touched file keeps its current content
- **AND** the response reports the path as not restorable

#### Scenario: Newly created file without snapshot is recycled

- **WHEN** a rollback encounters a write touch whose `existed` flag is false and the file currently exists
- **THEN** the file is moved into the recycle bin

#### Scenario: Repeated writes restore the state before the turn

- **WHEN** a turn writes the same file from `v1` to `v2` and then from `v2` to `v3`
- **THEN** rollback restores the `v2` snapshot first and then the `v1` snapshot
- **AND** the file ends with `v1`

#### Scenario: Unreadable existing file is not treated as new

- **WHEN** a write succeeds on an existing file but its prior bytes could not be read
- **THEN** the anchor marks the file as existing and non-restorable
- **AND** rollback leaves the current file in place

#### Scenario: Legacy anchor without existence evidence is skipped

- **WHEN** an older anchor has no `existed` field and no readable snapshot
- **THEN** rollback skips the write touch and reports it as not restorable

#### Scenario: Rollback never runs git write operations

- **WHEN** a rollback runs in a git workspace whose anchors carry a HEAD sha
- **THEN** no `git checkout` or `git restore` command is executed
- **AND** restoration uses only snapshots and recycle-bin entries

### Requirement: File Touch Capture Follows Authorization

The system SHALL capture prior file bytes only after the write or edit action passes authorization and the read policy permits that path.

#### Scenario: Authorized readable file is captured

- **WHEN** a write or edit action is authorized for a readable workspace file
- **THEN** the prior bytes are captured before the file changes

#### Scenario: Denied write does not read prior bytes

- **WHEN** a write or edit action is denied by authorization
- **THEN** no prior file bytes are read or recorded

#### Scenario: Read-policy path is not captured for rollback

- **WHEN** a write or edit target is denied by the read policy
- **THEN** its prior bytes are not read or stored
- **AND** rollback does not guess that the file was newly created

### Requirement: Rollback File Access Stays Within the Workspace

The system SHALL resolve rollback paths within the selected workspace and SHALL refuse to read or write a snapshot or target outside it.

#### Scenario: Valid workspace snapshot is restored

- **WHEN** an approved rollback uses a valid snapshot and target inside the workspace
- **THEN** the target is restored from that snapshot

#### Scenario: Session path cannot escape the workspace

- **WHEN** an anchor contains an absolute path, parent traversal, or a path through a symlink that escapes the workspace
- **THEN** rollback leaves the outside file unchanged and reports the touch as failed

#### Scenario: Snapshot directory symlink cannot write outside

- **WHEN** `.dilu/rollback` resolves through a symlink outside the workspace
- **THEN** snapshot persistence fails for that touch and no outside file is created or changed
