# agent-runtime Specification

## Purpose

Runs bounded model conversations with registered tools and preserves every model-visible exchange in a replayable session, while keeping provider selection and tool permissions under explicit application control.

## Requirements

### Requirement: The application selects a configured provider and model
The application SHALL use only the supported provider named by a nonblank `DILU_PROVIDER` and SHALL NOT infer a provider from available credentials. It SHALL resolve a valid model from user configuration or that provider's built-in default, pass credentials only to that provider, and refuse to start when required settings or credentials are missing or invalid.

#### Scenario: Start with the default Gemini configuration
- **GIVEN** `DILU_PROVIDER=gemini` and `GEMINI_API_KEY` is present
- **WHEN** `DILU_MODEL` is unset
- **THEN** the application selects Gemini and `gemini-3.5-flash-lite`

#### Scenario: Start with another supported provider
- **GIVEN** the user supplies a supported provider's model and required credential
- **WHEN** `DILU_PROVIDER` names that provider while credentials for other providers are available
- **THEN** the application uses only the selected provider and model for the conversation

#### Scenario: Reject missing provider selection
- **GIVEN** credentials for one or more supported providers are available
- **WHEN** `DILU_PROVIDER` is absent or blank
- **THEN** the application exits with an error naming `DILU_PROVIDER` before starting the terminal interface or sending a model request

#### Scenario: Reject missing or invalid configuration
- **GIVEN** the user selected a provider
- **WHEN** it lacks its required credential, model, or valid endpoint
- **THEN** the application exits with a clear error without starting the terminal interface or exposing credential contents

### Requirement: A user turn can run registered tools

For each user prompt, the application SHALL send the available conversation and tool definitions to the selected provider, SHALL execute returned tool calls only through registered tools and the configured permission tier, and SHALL return tool outcomes to the provider until it produces a final answer.

#### Scenario: Complete a turn with a tool call
- **WHEN** the provider requests a registered tool that the permission tier allows
- **THEN** the application executes it once, sends its result to the provider, and returns the provider's final answer

#### Scenario: Deny a tool call outside the permission tier
- **WHEN** the provider requests a tool action that the configured permission tier denies
- **THEN** the tool does not run and the denial is returned as that tool call's result

#### Scenario: Reject an unregistered tool call
- **WHEN** the provider requests a tool identifier that is not registered
- **THEN** the application does not execute it and returns a safe tool error to the provider

### Requirement: Each user turn has a fixed tool-call budget
The application SHALL execute no more than 16 tool calls for one user prompt and SHALL stop the turn when that budget is exhausted.

#### Scenario: Stop after the budget is exhausted
- **WHEN** the provider requests another tool after 16 tool calls have run in the turn
- **THEN** the application does not execute another tool and returns a budget-exhausted answer

### Requirement: Conversation records are appended before dependent actions
The application SHALL append each user message and provider response before the next dependent request or tool action, and SHALL append each tool outcome before sending it back to the provider. Session records SHALL retain their versioned format and existing bytes.

#### Scenario: Reopen a recorded conversation
- **WHEN** the application opens a session file containing valid records
- **THEN** it restores the recorded conversation in order and appends subsequent records after the existing bytes

#### Scenario: Stop when session persistence fails
- **WHEN** appending a required conversation record fails
- **THEN** the application performs no dependent provider request or tool action, reports a session error, rejects further prompts in that run, and keeps any already generated final answer visible with the warning

#### Scenario: Reopen after an append failure
- **WHEN** the application restarts after an append failure and opens the session file
- **THEN** it replays every complete valid record already present, rejects a malformed or partial record without changing the file, and never removes prior bytes

### Requirement: Invalid permission configuration fails closed
The application SHALL use read-only permission by default, SHALL accept only the three supported permission tiers, and SHALL reject an unknown tier instead of silently granting another tier.

#### Scenario: Use the default permission tier
- **WHEN** no permission tier is configured
- **THEN** file reads and file searches are allowed while writes, command execution, and web search remain denied

#### Scenario: Reject an unknown permission tier
- **WHEN** the configured tier is not a supported value
- **THEN** the application exits before starting the terminal interface and does not run any tool

### Requirement: Provider credentials remain private
The application SHALL never include provider credentials in session records, tool output, or user-visible errors, and SHALL prevent provider credential variables from being inherited by shell tools.

#### Scenario: Record a provider exchange
- **WHEN** a provider request or response is recorded in the session
- **THEN** the record contains conversation data but no provider credential

#### Scenario: Start a shell tool
- **WHEN** a registered shell tool runs
- **THEN** provider credential variables are absent from its inherited environment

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
