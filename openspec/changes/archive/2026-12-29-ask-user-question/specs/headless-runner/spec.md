# Spec Delta

## ADDED Requirements

### Requirement: Headless runs hide the question tool

`dilu run` SHALL omit `ask_user_question` from the model-visible tool surface: tool definitions sent to the provider, `tool_catalog` and `tool_search` results SHALL NOT contain it.

#### Scenario: Hide the question tool from the provider
- **GIVEN** a caller starts a `dilu run` invocation
- **WHEN** the runtime builds tool definitions for the provider
- **THEN** the definitions do not contain `ask_user_question`

#### Scenario: Headless catalog and search exclude the question tool
- **GIVEN** a headless run
- **WHEN** the provider queries `tool_catalog` or `tool_search`
- **THEN** neither result contains `ask_user_question`

### Requirement: Headless runs reject unexpected question calls

If a headless run receives an `ask_user_question` call despite the tool being hidden, it SHALL immediately reject it with a typed `interactive_input_unavailable` result including matching error `code`. It SHALL NOT wait, apply `DILU_USER_QUESTION_TIMEOUT_SECS`, or choose a recommended answer even when the configured wait mode is `recommended_after_timeout`.

#### Scenario: Reject an unexpected question call
- **GIVEN** a headless run receives an `ask_user_question` call despite the tool being hidden
- **WHEN** the runtime handles the call
- **THEN** it immediately returns `interactive_input_unavailable` with matching error `code` without opening a prompt, waiting, or selecting a recommendation

#### Scenario: Timed wait configuration does not affect headless runs
- **GIVEN** a headless run configured with `DILU_USER_QUESTION_WAIT_MODE=recommended_after_timeout` and a valid timeout
- **WHEN** a stale context invokes `ask_user_question`
- **THEN** the call fails immediately as `interactive_input_unavailable` without waiting for the timeout or applying recommendations
