# tools Delta

## MODIFIED Requirements

### Requirement: Background task status is queryable

The system SHALL provide a read-only status tool that lists background tasks or reports one task by identifier, including its running state, exit code once exited, and captured output. The listing SHALL cover both backgrounded commands and background delegate tasks; command and delegate entries SHALL be distinguishable, and a completed delegate entry SHALL expose the delegate's result summary. Querying a status entry SHALL require only read authorization and SHALL not affect the task.

#### Scenario: List background tasks
- **WHEN** the status tool is called without a task identifier
- **THEN** it returns every recorded task with its identifier, command text (prompt digest for delegate entries), running state, and exit code when exited

#### Scenario: One task with captured output
- **WHEN** the status tool is called with an existing command task identifier
- **THEN** it returns that task's command text, running state, exit code when exited, and captured stdout and stderr

#### Scenario: Delegate entries are distinguishable from command entries
- **WHEN** the status tool lists tasks that include both command and delegate entries
- **THEN** each delegate entry is marked with a `kind` field of `"delegate"` and carries the delegated prompt digest in place of command text, while command entries keep their existing shape without a `kind` field

#### Scenario: Completed delegate task report
- **WHEN** the status tool is called with the identifier of a completed background delegate task
- **THEN** it returns that task marked `kind: "delegate"`, not running, with the delegate's result summary

#### Scenario: Unknown task identifier
- **WHEN** the status tool is called with a task identifier that is not recorded
- **THEN** it returns a typed not-found error without creating an entry

#### Scenario: Status query does not need execution authorization
- **WHEN** the authorization tier permits read actions but not command execution
- **THEN** the status tool still answers, and starting a new background command remains denied
