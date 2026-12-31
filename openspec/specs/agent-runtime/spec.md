# agent-runtime Specification

## Purpose

Runs bounded model conversations with registered tools and preserves every model-visible exchange in a replayable session, while keeping provider selection and tool permissions under explicit application control.

## Requirements

### Requirement: The application selects a configured provider and model
The application SHALL select only the provider named by nonblank `vendor` and/or `protocol` in the JSON config, resolve it through a preset or explicit custom configuration and explicit/default protocol, use its configured model or default, read credentials only from its configured environment variable, and fail startup on missing or invalid settings, options, endpoints, protocols, or credentials.

#### Scenario: Start with the default Gemini configuration
- **GIVEN** the config file sets `"vendor": "gemini"` (or `"vendor": "google"`, or `"protocol": "gemini"`) and `GEMINI_API_KEY` is present
- **WHEN** `model` is unset
- **THEN** the application selects the Google Gemini preset, its verified official endpoint, and `gemini-3.5-flash-lite`

#### Scenario: Start with another supported provider
- **GIVEN** the config file supplies a supported provider's model and required credential environment variable
- **WHEN** `vendor` and/or `protocol` names that provider while credentials for other providers are available
- **THEN** the application uses only the selected provider, protocol, and model for the conversation

#### Scenario: Start with a custom vendor and explicit protocol
- **GIVEN** the config file sets an unknown vendor slug, a supported protocol, a valid explicit `base_url`, and a credential environment variable
- **WHEN** the credential environment variable is present
- **THEN** the application starts with the custom vendor using the selected protocol adapter and sends requests only to the configured endpoint

#### Scenario: Reject missing provider selection
- **GIVEN** credentials for one or more supported providers are available
- **WHEN** neither `vendor` nor `protocol` is set in the config file, even if `DILU_PROVIDER` is set in the environment
- **THEN** the application exits with an error naming provider vendor or protocol before starting the terminal interface or sending a model request

#### Scenario: Reject unknown vendor without protocol
- **GIVEN** the config file sets a vendor slug that has no built-in preset
- **WHEN** `protocol` is not set
- **THEN** the application exits with a configuration error naming the missing protocol before starting the terminal interface or sending a model request

#### Scenario: Reject missing cloud option or credential before startup
- **GIVEN** the config selects Azure OpenAI, Vertex AI, or AWS Bedrock
- **WHEN** a required option such as region, project, location, deployment, or API version is missing, or the required credential environment variable is unset or blank
- **THEN** the application exits before starting the terminal interface with an error naming the missing field or variable and without exposing any secret value

### Requirement: Runtime settings load from a JSON config file
The application SHALL load runtime settings from a platform JSON config file or `--config PATH` and fail startup on unknown fields. Environment variables SHALL supply credentials and allowlisted shell variables only; ordinary `DILU_*` variables SHALL NOT override file settings. Provider `auth`, `options`, `headers`, `credential_env`, and `base_url` SHALL be validated against the resolved preset and protocol before any request.

#### Scenario: Default config path is used when no path is given
- **WHEN** `--config` is not provided
- **THEN** the application reads `$XDG_CONFIG_HOME/dilu/config.json` (or `~/.config/dilu/config.json` on Linux), `~/Library/Application Support/dilu/config.json` on macOS, or `%APPDATA%\dilu\config.json` on Windows

#### Scenario: Unknown config field is rejected
- **WHEN** the config file contains an unknown top-level or section field, including an unknown provider option or authentication field
- **THEN** startup fails with a config file error naming the field

#### Scenario: Explicit config path overrides the default path
- **WHEN** the user starts dilu with `--config /path/to/config.json`
- **THEN** the application loads settings from that file instead of the platform default path

#### Scenario: Credentials come from the environment
- **WHEN** the config file selects a provider and names its credential environment variable
- **THEN** the provider credential is read from that environment variable while `DILU_PROVIDER`, `DILU_MODEL`, and other `DILU_*` variables are ignored

#### Scenario: Credential literal in config is rejected
- **WHEN** the config file attempts to place a credential value directly in `credential_env`, `auth`, `headers`, or a URL instead of naming an environment variable
- **THEN** startup fails with a configuration error without echoing the value

#### Scenario: Custom headers cannot override authentication
- **WHEN** `headers` contains an authentication header name or an invalid header name/value
- **THEN** startup fails with a configuration error naming `headers` and no request is sent

#### Scenario: Invalid option for resolved provider is rejected
- **WHEN** `options` contains a key not declared by the resolved preset/protocol or a value outside its allowed set
- **THEN** startup fails with a configuration error naming `options` and the invalid key before sending any request

#### Scenario: Review provider follows the same validation
- **WHEN** the config declares an independent `review` provider with a vendor, protocol, endpoint, options, or credential environment variable
- **THEN** startup validates the review provider using the same preset, protocol, endpoint, authentication, and option rules as the active provider

#### Scenario: Reject missing or invalid configuration
- **GIVEN** the user selected a provider
- **WHEN** it lacks its required credential, model, valid endpoint, or a valid protocol/preset combination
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

### Requirement: Runtime provider errors distinguish configuration, capability, and transport failures
The application SHALL classify provider failures as configuration errors, unsupported protocol capabilities, missing credentials, or transport/HTTP errors. Configuration and credential errors SHALL fail before sending a request; capability errors SHALL fail before sending the affected request; transport and HTTP errors SHALL return the provider's typed error without automatic retry, endpoint fallback, or provider fallback.

#### Scenario: Unsupported capability is rejected before sending
- **WHEN** the selected protocol adapter cannot represent a requested capability such as an image attachment
- **THEN** the runtime returns an explicit unsupported-capability error before sending the request and does not silently drop the content

#### Scenario: Transport failure does not switch providers or endpoints
- **WHEN** a request to the configured endpoint fails with a network error, HTTP error, redirect, or oversized response
- **THEN** the runtime reports the typed provider error and does not retry against another endpoint, protocol, or vendor

#### Scenario: Provider identity in events and TUI
- **WHEN** the runtime records or displays provider identity
- **THEN** it uses the canonical vendor slug as the provider identity and, when present, the protocol separately, without relabeling a protocol as a vendor
