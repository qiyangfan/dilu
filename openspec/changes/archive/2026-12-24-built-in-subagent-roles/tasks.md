# Tasks

## 1. Profile policy and authorization

- [x] 1.1 Add failing tests for accepted profile ids, unknown id rejection, and legacy calls without `profile`; verify unknown profiles never start an `AgentLoop`.
- [x] 1.2 Add one profile metadata registry for prompt source, allowed tools, and background policy; verify each built-in profile resolves to one complete policy.
- [x] 1.3 Derive provider-visible tool definitions and actual execution from the parent effective tool set intersected with the profile allowlist; verify research/review cannot write or run commands, research web search still requires parent authorization, and implement cannot exceed parent tools or permissions. Verify parent approval deny/ask decisions cannot be bypassed by delegation.
- [x] 1.4 Replace fixed 16/8 per-response tool-call stops with a shared token and model-round task budget; verify parent and child calls beyond the old limits continue while budget remains, child usage is charged to the parent task, explicit smaller child budgets work, and exhaustion stops before further execution.
- [x] 1.5 Build child AgentLoop from the shared parent execution policy; verify inherited permission tier, approval interceptor/gateway, sandbox, audit, background task context, and context threshold cannot drift or disappear on either synchronous or background delegation.
- [x] 1.6 Store child summary overlays in MemoryJournal and apply the inherited context threshold; verify compaction changes only the child model view, retains raw messages during the delegation, and never injects intermediate child messages into the parent journal.

## 2. Prompt data resources

- [x] 2.1 Add concise English Markdown defaults for research, review, and implement under `crates/dilu/prompts/subagents/`; verify all three are included in the binary resources.
- [x] 2.2 Add `DILU_AGENT_PROMPTS_DIR` resolution; verify absent override files use defaults, valid overrides affect the next delegation, and empty/unreadable/non-UTF-8 overrides return a typed error before child startup.
- [x] 2.3 Inject the role instruction separately from the child task prompt; verify profile instructions are present in the child system context and task content remains intact.

## 3. Delegate integration and documentation

- [x] 3.1 Add the optional `profile` field to `delegate`; verify existing calls preserve their tool schema behavior and explicit profile results include the selected profile id.
- [x] 3.2 Enforce profile background policy; verify research can use the existing background completion path while review and implement requests with `background: true` fail before execution.
- [x] 3.3 Update `docs/tools.md` with profile names, role boundaries, and prompt override behavior; verify `dilu tool-docs check` reports no drift.

## 4. Acceptance

- [x] 4.1 Add scripted end-to-end tests for each profile through the real `AgentLoop` path; verify parent session records contain only the delegate call and final child result.
- [x] 4.2 Run focused profile, audit, and provider-neutral tests; verify no profile behavior depends on a specific provider implementation.
- [x] 4.3 Run `make check` and record the complete result before marking implementation complete.
- [x] 4.4 Complete an independent review of role boundaries, prompt loading, backward compatibility, and the OpenSpec delta; fix all verified findings before archive.
  - 评审结论：P0×1（后台委托审批缝整条丢失 = 审批旁路）、P1×3（空提示词静默裸跑、plugin_manager 绕过角色白名单、角色指令解析晚于预算 fork → 失败路径泄漏父预算）、P2×3，全部修复并有回归测试（`background_delegate_inherits_interceptor_and_blocks_denied_tool`、`broken_profile_prompt_fails_before_budget_fork` 等）。四轮评审达成可判定终止条件后 `make check` exit 0（482 测试、34 规格）。

## Workflow follow-up

- Archive the change after implementation, independent review, and `make check` are complete; sync the delta into `openspec/specs/subagent-delegate/spec.md`.
  - 已执行：主规格已同步（MODIFIED 预算熔断改写 + 7 条 ADDED 需求合入），归档待用户指令（提交属 git 写操作）。
