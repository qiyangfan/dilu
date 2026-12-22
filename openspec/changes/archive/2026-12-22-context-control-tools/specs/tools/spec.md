# Delta Specification

## ADDED Requirements

### Requirement: Model-initiated context compression tool

The system SHALL provide a `context_compress` tool that summarizes a message range by message identifiers through the registered summary executor, appends the resulting summary overlay to the journal, and removes the covered messages from the model view while the originals stay readable and searchable. When the summary executor fails or its circuit breaker is open, the tool SHALL return a typed error without appending anything.

#### Scenario: Compress a range and keep originals searchable
- **WHEN** the model calls `context_compress` with a valid message-id range while a summary executor is registered
- **THEN** an overlay covering the range is appended, a later `context_search` still finds text from the covered messages, and `context_status` reports the overlay count increased by one

#### Scenario: Executor failure leaves the view unchanged
- **WHEN** the summary executor returns an error or the failure circuit is open
- **THEN** the tool returns a typed error, no overlay is appended, and the view stays unchanged

### Requirement: Model-initiated context decompression tool

The system SHALL provide a `context_decompress` tool that removes one overlay identified by its zero-based index, restoring the covered messages into the model view.

#### Scenario: Remove an overlay and restore the view
- **WHEN** the model calls `context_decompress` with the index of an existing overlay
- **THEN** that overlay is removed, the covered messages reappear in the view, and the removed overlay is reported

#### Scenario: Unknown overlay index
- **WHEN** the model calls `context_decompress` with an index outside the overlay list
- **THEN** the tool returns a typed not-found error and no overlay is removed

### Requirement: Model-initiated context search tool

The system SHALL provide a `context_search` tool that performs a case-insensitive substring search over all original messages, including messages hidden by overlays, and returns matching message identifiers with snippets.

#### Scenario: Search finds hidden messages
- **WHEN** the model calls `context_search` with a query that only matches text inside a compressed (overlaid) message
- **THEN** the tool returns that message's identifier and a snippet containing the query

#### Scenario: Empty query
- **WHEN** the model calls `context_search` without a non-empty query
- **THEN** the tool returns a typed invalid-input error

### Requirement: Context status tool

The system SHALL provide a `context_status` tool that reports the total message count, the original (uncompressed) message count, the overlay count, and an estimated token size of the current model view.

#### Scenario: Status reflects compression state
- **WHEN** `context_status` is called after one overlay covers two messages
- **THEN** the reported total message count stays the same, the view message count decreases by the covered count, and the overlay count is one

### Requirement: Context tools respect the enable switch

The four context tools SHALL be registered by default and SHALL be omitted when the `DILU_CONTEXT_TOOLS` environment switch is set to `off`. Without a context control handle the tools SHALL return typed errors instead of panicking.

#### Scenario: Switch off removes the tools
- **WHEN** the runtime starts with `DILU_CONTEXT_TOOLS=off`
- **THEN** none of the four context tools appears in the tool list

#### Scenario: Missing handle degrades to a typed error
- **WHEN** a context tool executes without a context control handle
- **THEN** it returns a typed error and the turn continues
