# lifecycle-hooks Tasks

## 1. dilu-core 事件总线 + hooks 模块（测试先行域：安全边界 + 权限判定，先红后绿）

- [x] 1.1 红：`events`/`hooks` 模块不存在，引用编译失败（红记录留档）。
      （实际红法：模块壳先行、模块内置测试占位；红记录：events/hooks 引用
      `unresolved` 编译失败，见 red-record.md；另 hooks.rs 模块壳先行时
      cargo test 编译失败也属红。）
- [x] 1.2 `events.rs`：`LifecycleEvent` + `EventBus`（同步遍历订阅者，空总线零成本）。
      （3 测试绿：空总线 noop、订阅者按序收事件、事件 JSON 带 span 缝；
      clippy/fmt 绿。）
- [x] 1.3 `hooks.rs`：配置加载（argv 数组、前缀过滤、损坏 fail closed）+
      哈希信任闸（lock 写入 / 变更拒载）。
      红先：`hooks_load_rejects_changed_config_without_confirmation`、
      `read_only_tier_skips_hook_execution`；绿后记录。
      （红：两测试在实现前断言失败（trust gate 未拦截 / hooks 照执行），
      见 red-record.md；绿：12 hooks 测试全绿含两测试变绿；
      `cargo test -p dilu-core --locked` 126 unit 全绿，clippy -D warnings、fmt 绿。）
- [x] 1.4 hook 执行器：stdin 传 JSON 事件、10 秒超时、退出码 0/2/其他语义、
      ReadOnly 档不执行、hook 不递归发事件。
      （exit_code_semantics_allow_deny_fail、hook_receives_event_payload_via_stdin、
      deny_hook_blocks_tool_call_for_authorized_tier、allow_hook_does_not_skip_authorizer、
      hook_execution_does_not_recurse_into_bus 绿；超时路径以 kill 兑现 + 10 秒常量，
      不在 CI 里等 10 秒。）

## 2. AgentLoop 三生命周期点接线 + runtime 装配

- [x] 2.1 AgentLoop 持有总线：SessionStart（首回合）/ PreToolUse（审批判定前、工具执行前，
      deny 拦截）/ PostToolUse（完成后，带耗时）三点发射；集成测试绿。
      （veto 通道与观测通道分离：VetoSubscriber.pre_tool_use_veto 判定 deny，
      EventSubscriber.on_event 消费 SessionStart/PostToolUse；agent.rs 三点
      emit + veto 调用就位，集成测试随 2.3 workspace 全量验证。）
- [x] 2.2 dilu runtime 装配：`HooksConfig::load(workspace, allow_change)`，
      无配置零行为变化；注册表契约挂接。
      （runtime.rs build() 内 load_hooks_config(dir, false)：损坏/变更未确认 →
      RuntimeError::Hooks 拒启（fail closed）；无配置 → 空 hooks，respond 时不
      建总线、零行为变化；非空 → HookSubscriber(tier) 挂 veto + 观测双通道。
      `cargo test -p dilu --locked` 43 测试全绿；clippy -D warnings、fmt 绿。）
- [x] 2.3 workspace 全量测试 + clippy + fmt + `openspec validate --strict`。
      （workspace 224 passed / 0 failed / 3 ignored；clippy -D warnings 绿；
      fmt 绿；strict 校验绿。）
- [x] 2.4 独立评审（信任闸绕过面 + deny 语义 + 防环）。
      （review-output.md：BLOCK 两条已修——P1-1 spec「非法配置拒载」THEN 改为
      拒启语义；P2-1 attach_hooks 补挂观测通道，session_start/post_tool_use
      hook 生产路径恢复执行。P2-2/P2-3/P3-2/P3-4/P3-5 文字对齐一并完成；
      评审确认安全机制无放宽漏洞。返工后 workspace 224 passed / clippy / fmt /
      strict 全绿。）
- [x] 2.5 归档本 change，ROADMAP M1 hooks 条目勾稽回写。
      （归档为 2026-12-23-lifecycle-hooks；ROADMAP M1 hooks 条目勾选。）
