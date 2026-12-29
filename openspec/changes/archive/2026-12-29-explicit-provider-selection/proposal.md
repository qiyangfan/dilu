# Proposal

## Why

When `DILU_PROVIDER` is absent, the application silently selects Gemini if a Gemini key is available. That makes a machine's ambient credential choose the provider, which conflicts with model neutrality and can send prompts to a provider the user did not select.

## What Changes

- Require an explicit `DILU_PROVIDER` for interactive and one-shot runs; report a clear configuration error before starting the TUI or sending a request.
- Keep existing model defaults for Gemini and DeepSeek after the user explicitly selects that provider.
- Keep the tool-docs gate independent from user provider selection because it does not contact a model.

### Non-goals

- Add an interactive provider/model picker or a new config file.
- Change supported providers, model identifiers, credentials, permission tiers, or request behavior.
- Choose a provider for the user in project defaults.

## Capabilities

### Modified Capabilities

- `agent-runtime`: provider selection must be explicit.

## Impact

- `crates/dilu/src/config.rs`, `crates/dilu/src/main.rs`, config tests, README, and `openspec/specs/agent-runtime/spec.md`.
- Existing users must set `DILU_PROVIDER` in their environment. `DILU_MODEL` remains optional for Gemini and DeepSeek.
- Related decision: ADR-0004 requires model neutrality and provider protocol parity; this change removes an implicit provider choice without changing protocol support.
