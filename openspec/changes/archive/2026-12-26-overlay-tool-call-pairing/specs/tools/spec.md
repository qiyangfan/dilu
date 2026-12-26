## MODIFIED Requirements

### Requirement: Model-initiated context compression tool

The system SHALL provide a `context_compress` tool that summarizes a message range by message identifiers through the registered summary executor, appends the resulting summary overlay to the journal, and removes the covered messages from the model view while the originals stay readable and searchable. When the summary executor fails or its circuit breaker is open, the tool SHALL return a typed error without appending anything.

#### Scenario: Compress a range and keep originals searchable
- **WHEN** the model calls `context_compress` with a valid message-id range while a summary executor is registered
- **THEN** an overlay covering the range is appended, a later `context_search` still finds text from the covered messages, and `context_status` reports the overlay count increased by one

#### Scenario: Executor failure leaves the view unchanged
- **WHEN** the summary executor returns an error or the failure circuit is open
- **THEN** the tool returns a typed error, no overlay is appended, and the view stays unchanged

## ADDED Requirements

### Requirement: context_compress aligns ranges to tool turns

When the requested range boundary falls inside a tool turn, `context_compress` SHALL align the effective range to tool-turn boundaries before summarizing and SHALL report the actual covered message count. When the aligned range conflicts with an existing overlay, the tool SHALL return a typed invalid-input error without appending anything.

#### Scenario: Range crossing a tool turn is aligned before compression
- **WHEN** the model calls `context_compress` with a range whose end splits an assistant tool_calls message from its tool results
- **THEN** the start snaps back to the turn's first message and the end retreats before the turn, the appended overlay covers the aligned range, and the reported covered message count reflects the aligned range

#### Scenario: Aligned range conflicting with an existing overlay
- **WHEN** the aligned range partially overlaps an existing overlay
- **THEN** the tool returns a typed invalid-input error and no overlay is appended
