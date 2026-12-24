# Spec Delta

## MODIFIED Requirements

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

## ADDED Requirements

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
