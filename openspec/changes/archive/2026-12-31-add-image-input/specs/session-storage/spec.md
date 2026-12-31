# Spec Delta

## ADDED Requirements

### Requirement: Session records SHALL store image attachments inline and validate them
Message records SHALL support an optional attachments list whose entries carry a declared media type, an optional display name, and base64-encoded image bytes. The store SHALL validate attachment count, media type, decoded size, and base64 encoding against the image input limits before writing and while reading. Invalid or oversized attachments MUST be rejected as malformed records without truncating or rewriting the session file.

#### Scenario: Round-trip a message with image attachments
- **WHEN** a message with valid PNG and JPEG attachments is appended and the session is reopened
- **THEN** the reloaded message contains the same media types, display names, byte content, and attachment order

#### Scenario: Reject invalid or oversized stored attachments
- **WHEN** a session record contains invalid base64, an unsupported media type, more than the allowed number of images, or an image exceeding the size limit
- **THEN** reading returns a format error, the session file bytes are preserved, and no partial attachment list is returned

#### Scenario: Text-only messages omit attachment data
- **WHEN** a message without attachments is appended
- **THEN** its record does not require an attachments field and reloads with an empty attachment list

## MODIFIED Requirements

### Requirement: Session formats remain versioned and readable
The system SHALL write records using the current explicit format version and SHALL read every format version it has previously written through a deterministic migration chain, defaulting newly optional data such as message attachments to empty. Unknown or newer unsupported versions and malformed records MUST return an error without truncating or rewriting the session file.

#### Scenario: Read the current format version
- **WHEN** a valid record uses the current format version
- **THEN** the reader returns its identifier, parent, kind, and payload

#### Scenario: Reject an unknown or malformed record
- **WHEN** a session contains an unknown format version or malformed JSONL record
- **THEN** reading returns a format error and preserves the file bytes

#### Scenario: Migrate a version 1 session to current records
- **GIVEN** a session file written with format version 1 contains text-only messages
- **WHEN** the current reader opens it
- **THEN** all records load with empty attachment lists and the existing file bytes remain unchanged until a new record is appended

#### Scenario: Read a mixed-version session after upgrade
- **GIVEN** a version 1 session has had version 2 records appended by the current writer
- **WHEN** the current reader reopens the session
- **THEN** older records migrate deterministically and newer records load with their attachments in original order

#### Scenario: Reject a newer unsupported format version
- **WHEN** a session contains a record with a format version newer than the reader supports
- **THEN** reading returns an unsupported version error and preserves the session file bytes
