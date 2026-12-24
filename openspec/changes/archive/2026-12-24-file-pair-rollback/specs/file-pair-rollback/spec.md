# file-pair-rollback Delta Spec

## ADDED Requirements

### Requirement: File Pair Rollback on Conversation Rewind

The system SHALL record workspace file modifications made during a turn as an
append-only `agent.file_anchor` session record with the turn's user record ID,
an optional git anchor (HEAD sha when the workspace is a git repository), and
the touched-file list; prior file content snapshots SHALL be stored under
`<workspace>/.dilu/rollback/` capped at 1 MiB per file, and files exceeding the
cap SHALL be recorded as non-restorable.

#### Scenario: Turn with file writes leaves an anchor record

- **WHEN** a turn completes in which the model wrote a workspace file through
  the WriteFile or EditFile tool
- **THEN** an `agent.file_anchor` record referencing the turn's user record ID
  is appended to the session file with the touched path
- **AND** the file's prior content is stored under `.dilu/rollback/` keyed by
  the user record ID

#### Scenario: Turn without file changes leaves no anchor record

- **WHEN** a turn completes with no successful WriteFile, EditFile, DeleteFile,
  or RestoreFile execution
- **THEN** no `agent.file_anchor` record is appended

#### Scenario: Oversized prior content is not restorable

- **WHEN** the file modified during a turn exceeded 1 MiB before modification
- **THEN** the anchor records the touch as non-restorable and no snapshot
  content is stored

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

Rollback SHALL use only the per-touch snapshot and recycle-bin data recorded in
the anchor, and SHALL NOT run git write operations; the recorded git sha is
informational only.

#### Scenario: Overwrite with missing snapshot is skipped verbatim

- **WHEN** a rollback encounters a write touch whose `existed` flag is true and
  whose snapshot is missing
- **THEN** the touched file keeps its current content
- **AND** the response reports the path as not restorable

#### Scenario: Newly created file without snapshot is recycled

- **WHEN** a rollback encounters a write touch whose `existed` flag is false
  (the file did not exist before the turn) and the file currently exists
- **THEN** the file is moved into the recycle bin

#### Scenario: Rollback never runs git write operations

- **WHEN** a rollback runs in a git workspace whose anchors carry a HEAD sha
- **THEN** no `git checkout` or `git restore` command is executed
- **AND** restoration uses only snapshots and recycle-bin entries
