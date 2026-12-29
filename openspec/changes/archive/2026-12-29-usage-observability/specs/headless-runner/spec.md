# Spec Delta

## ADDED Requirements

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
