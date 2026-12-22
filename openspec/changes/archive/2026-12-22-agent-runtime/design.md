# Design

## Context

`dilu-core` owns model and tool contracts, the native plugin registry, and application permission tiers. `dilu-session` owns versioned append-only records. `dilu` already depends on core, providers, session, and the terminal interface, but has no executable entry point or production session adapter. See proposal.md and the `agent-runtime` spec for required behavior.

## Goals / Non-Goals

**Goals:**

- Keep the turn loop in `dilu-core`; keep environment parsing, provider construction, file paths, and terminal composition in `dilu`.
- Keep session persistence behind a core interface so `dilu-core` does not depend on `dilu-session`.
- Make the default usable with the already-smoked Gemini model while allowing explicit selection of each existing provider.
- Record the assistant tool-call message before executing any requested tool.

**Non-Goals:**

- Add a second plugin registry, session format, or permission engine.
- Change provider wire formats or add a model-tokenizer dependency.
- Integrate context compression in this change; that remains in the existing `context-compression` change.

## Decisions

1. **Put orchestration in `dilu-core` and persistence adaptation in `dilu`.** The core loop depends on the existing `Provider`, `PluginRegistry`, `Tool`, and `ToolAuthorizer` interfaces. A small session-journal trait exposes ordered messages and append operations; `dilu` maps it to `SessionStore` records. This preserves ADR-0009 dependency direction. Putting the loop in `dilu` would make the core crate boundary nominal and leave other front ends unable to reuse it; making core depend on session would reverse the approved dependency direction.
2. **Use the existing registry for providers and tools.** `DILU_PROVIDER` selects a registered provider, and the same registry supplies tool definitions and tool implementations. This avoids separate maps whose provider IDs or tool definitions could drift. Provider values: `anthropic`, `openai-chat`, `openai-responses`, `gemini`, and `openai-compatible`.
3. **Keep configuration small and fail closed.** `DILU_PROVIDER` defaults to `gemini`; `DILU_MODEL` defaults to `gemini-3.5-flash-lite` only for Gemini and is required otherwise. Credentials come from `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, and `GEMINI_API_KEY`. `DILU_PERMISSION_TIER` accepts `read-only`, `workspace-write`, or `command-execution` and defaults to read-only. The OpenAI-compatible provider requires `DILU_OPENAI_COMPATIBLE_BASE_URL`, which the existing constructor restricts to loopback. A configuration file or CLI parser would add a second format/dependency before there is a broader settings system; environment variables match the existing credential model.
4. **Store one model-visible message per versioned session record.** The core journal interface appends and replays messages; the app adapter maps them to `SessionRecord` kind `agent.message`, preserving role, content, tool calls, and tool result IDs in the payload. The first record is a session metadata root. Each later record points to the last record. Reopening an explicit `DILU_SESSION_FILE` replays those messages; a new run without it creates a fresh file under the user's data directory. Writing a separate transcript or keeping persistence in memory would violate the append-only session source of truth.
5. **Count all model tool calls against one fixed budget of 16 per user prompt.** Denied and unknown calls count too, so the model cannot evade the limit by repeating invalid actions. If a response exceeds the remaining budget, execute only the remaining allowed calls, record safe synthetic results for unexecuted calls, append a local budget-exhausted assistant message, and stop provider calls for that turn. A fixed M0 bound is easier to verify than adding a new tuning surface; a future measured need can change it through a spec update.
6. **Use permission errors as tool results, but persistence errors stop the loop.** A denied, invalid, or failed tool call is returned to the model as a safe result, preserving the provider's tool-call protocol. If writing the user or assistant message fails, do not call the provider or a tool. The assistant tool-call message is written before actions, so if writing a tool result fails after an action, the persisted history still shows the attempted call and the runtime stops immediately. If writing an already generated final assistant answer fails, keep that answer visible only in the current UI with a session warning and block further prompts in that run. Do not truncate or roll back bytes: on restart, replay complete valid records that are present, and reject a malformed or partial record without changing the session file.
7. **Make the terminal interface a thin backend adapter.** `dilu` constructs the agent backend and passes it to the existing `run_tui`; the TUI displays agent output and session-failure status but does not own provider or session persistence behavior. This keeps the current worker-thread boundary and makes mock-provider end-to-end tests possible without a terminal or external credential.

## Risks / Trade-offs

- [Risk] A process can fail after a tool changes a file but before its result is appended. → The assistant tool-call record is durable first; on reopen, an unmatched call remains visible and no further action is issued by the failed run. M0 does not claim transactional rollback of tool side effects.
- [Risk] The fixed 16-call turn limit may stop a useful long task. → It is a fail-closed default satisfying the M0 budget rule; it is reported in the final answer and can be revised only with a spec change.
- [Risk] The default Gemini model can later be retired. → Users can select any supported provider/model through `DILU_PROVIDER` and `DILU_MODEL`; update the default when an actual availability change is verified.
- [Risk] Sessions contain prompts, tool calls, and results. → Create new session files in a user-scoped data directory and keep explicit session paths under user control; never store provider credentials in the journal.

## Migration Plan

There is no executable or released session runtime today. New sessions use the existing session record format and a new `agent.message` record kind. Existing session records remain readable. To stop using the runtime, users can run an earlier binary; no session bytes are rewritten or removed. No dependency changes are planned.