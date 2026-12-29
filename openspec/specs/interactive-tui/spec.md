# interactive-tui Specification

## Purpose

为开发者提供可操作的终端对话界面，能输入请求、查看按顺序返回的内容和运行状态，并在退出时恢复终端原状。

## Requirements

### Requirement: The TUI SHALL accept one prompt at a time

When the interface is ready, a non-empty submitted prompt SHALL be passed unchanged to the conversation backend and shown in the transcript. While a response is pending, the interface SHALL keep receiving terminal events and SHALL NOT queue another submitted prompt.

#### Scenario: Submit a prompt while ready
- **GIVEN** the interface is ready and the input contains non-whitespace text
- **WHEN** the user presses Enter
- **THEN** the original input is shown in the transcript and sent once to the backend

#### Scenario: Reject a prompt while a response is pending
- **GIVEN** the backend is processing a prompt
- **WHEN** the user presses Enter again
- **THEN** no second request is sent or queued, and the interface remains responsive

### Requirement: The TUI SHALL display responses and failures

The interface SHALL display backend responses in transcript order and return to the ready state after each response or failure.

#### Scenario: Display a successful response
- **GIVEN** a submitted prompt is being processed
- **WHEN** the backend returns a response
- **THEN** the response appears after its prompt and the ready status is shown

#### Scenario: Display a backend failure
- **GIVEN** a submitted prompt is being processed
- **WHEN** the backend returns a failure
- **THEN** an error status is shown, the ready state is restored, and another prompt can be submitted

### Requirement: The TUI SHALL show the conversation and input state

The interface SHALL show the ordered transcript, the current input, and whether it is ready, processing a response, or reporting a failure.

#### Scenario: Render the current conversation state
- **GIVEN** the transcript or input changes
- **WHEN** the interface redraws
- **THEN** the latest conversation and status are visible within the current terminal size

#### Scenario: Show the end of a long prompt
- **GIVEN** the prompt is wider than the input area
- **WHEN** the interface redraws
- **THEN** the prompt ending and insertion marker are visible

### Requirement: The TUI SHALL restore terminal state on exit

The interface SHALL restore the terminal modes and screen it changed before returning normally or reporting a runtime error.

#### Scenario: Exit normally
- **GIVEN** the interface is active
- **WHEN** the user requests exit
- **THEN** the terminal is restored before control returns to the caller

#### Scenario: Exit after a terminal error
- **GIVEN** the interface has changed terminal modes
- **WHEN** a terminal operation fails
- **THEN** the interface attempts to restore the terminal before returning the error

#### Scenario: Exit while a backend call is pending
- **GIVEN** the backend is processing a prompt
- **WHEN** the user requests exit
- **THEN** the interface restores the terminal and returns without waiting for or cancelling the backend call

### Requirement: TUI shows a compact latest-request summary
TUI SHALL show a compact summary for the latest completed provider request, including its model and available input/output values. Unavailable values SHALL be shown as unavailable, not zero; the summary SHALL NOT replace the prompt input or status text.

#### Scenario: Latest request has provider usage
- **GIVEN** a provider request completed with input and output usage
- **WHEN** the TUI redraws
- **THEN** the footer shows the model and input/output counts

#### Scenario: Latest request has no provider usage
- **GIVEN** a provider request completed without input or output usage
- **WHEN** the TUI redraws
- **THEN** the footer shows unavailable usage rather than local estimates or zero counts

#### Scenario: No provider request has completed
- **GIVEN** the TUI has no completed provider request in this process
- **WHEN** the TUI redraws
- **THEN** it shows an unavailable usage state rather than zero counts

### Requirement: TUI provides a detailed current-run usage view
TUI SHALL provide a usage detail view reachable with `Ctrl+O`. The view SHALL show completed request rows and current-run totals, including available cache values, model context limit, its vendor source and scope, input window ratio only when input-comparable, request duration, and correctly labelled request-average output rate. It SHALL label unknown values, never mix in local estimates, and not show a cost estimate.

#### Scenario: Open usage details
- **GIVEN** the TUI is active
- **WHEN** the user presses `Ctrl+O`
- **THEN** a usage view opens without submitting or changing the current prompt

#### Scenario: Display request and aggregate details
- **GIVEN** one or more provider requests completed during this process
- **WHEN** the usage view is rendered
- **THEN** it shows per-request values and current-run totals, and identifies provider/model

#### Scenario: Show missing provider metrics
- **GIVEN** a request has no provider cache counts or no reliable model context limit
- **WHEN** the usage view is rendered
- **THEN** the missing values are shown as unknown and are not inferred from local token counts or the compression guard

#### Scenario: Browse a long request list
- **GIVEN** completed requests exceed the visible terminal area
- **WHEN** the user views usage details
- **THEN** the request list can be navigated without changing the conversation transcript

#### Scenario: Close usage details
- **GIVEN** the usage view is open
- **WHEN** the user closes it
- **THEN** the TUI returns to the same conversation and prompt state

### Requirement: TUI usage details show cost with provenance
TUI `Ctrl+O` 用量明细 SHALL 在费用可用时显示金额、币种、provider 实际费用或本地估算标签、价格来源、核验日期及关键计费条件；费用未知时 SHALL 显示未知。费用 SHALL NOT 加入常驻底栏，且打开或关闭费用显示不得改变 prompt 或会话记录。

#### Scenario: Show local cost estimate
- **WHEN** 明细面板渲染一条有完整本地费用估算的请求
- **THEN** 显示估算标签、金额与币种、价格来源与匹配条件，不显示成 provider 实际账单

#### Scenario: Show unknown cost
- **WHEN** 请求缺少价格、计费条件、必要 token 或缓存拆分
- **THEN** 明细面板将费用显示为未知，不显示零金额或套用默认档位的结果

#### Scenario: Usage view preserves input state
- **WHEN** 用户打开或关闭含费用明细的用量面板
- **THEN** 当前 prompt、会话记录和底栏状态保持不变

### Requirement: TUI SHALL use shell-conventional exit and interrupt keys
The interface SHALL exit on `Ctrl+C` when idle. While busy, the first `Ctrl+C` SHALL interrupt the current turn and the next SHALL exit; `Esc` or `Ctrl+I` SHALL also interrupt a busy turn. `Ctrl+D` SHALL exit only when idle with an empty input.

#### Scenario: Exit when idle with Ctrl+C
- **GIVEN** the TUI is idle with no pending turn
- **WHEN** the user presses `Ctrl+C`
- **THEN** the TUI exits immediately and restores the terminal

#### Scenario: Interrupt then exit when busy with Ctrl+C
- **GIVEN** a turn is in progress
- **WHEN** the user presses `Ctrl+C` once
- **THEN** the current turn is interrupted and queued messages are preserved
- **WHEN** the user presses `Ctrl+C` again
- **THEN** the TUI exits immediately and restores the terminal

#### Scenario: Exit with Ctrl+D when idle and input is empty
- **GIVEN** the TUI is idle with an empty input
- **WHEN** the user presses `Ctrl+D`
- **THEN** the TUI exits immediately

#### Scenario: Keep draft when pressing Ctrl+D
- **GIVEN** the input contains a draft
- **WHEN** the user presses `Ctrl+D`
- **THEN** the draft is preserved and the TUI does not exit

#### Scenario: Interrupt a busy turn with Esc or Ctrl+I
- **GIVEN** a turn is in progress
- **WHEN** the user presses `Esc` or `Ctrl+I`
- **THEN** the current turn is interrupted without exiting the process

### Requirement: TUI SHALL close approval and usage prompts with consistent keys
While approval is pending, `y` SHALL approve and `n` or `Esc` SHALL decline. An interrupt key while approval is pending SHALL decline the request before interrupting so no approval stays blocked. `Esc` SHALL close the usage panel without changing the prompt or transcript.

#### Scenario: Approve a pending request
- **GIVEN** an approval request is pending
- **WHEN** the user presses `y`
- **THEN** the request is approved and the pending prompt is cleared

#### Scenario: Decline a pending request
- **GIVEN** an approval request is pending
- **WHEN** the user presses `n` or `Esc`
- **THEN** the request is declined and the pending prompt is cleared

#### Scenario: Interrupt while approval is pending
- **GIVEN** an approval request is pending and a turn is busy
- **WHEN** the user presses an interrupt key
- **THEN** the request is declined before the turn is interrupted, so the waiting approval does not remain blocked

#### Scenario: Close usage details with Esc
- **GIVEN** the usage detail panel is open
- **WHEN** the user presses `Esc`
- **THEN** the panel closes and the prompt and transcript remain unchanged

### Requirement: TUI SHALL present conversation, input, status, and usage with distinct visual regions
The interface SHALL render a status header, a bordered conversation transcript with role labels, an input area with an empty-state prompt and insertion marker, and a two-line footer containing state-appropriate key hints and the usage summary. The latest visible content SHALL remain reachable in narrow terminals for long transcripts.

#### Scenario: Render distinct regions
- **GIVEN** the TUI has transcript messages and an input state
- **WHEN** the interface redraws
- **THEN** the header shows the current status, the transcript shows role labels and message content, the input shows its current text or placeholder, and the footer shows usage and key hints

#### Scenario: Show state-specific footer hints
- **GIVEN** the TUI is idle, busy, or has the usage panel open
- **WHEN** the footer is drawn
- **THEN** its key hints match the actions available in that state and the usage summary remains visible when the panel is closed

#### Scenario: Keep latest transcript visible in a narrow terminal
- **GIVEN** a transcript contains long wrapped text that exceeds the visible conversation area
- **WHEN** the interface redraws in a narrow terminal
- **THEN** the latest transcript line is visible rather than scrolled past the content
