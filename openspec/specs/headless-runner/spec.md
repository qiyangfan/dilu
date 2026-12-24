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
