# Proposal

## Why

The token limit, fold gate and guard tier are one context-compression policy, but the code stores and passes them as separate values through runtime setup, agent construction, tool context and child-agent inheritance. This refactor removes the internal field-by-field wiring so parent, synchronous child and background child paths keep the same policy as the compression features evolve.

## What Changes

- Add one `ContextPolicy` value that holds the existing token limit, fold gate and guard tier without changing their defaults or validation.
- Pass that policy through runtime, AgentLoop, ToolContext and delegated-agent inheritance as a unit.
- Keep the existing public `SubagentRunSpec` shape working as a compatibility entry point; internal delegation uses the shared policy directly.
- Preserve environment variable names, behavior, error handling and session data.

## Non-goals

- No new compression behavior, configuration keys, defaults or runtime hot-reload behavior.
- No changes to provider selection, summary execution, guard thresholds, tool permissions or session formats.
- No unrelated AgentLoop, RuntimeBackend or ToolContext redesign.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

None. This is a behavior-preserving internal refactor, so the existing context-compression contract does not change.

## Impact

- Affected code: `dilu-core::compression`, AgentLoop, ToolContext and delegate runner; `dilu::RuntimeConfig` and `RuntimeBackend`.
- Public compatibility: existing `SubagentRunSpec` fields and `SubagentRunner::run` remain available.
- Dependencies and persisted data: none.
- Related decisions: ADR-0007 (context compression) and ADR-0018 (background child-agent lifecycle); neither decision changes.
