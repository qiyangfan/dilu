# Spec Delta

## ADDED Requirements

### Requirement: TUI SHALL use consistent terminal-native visual styling
The TUI SHALL distinguish conversation roles and interaction states through consistent text emphasis, spacing, and restrained semantic color. It SHALL respect the terminal's default foreground and background and SHALL NOT rely on color alone to communicate a role or state.

#### Scenario: Distinguish message roles and states
- **GIVEN** the transcript contains user, assistant, system, approval, or error messages
- **WHEN** the TUI renders the transcript
- **THEN** each role or state is identifiable from its label and presentation even when colors are unavailable

#### Scenario: Respect terminal colors
- **GIVEN** the terminal provides its own foreground and background colors
- **WHEN** the TUI renders ordinary message text and empty space
- **THEN** it preserves those defaults and uses color only for limited semantic emphasis

### Requirement: TUI SHALL present pending approval as a focused decision area
While an approval is pending, the TUI SHALL display the request text and the existing approval and denial actions in a distinct area directly above the composer. The user SHALL be able to identify what is being approved without relying on color. The UI SHALL preserve the existing `y` approve and `n` or `Esc` deny behavior; any reviewer rationale is advisory and SHALL NOT be presented as the decision.

#### Scenario: Show the pending approval request
- **GIVEN** an approval request is pending
- **WHEN** the TUI redraws
- **THEN** the approval area shows the request text and `y` approve / `n` or `Esc` deny actions before the user responds

#### Scenario: Preserve the approval decision on a compact terminal
- **GIVEN** an approval request is pending and terminal space is limited
- **WHEN** the TUI redraws
- **THEN** it keeps the request, decision actions, and input visible before older transcript content, usage details, or secondary hints

## MODIFIED Requirements

### Requirement: TUI SHALL present conversation, input, status, and usage with distinct visual regions
The TUI SHALL present conversation, input, status, and usage with a restrained, content-first visual hierarchy. Its layout SHALL adapt to terminal width and height so the current input, actionable status, and latest conversation remain visible; lower-priority hints SHALL NOT displace them. The latest visible content SHALL remain reachable in narrow terminals for long transcripts.

#### Scenario: Render distinct regions
- **GIVEN** the TUI has transcript messages and an input state
- **WHEN** the interface redraws
- **THEN** the conversation, input, status, and usage are visually distinct, and the current input and status are easy to find

#### Scenario: Show state-specific footer hints
- **GIVEN** the TUI is idle, busy, or has the usage panel open
- **WHEN** the footer is drawn
- **THEN** its hints match actions available in that state, and narrower terminals prioritize actionable hints over secondary usage details

#### Scenario: Keep latest transcript visible in a narrow terminal
- **GIVEN** a transcript contains long wrapped text that exceeds the visible conversation area or the terminal height is small
- **WHEN** the interface redraws
- **THEN** the latest transcript line, current input, and actionable status remain visible without text being hidden behind fixed regions

#### Scenario: Keep role and status styling readable in a narrow terminal
- **GIVEN** the terminal is too narrow to display all optional labels or hints
- **WHEN** the interface redraws
- **THEN** it keeps message content and the current actionable state readable before secondary decoration or hints
