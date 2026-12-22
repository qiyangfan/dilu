# Delta Specification

## ADDED Requirements

### Requirement: Hard interrupt stops a running turn

The system SHALL provide a hard-interrupt control that stops a running conversation turn. The control SHALL be handled by the interface layer at all times while a turn is running, and the agent loop SHALL observe it at its natural boundaries (before each model request and before each tool execution). A hard interrupt SHALL NOT be deniable by any extension, hook, or plugin.

#### Scenario: Interrupt while a turn is running
- **WHEN** the user triggers the interrupt control while a turn is running
- **THEN** the agent loop stops at the next natural boundary without executing further tool calls or issuing further model requests, and the turn ends with an interrupt notice instead of a final answer

#### Scenario: Interrupt between tool calls is recorded
- **WHEN** a turn is interrupted after an assistant message requested tool calls
- **THEN** the interrupted fact is recorded in the session journal as part of the original record, and pending tool calls from the interrupted assistant message get typed error tool results in the journal

#### Scenario: Interrupt when no turn is running
- **WHEN** the user triggers the interrupt control while no turn is running
- **THEN** the interface stays ready and no journal entry is written

### Requirement: Queued messages are delivered in order

While a turn is running, the interface SHALL accept a submitted prompt, show it in the transcript as queued, and deliver it to the conversation backend after the running turn finishes, in submission order. Queued prompts SHALL NOT be dropped when the running turn completes.

#### Scenario: Prompt submitted while a turn is running is queued
- **WHEN** the user submits a non-empty prompt while a turn is running
- **THEN** the prompt is shown in the transcript as queued, no second backend request starts concurrently, and after the running turn finishes the queued prompt is sent to the backend in submission order

#### Scenario: Multiple queued prompts keep their order
- **WHEN** two prompts are submitted while a turn is running
- **THEN** after the running turn finishes, the backend receives them in the order they were submitted
