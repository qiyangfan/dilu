# Tasks

## 1. Bounded core agent loop

- [x] 1.1 Add the core session-journal interface and test-first turn loop; verify a fake provider receives prior messages and registered tool definitions, and a requested registered tool runs once through the configured authorizer.
- [x] 1.2 Add test-first coverage for denied and unknown tools, journal write failure, and the 16-call budget; implement fail-closed stopping, retain an already generated final answer for a transient UI warning when its journal append fails, and verify no tool runs beyond the budget.

## 2. Session persistence adapter

- [x] 2.1 Add the application adapter that maps core messages to versioned session records; verify append-only bytes and message replay after close/reopen, including tool-call and tool-result records.
- [x] 2.2 Add private default session-directory selection and explicit `DILU_SESSION_FILE` resume; verify a new run creates a fresh file and an explicit existing file resumes without rewriting its bytes.

## 3. Configuration and provider composition

- [x] 3.1 Parse provider, model, and permission settings from an injectable environment map; test supported values, defaults, missing credentials, invalid tiers, and rejection of non-loopback compatible endpoints.
- [x] 3.2 Build the application registry from the selected provider and existing tools/search adapters; verify each provider selection resolves to the expected registered capability and no credential enters session payloads or shell environment.

## 4. Executable and integration proof

- [x] 4.1 Add the executable entry point and pass the configured agent backend to the terminal interface; verify startup errors are clear and successful startup does not print credentials.
- [x] 4.2 Add a mock-provider end-to-end test that sends a user prompt, executes one authorized tool, returns a final answer, and reopens the session to verify every exchange; test that a final answer remains visible with a session warning if persistence fails; run `cargo test --workspace --locked`.
- [x] 4.3 Run app/core/provider clippy, formatting, `cargo deny check`, strict OpenSpec validation, and independent review; fix each finding within the allowed rework and record the results.

## Workflow follow-up

- Run `make check` at the M0 stage exit before archiving this change or updating the frozen ROADMAP item.
- Keep the agent runtime available through the existing TUI backend contract; do not add streaming, cancellation, MCP, child agents, or context compression here.
