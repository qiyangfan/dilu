# headless-runner Specification

## Purpose

`dilu run` 单次无交互入口：把一条提示词走完整 AgentLoop 并退出，供脚本、
评测 runner 与并行 worker 调用。与 TUI 共享同一装配（配置、审批、审计、
会话持久化），不复制简化运行时；无人值守时 Ask 类审批动作 fail closed
立即拒绝并留审计；输出提供 text（人读）与 jsonl（版本化事件序列，包含
run.started/lifecycle/run.completed/run.failed）两种格式；`--session-file`
覆盖 DILU_SESSION_FILE 以支持并行隔离，会话复用既有 append-only 格式。

## Requirements

### Requirement: `dilu run` performs one non-interactive task and exits

The system SHALL provide `dilu run [OPTIONS] [PROMPT]` as a one-shot command that executes one user prompt through the existing AgentLoop and exits after the response completes or fails. It SHALL NOT start the TUI or a persistent server. With no subcommand, the existing interactive startup SHALL remain unchanged. Existing helper, `version`, `update`, and `tool-docs` commands SHALL retain their current dispatch behavior.

#### Scenario: Run a prompt argument without a TUI

- **WHEN** a caller invokes `dilu run "Explain this workspace"`
- **THEN** Dilu executes one prompt through the configured runtime, returns the response, and exits without starting the TUI

#### Scenario: Read a prompt from a pipe

- **WHEN** `dilu run` receives no positional prompt and stdin is a non-terminal stream containing text
- **THEN** Dilu reads stdin through EOF, executes that text as one prompt, and exits after the response

#### Scenario: Reject missing or empty input

- **WHEN** no positional prompt is provided and stdin is a terminal, or the selected prompt is empty after input is read
- **THEN** Dilu reports a usage error to stderr, does not initialize an agent run, and exits with a nonzero status

#### Scenario: Preserve interactive startup

- **WHEN** a caller starts Dilu without a command
- **THEN** Dilu follows the existing TUI startup path

### Requirement: Headless execution uses the configured runtime policy

The headless command SHALL use the same configured provider, model, tools, permissions, workspace trust, hooks, sandbox, approval cache, and per-prompt tool-call budget as the interactive runtime. It SHALL NOT add an automatic-approval or permission-bypass mode.

#### Scenario: Existing policy permits an action

- **WHEN** a prompt requests an action allowed by the configured permission tier and existing authorization rules
- **THEN** the action runs through the same tool and sandbox path as interactive execution

### Requirement: Headless execution fails closed on human approval

When an action requires human approval and no applicable existing authorization allows it, headless execution SHALL reject the action without waiting for a TUI consumer, SHALL NOT execute the action, and SHALL write the existing denial audit event.

#### Scenario: Human approval is required without an interactive gateway

- **WHEN** a prompt requests an action that requires human approval and no applicable approval is already available
- **THEN** Dilu rejects the action immediately, records the denial, does not execute the action, and does not wait for the interactive approval timeout

#### Scenario: Keep TUI approval behavior

- **WHEN** an interactive TUI session requests an action requiring human approval
- **THEN** the existing approval gateway continues to deliver the request to the TUI and handles its response as before

### Requirement: Text output separates the answer from diagnostics

The command SHALL accept `--format text`, which is the default. In text mode, stdout SHALL contain the final response and stderr SHALL contain warnings or diagnostics.

#### Scenario: Print a text response

- **WHEN** a caller runs a prompt with the default format or `--format text`
- **THEN** stdout contains the final response and warnings or diagnostics do not appear on stdout

### Requirement: JSONL output has a versioned event sequence

The command SHALL accept `--format jsonl`. Each stdout line SHALL be a JSON object with `schema_version: 1` and a `type` field. The stream SHALL contain `run.started`, zero or more `lifecycle` events, and exactly one terminal `run.completed` or `run.failed` event after the stream starts. A `run.completed` event SHALL contain the final response. A `lifecycle` payload SHALL use the existing `LifecycleEvent::to_json` view and SHALL NOT include raw tool input, raw tool output, or credentials.

#### Scenario: Produce a successful JSONL stream

- **WHEN** a caller runs a prompt with `--format jsonl` and the agent completes successfully
- **THEN** stdout contains parseable version-1 JSON objects beginning with `run.started`, followed by available lifecycle summaries, and ending with `run.completed` containing the final response

#### Scenario: Keep progress output free of raw tool data

- **WHEN** lifecycle events include a tool call with sensitive arguments or output
- **THEN** the JSONL lifecycle payload contains only the existing event summary fields and does not copy the raw arguments or tool output

### Requirement: Failed runs report failure and exit nonzero

Errors before the JSONL event stream starts SHALL be reported to stderr. Any failed run SHALL exit with a nonzero status. If an agent run fails after JSONL streaming has started and stdout remains writable, stdout SHALL end with one `run.failed` object; that object SHALL NOT copy raw provider or tool error text.

#### Scenario: Report a failed run

- **WHEN** an agent run fails after JSONL streaming has started and stdout remains writable
- **THEN** stdout ends with one `run.failed` object without raw provider or tool error text, stderr may contain diagnostics, and the process exits nonzero

### Requirement: Session selection reuses the existing append-only journal

The command SHALL accept `--session-file PATH`; when supplied, this value SHALL override `DILU_SESSION_FILE` for that invocation. When omitted, the command SHALL use the existing runtime session path rules. New and existing session files SHALL continue to use the existing versioned append-only session format; the headless command SHALL NOT rewrite prior records or treat its stdout event stream as a session journal.

#### Scenario: Create a session at an explicit path

- **WHEN** a caller supplies `--session-file PATH` for a path that does not yet contain a session
- **THEN** the runtime creates and persists the session at that path using the existing session format

#### Scenario: Continue an existing session

- **WHEN** a caller supplies `--session-file PATH` for a valid existing session
- **THEN** the runtime loads and appends to that session without rewriting prior records

#### Scenario: Use separate files for parallel workers

- **WHEN** multiple headless workers run in parallel
- **THEN** each worker uses a distinct session file path; sharing a session file across processes is not guaranteed

### Requirement: JSONL exposes provider usage summaries
`dilu run --format jsonl` SHALL keep existing top-level model, duration and output-token fields and add `provider_id`. When usage is available, it SHALL add an optional `usage_summary` with normalized counts and derived values. Added fields remain optional within `schema_version: 1`; lifecycle events SHALL NOT include prompt or response text.

#### Scenario: Usage summary schema
- **GIVEN** a completed request has provider token usage, model metadata or eligible derived values
- **WHEN** its JSONL lifecycle event is written
- **THEN** `usage_summary` uses `input_tokens`, `output_tokens`, `total_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cache_write_1h_tokens`, `reasoning_tokens`, `cache_read_ratio`, `context_window`, `context_window_scope`, `context_window_source`, `context_window_verified_at`, `input_window_ratio`, `request_duration_ms` and `request_average_output_tokens_per_second` when known; context window scopes are `input_only`, `input_output_total` or `unspecified`; cache ratio is cache reads divided by provider-reported input in the 0.0–1.0 range; input window ratio is input divided by an input-only context window and may exceed 1.0; no cost field is emitted

#### Scenario: Emit a completed request with provider usage
- **GIVEN** a provider request completed and returned token usage
- **WHEN** the JSONL lifecycle event is written
- **THEN** it includes the available normalized provider usage fields

#### Scenario: Omit usage when provider reports none
- **GIVEN** a provider request completed without input or output usage
- **WHEN** the JSONL lifecycle event is written
- **THEN** it omits token counts or leaves them unknown without adding local estimates or zero counts

#### Scenario: Keep existing JSONL consumers compatible
- **GIVEN** a consumer reads `schema_version: 1` lifecycle events
- **WHEN** Dilu adds usage summary fields
- **THEN** existing fields and event order remain unchanged and no existing field becomes required or is removed

#### Scenario: Keep request and response content private
- **GIVEN** a completed request contains private prompt or response text
- **WHEN** Dilu writes the lifecycle event
- **THEN** the event includes only numeric usage and timing summaries, model identity and provenance, with no prompt or response text

### Requirement: JSONL includes optional cost estimates
`dilu run --format jsonl` SHALL 在可用时于 provider lifecycle 事件增加可选的 `cost_summary`，包含金额、币种、provider 实际费用或本地估算标签、价格来源、核验日期和计费条件摘要。字段保持 `schema_version: 1` 向后兼容；费用未知时 SHALL 省略或不输出伪造数值，且不包含请求或响应原文。

#### Scenario: Emit local cost estimate in JSONL
- **WHEN** 请求无 provider 实际费用但价格规则与计费条件完整，写入 JSONL provider 完成事件
- **THEN** 事件包含可选 `cost_summary`，标为本地估算并带价格来源、核验日期、币种与匹配条件

#### Scenario: Omit or mark unknown cost
- **WHEN** 费用无法可靠计算，写入 JSONL provider 完成事件
- **THEN** 不输出伪造金额或零值，旧字段、事件顺序和 `schema_version: 1` 保持不变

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
