# 设计：审批引擎（approval-engine）

## D1 插入点：hook veto 之后、档位判定之前

`agent.rs` 工具调用路径：budget → PreToolUse 事件 → hook veto → **[新] approval 拦截** → execute_tool
（内部档位判定）。选拦截器而不是改 `ApplicationAuthorizer`，原因：

- 档位判定是纯函数、被 ToolContext 全线复用（delegate/code mode/MCP 同缝）；往里塞交互状态会把纯判定
  污染成有副作用的对象，且 code mode 门面走同一授权缝会意外继承交互行为。
- 拦截器只看「即将执行什么」，能 deny、能转询问；被档位拒绝的动作它无权放行——天然满足「只收紧」。

拦截器产出三种结局：`Allow`（直接放行）、`Deny(reason)`、`Ask`（走 gateway 问用户）。

## D2 顺序与 fail closed

```
hook veto（deny 即拦）
  → interceptor.decide(action)
      → 缓存命中 approve → Allow（审计 source=approval_cache）
      → AI 代审建议（仅当 mode=ai_review/always_ask 且动作是执行类且当档会放行）
          → 建议 deny → Ask（文案带裁判理由）
          → 建议 allow → Ask（降噪文案：裁判认为可放行）
      → Ask → gateway.prompt(timeout=120s)
          → 批准 → 写缓存（执行类）→ Allow（审计 source=user_prompt）
          → 拒绝 / 超时 → Deny（审计 source=user_prompt, decision=denied）
          → gateway 缺失 / 拦截器硬 deny → Deny（审计 source=approval_interceptor, decision=denied；
            档位层已记 allowed，此处补记才能账实一致）
```

- gateway 缺失（无 TTY、测试环境）= 直接 deny：fail closed。
- 超时 deny：默认 120 秒，`DILU_APPROVAL_TIMEOUT_SECS` 可调，上限 3600。
- AI 代审的 Provider 调用失败（网络/凭据/限流）= 视为「建议不可用」，仍走 Ask；不因裁判挂了而放行。

## D3 授权缓存键与覆盖

- 键 = `(action_kind, target_digest前16位)`；workspace 隔离由「每 workspace 一个实例 + 各自缓存文件
  `<workspace>/.dilu/approvals.json`」承担（实现即如此），键内不重复编路径——同宿主内不同 workspace
  的实例不共享内存表，也不共享文件，语义与三元组键等效。若未来共享代跨 workspace 复用，必须先把
  workspace 路径编进键（翻转条件）。
- 命令类用 argv 首段（program 名 +
  子命令摘要）而不是整条命令：`cargo test` 批准后 `cargo test` 再来不问；`cargo test && curl …` 因含
  管道/链式记为复合摘要、不命中简单前缀。
- 文件 `<workspace>/.dilu/approvals.json`：`{"version":1,"entries":[{"key":"…","tier":"command_execution","approved_at":"…"}]}`。
- 覆盖语义：写档（WorkspaceWrite）批准记 `tier=workspace_write`，命中条件=请求动作档 ≤ 记录档
  （rank 比较，复用 `PermissionTier::rank`）。执行档批准覆盖读/写；读档批准不放行写/执行。
- 损坏即失效：JSON 解析失败/版本不识别 → 忽略全部缓存并审计 `approval_cache` denied（fail closed）。
- 插件停用（plugin-manager 遮蔽集变化）→ 进程内缓存表清空；持久文件保留（重新启用后需重新批准——
  ADR-0016 决策 7 硬约束①「授权缓存随插件卸载失效」按进程内语义落地）。

## D4 AI 代审（裁判模型）

- `AiReviewer` 组装：`DILU_REVIEW_PROVIDER`/`DILU_REVIEW_MODEL` 缺省时跟随主 provider/model；
  调 `Provider::complete`，prompt 只含动作类型+目标摘要（**不含命令原文、不含文件内容**——裁判面最小化，
  注入面最小化），要求返回 JSON `{"verdict":"allow"|"deny","reason":"…"}`；解析失败按 deny 建议（Ask 兜底）。
- 裁判建议**永不**直接产生 Allow——最终要么缓存/用户批准，要么档位放行。这保证裁判被提示注入时的最坏
  结果是「多问一次用户」。
- 复用 secret-path-hygiene 的环境减法与 egress 域名策略；无凭据时 AiReviewer 不组装（mode 降级为
  always_ask 语义并审计）。

## D5 被否决的备选

- **否决：把审批做进 `ToolAuthorizer::authorize`**——污染纯判定、code mode/MCP 同缝意外继承交互、
  无法满足「扩展只收紧」（authorizer 能 allow 一切）。翻转条件：若 code mode 门面需要复用询问流且
  拦截器位置造成重复实现，再评估统一判定点。
- **否决：缓存记整条命令原文**——审计与缓存都不落命令原文（audit-event-stream 已定口径）；用摘要键
  既有安全余量又能跨会话复用。翻转条件：用户明确要求精确匹配整条命令。
- **否决：裁判模型直接放行（降打扰优先）**——违反技术附录「分类器必须叠在沙箱上、不能替代边界」；
  注入场景下等于把安全决策交给可能被攻击的模型。

## D6 测试先行红清单（安全域）

1. 拦截器 deny 执行类动作（当档会放行时仍被拦）——先红（现无拦截缝）后绿。
2. gateway 缺失时 Ask 结局为 deny（fail closed）。
3. 缓存损坏文件 → 全部动作重新询问/拒绝，不放行。
4. 读档批准不放行写档动作（rank 覆盖单向）。
5. 裁判建议 deny 时最终不放行（Ask 兜底）。
6. 插件停用 → 进程内缓存失效。
