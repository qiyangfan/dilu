# Proposal

## Why

The current terminal interface accepts a backend but the executable has no entry point or agent loop. M0 cannot complete a real prompt, run authorized tools, or persist a replayable session until the existing provider, tool, and session crates are composed into one bounded runtime.

## What Changes

- Add a bounded agent loop that sends conversation history and registered tool definitions to the selected provider, executes tool calls through the existing authorizer, and returns the final answer.
- Persist user messages, provider messages, tool calls, and tool results through the existing append-only session store; allow an explicitly selected session file to resume.
- Add an executable entry point that composes the existing providers, native plugin registry, permission policy, session store, and terminal interface.
- Configure provider, model, permission tier, and optional session path through documented environment variables. Keep credentials in their existing environment variables and pass them only to provider constructors.
- Stop after a fixed per-turn tool-call budget and record every model-visible message and tool outcome before continuing.

## Capabilities

### New Capabilities

- `agent-runtime`: Run bounded model turns with authorized tools and append-only session history.

### Modified Capabilities

- None. The existing terminal interface continues to accept an injected conversation backend; this change supplies the application backend.

## Non-goals

- Streaming responses, interactive approval prompts, resumable background tasks, MCP, child agents, or OS sandboxing.
- Provider/model discovery, a configuration file format, dynamic plugins, or public plugin APIs.
- Context summarization and oversized-result offloading; those remain in the separate `context-compression` change.
- A separate security audit pipeline; the session journal records model tool requests and their outcomes for replay and inspection.

## Impact

- Affected areas: `dilu-core` agent loop and session interface; `dilu` executable/configuration and session adapter; existing provider, tool, plugin, and TUI composition.
- Environment settings: `DILU_PROVIDER`, `DILU_MODEL`, `DILU_PERMISSION_TIER`, and optional `DILU_SESSION_FILE`; credentials use `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, and `GEMINI_API_KEY`. The OpenAI-compatible provider uses a loopback-only `DILU_OPENAI_COMPATIBLE_BASE_URL`.
- No new dependencies. Follows ADR-0004, ADR-0009, ADR-0016, and CONSTITUTION Articles 2, 4, and 6.
- Default provider/model: Gemini with `gemini-3.5-flash-lite`, because this is the available credential and model already passed a real smoke request. Every supported provider remains explicitly selectable.