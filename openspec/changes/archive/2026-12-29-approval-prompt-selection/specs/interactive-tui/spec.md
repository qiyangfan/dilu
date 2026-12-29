# Spec Delta

## ADDED Requirements

### Requirement: TUI supports keyboard approval selection

While approval is pending, the TUI SHALL show deny and approve actions, focus deny by default, and support Up/Down navigation with Enter to execute the focused action.

#### Scenario: Default focus is deny
- **GIVEN** an approval request becomes pending
- **WHEN** the TUI displays the approval actions
- **THEN** deny is focused and Enter declines unless the user moves focus

#### Scenario: Move focus with the arrow keys
- **GIVEN** an approval request is pending
- **WHEN** the user presses Up or Down
- **THEN** focus moves between deny and approve without resolving the request

#### Scenario: Execute the focused action
- **GIVEN** an approval request is pending
- **WHEN** the user presses Enter
- **THEN** the focused action resolves the request

### Requirement: TUI supports mouse approval selection

While approval is pending, left-clicking an approval action SHALL execute it, and clicking outside the actions SHALL leave the request pending. Mouse capture SHALL be enabled only while approval is pending.

#### Scenario: Click an approval action
- **GIVEN** an approval request is pending
- **WHEN** the user left-clicks approve or deny
- **THEN** the matching action resolves the request

#### Scenario: Ignore clicks outside approval actions
- **GIVEN** an approval request is pending
- **WHEN** the user left-clicks outside the deny and approve actions
- **THEN** the request remains pending and neither action is executed

### Requirement: TUI prioritizes pending approval over usage closure

If approval and usage are both open, `Esc` or `Ctrl+I` SHALL decline approval before other usage-view handling, interrupt a busy turn, and leave the usage panel open.

#### Scenario: Decline approval before closing usage details
- **GIVEN** an approval request and the usage detail panel are both open while a turn is busy
- **WHEN** the user presses `Esc` or `Ctrl+I`
- **THEN** the approval is declined, the turn is interrupted, and the usage detail panel remains open

## MODIFIED Requirements

### Requirement: TUI SHALL close approval and usage prompts with consistent keys

While approval is pending, `y` SHALL approve and `n` or `Esc` SHALL decline. An interrupt key SHALL decline the request before interrupting the turn. When no approval is pending, `Esc` SHALL close the usage panel only while no turn is busy; `Esc` or `Ctrl+I` SHALL interrupt a busy turn even while the usage panel is open.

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
- **WHEN** the user presses `Esc`, `Ctrl+I`, or `Ctrl+C`
- **THEN** the request is declined before the turn is interrupted, so the waiting approval does not remain blocked

#### Scenario: Close usage details with Esc
- **GIVEN** the usage detail panel is open, no approval is pending, and no turn is busy
- **WHEN** the user presses `Esc`
- **THEN** the panel closes and the prompt and transcript remain unchanged

#### Scenario: Interrupt while usage details are open
- **GIVEN** the usage detail panel is open, no approval is pending, and a turn is busy
- **WHEN** the user presses `Esc` or `Ctrl+I`
- **THEN** the turn is interrupted and the usage detail panel remains open

#### Scenario: Show the interrupt action while usage details are open
- **GIVEN** the usage detail panel is open and a turn is busy
- **WHEN** the TUI renders its panel and footer hints
- **THEN** it identifies `Esc` as interrupt and `Ctrl+O` as the way to close the panel
