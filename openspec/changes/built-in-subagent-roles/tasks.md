# Tasks

## 1. Profile policy and authorization

- [ ] 1.1 Add failing tests for accepted profile ids, unknown id rejection, and legacy calls without `profile`; verify unknown profiles never start an `AgentLoop`.
- [ ] 1.2 Add one profile metadata registry for prompt source, allowed tools, and background policy; verify each built-in profile resolves to one complete policy.
- [ ] 1.3 Derive provider-visible tool definitions and actual execution from the parent effective tool set intersected with the profile allowlist; verify research/review cannot write or run commands, research web search still requires parent authorization, and implement cannot exceed parent tools or permissions. Verify parent approval deny/ask decisions cannot be bypassed by delegation.
- [ ] 1.4 Replace fixed 16/8 per-response tool-call stops with a shared token and model-round task budget; verify parent and child calls beyond the old limits continue while budget remains, child usage is charged to the parent task, explicit smaller child budgets work, and exhaustion stops before further execution.
- [ ] 1.5 Build child AgentLoop from the shared parent execution policy; verify inherited permission tier, approval interceptor/gateway, sandbox, audit, background task context, and context threshold cannot drift or disappear on either synchronous or background delegation.
- [ ] 1.6 Store child summary overlays in MemoryJournal and apply the inherited context threshold; verify compaction changes only the child model view, retains raw messages during the delegation, and never injects intermediate child messages into the parent journal.

## 2. Prompt data resources

- [ ] 2.1 Add concise English Markdown defaults for research, review, and implement under `crates/dilu/prompts/subagents/`; verify all three are included in the binary resources.
- [ ] 2.2 Add `DILU_AGENT_PROMPTS_DIR` resolution; verify absent override files use defaults, valid overrides affect the next delegation, and empty/unreadable/non-UTF-8 overrides return a typed error before child startup.
- [ ] 2.3 Inject the role instruction separately from the child task prompt; verify profile instructions are present in the child system context and task content remains intact.

## 3. Delegate integration and documentation

- [ ] 3.1 Add the optional `profile` field to `delegate`; verify existing calls preserve their tool schema behavior and explicit profile results include the selected profile id.
- [ ] 3.2 Enforce profile background policy; verify research can use the existing background completion path while review and implement requests with `background: true` fail before execution.
- [ ] 3.3 Update `docs/tools.md` with profile names, role boundaries, and prompt override behavior; verify `dilu tool-docs check` reports no drift.

## 4. Acceptance

- [ ] 4.1 Add scripted end-to-end tests for each profile through the real `AgentLoop` path; verify parent session records contain only the delegate call and final child result.
- [ ] 4.2 Run focused profile, audit, and provider-neutral tests; verify no profile behavior depends on a specific provider implementation.
- [ ] 4.3 Run `make check` and record the complete result before marking implementation complete.
- [ ] 4.4 Complete an independent review of role boundaries, prompt loading, backward compatibility, and the OpenSpec delta; fix all verified findings before archive.

## Workflow follow-up

- Archive the change after implementation, independent review, and `make check` are complete; sync the delta into `openspec/specs/subagent-delegate/spec.md`.
