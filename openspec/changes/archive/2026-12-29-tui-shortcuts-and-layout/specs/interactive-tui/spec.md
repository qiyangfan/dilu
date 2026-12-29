# Spec Delta

## ADDED Requirements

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
