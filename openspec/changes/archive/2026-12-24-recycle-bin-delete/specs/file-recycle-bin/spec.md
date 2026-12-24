# file-recycle-bin（delta）

## ADDED Requirements

### Requirement: Deleted files go to the recycle bin

The agent SHALL provide a delete tool that moves a workspace file into the
workspace recycle bin (`.dilu/trash/`) with a manifest of its original path,
deletion time, and size, instead of destroying it. The delete action SHALL be
authorized at the execution tier and SHALL be refused for reserved memory
paths, credential-like paths, paths inside `.dilu/`, directories, and symbolic
links.

#### Scenario: Delete moves the file into the recycle bin

- **WHEN** an execution-authorized session deletes an existing workspace file
- **THEN** the original path no longer holds the file, the recycle bin contains
  the payload under the recorded original relative path with a valid manifest,
  and an allowed audit event is emitted

#### Scenario: Delete refuses protected targets

- **WHEN** a session attempts to delete a reserved memory path, a
  credential-like path, a path inside `.dilu/`, a directory, or a symbolic link
- **THEN** the deletion is refused without changing the workspace or the recycle
  bin, and credential-like targets additionally emit the credential denial audit

### Requirement: Restore returns a recycle-bin entry to its original path

The agent SHALL provide a restore tool that moves a recycle-bin entry's payload
back to its manifest-recorded original path and removes the entry. The restore
action SHALL be authorized at the execution tier and SHALL be refused when the
original path already exists.

#### Scenario: Restore puts the file back

- **WHEN** an execution-authorized session restores an existing recycle-bin entry
  whose original path is free
- **THEN** the file content and relative path match the manifest, the entry is
  removed from the recycle bin, and an allowed audit event is emitted

#### Scenario: Restore refuses to overwrite an existing file

- **WHEN** the manifest-recorded original path already holds a file
- **THEN** the restore is refused and both the recycle bin entry and the
  existing file remain unchanged
