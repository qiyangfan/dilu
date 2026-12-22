# Delta Specification

## ADDED Requirements

### Requirement: Command timeout moves the process to background

The system SHALL accept an optional `timeout_seconds` input (1–600, default 60) on Bash actions. When a configured timeout elapses while the process is still running and a background task table is available, the tool SHALL move the process to that table without killing it and SHALL return the new task identifier. Without a table, the tool SHALL return a typed timeout error.

#### Scenario: Timeout moves the command to background without killing it
- **WHEN** an authorized command exceeds its configured timeout while a background task table is available
- **THEN** the tool leaves the process running, records it in the table under a new task identifier, and returns that identifier with a backgrounded marker instead of killing the process

#### Scenario: Timeout without a background task table
- **WHEN** an authorized command exceeds its configured timeout and no background task table is available
- **THEN** the tool returns a typed timeout error for that call and the process is not left in any table

### Requirement: Background task status is queryable

The system SHALL provide a read-only status tool that lists background tasks or reports one task by identifier, including its running state, exit code once exited, and captured output. Querying a status entry SHALL require only read authorization and SHALL not affect the task.

#### Scenario: List background tasks
- **WHEN** the status tool is called without a task identifier
- **THEN** it returns every recorded task with its identifier, command text, running state, and exit code when exited

#### Scenario: One task with captured output
- **WHEN** the status tool is called with an existing task identifier
- **THEN** it returns that task's command text, running state, exit code when exited, and captured stdout and stderr

#### Scenario: Unknown task identifier
- **WHEN** the status tool is called with a task identifier that is not recorded
- **THEN** it returns a typed not-found error without creating an entry

#### Scenario: Status query does not need execution authorization
- **WHEN** the authorization tier permits read actions but not command execution
- **THEN** the status tool still answers, and starting a new background command remains denied
