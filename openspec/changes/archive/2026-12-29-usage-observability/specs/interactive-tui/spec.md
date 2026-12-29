# Spec Delta

## ADDED Requirements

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
