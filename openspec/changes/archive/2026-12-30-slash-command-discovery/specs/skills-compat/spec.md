# Spec Delta

## ADDED Requirements

### Requirement: TUI SHALL install validated local skills into the workspace

The system SHALL accept a local skill directory or its `SKILL.md`, validate the existing skills format, and copy it under `.agents/skills/` without replacing an existing skill. Installation SHALL reject symlinks, paths escaping the selected source or workspace, invalid frontmatter, excessive depth, file count, or total size. It SHALL NOT execute installation-time files. Management approval SHALL be granted before any destination file is created.

#### Scenario: Install a valid local skill
- **GIVEN** management approval is granted and the destination name is unused
- **WHEN** the user installs a valid local skill directory
- **THEN** the skill is copied into the workspace and appears in the refreshed skill index

#### Scenario: Reject an existing destination
- **GIVEN** a skill with the destination name is already installed
- **WHEN** the user attempts to install another skill with that name
- **THEN** the existing files remain unchanged and the install reports a conflict

#### Scenario: Reject unsafe skill content
- **GIVEN** the source contains a symlink, invalid frontmatter, path traversal, or exceeds a safety limit
- **WHEN** the user attempts installation
- **THEN** no skill files are installed

#### Scenario: Deny install before writing
- **GIVEN** management approval is denied
- **WHEN** the user attempts installation
- **THEN** the destination is unchanged

### Requirement: TUI SHALL invoke a skill for one model request

The TUI SHALL load the named skill body for `/skill <name> [request]` and apply it as an ephemeral system instruction for that model request. The skill body SHALL NOT be appended to the session journal. The user's request SHALL remain the user message, and any tool call SHALL continue through normal permission and approval checks.

#### Scenario: Invoke an installed skill
- **GIVEN** the named skill is installed and valid
- **WHEN** the user invokes it with a request
- **THEN** the current model request receives the skill instructions and the request text

#### Scenario: Keep skill instructions out of session history
- **GIVEN** a skill is invoked
- **WHEN** the model request is assembled
- **THEN** the skill body is present only in the ephemeral request view and not in persisted journal messages

#### Scenario: Reject an unknown skill
- **GIVEN** no installed skill has the requested name
- **WHEN** the user invokes it
- **THEN** no model turn is sent and the TUI reports that the skill is unavailable
