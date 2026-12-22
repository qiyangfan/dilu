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
