# Tasks

## 1. dilu-core 判定面（测试先行域，先红后绿）

- [x] 1.1 红：`ToolAction::Delegate` 不存在，permissions 矩阵编译失败。
      （红记录：`error[E0560]`/`E0063` Delegate 字段缺失、permissions match 非穷尽。）
- [x] 1.2 `ToolAction::Delegate { prompt, tier, background }` + `AccessClass::Execute`
      映射 + 矩阵第 8 列（只读/写档拒、执行档放行）；绿记录。
      （绿：permission_tiers_match_the_read_write_execute_matrix 8 列过。）
- [x] 1.3 `ToolContext.delegation_depth` + 深度封顶判定（≥2 拒）+ 单测；绿记录。
      （`MAX_DELEGATION_DEPTH = 2`、`delegation_depth()`/`delegation_depth_exhausted()`，
      builder 带 `with_delegation_depth`；委托注记 `push/take_delegation_notes`。）
- [x] 1.4 档位单调序与「宽档压回继承档」判定 + 单测；绿记录。
      （`PermissionTier::rank()` + `resolve_delegation_tier(inherited, requested)`：
      请求更严生效、更宽或缺失压回继承档；同级请求不算压回。绿：集成矩阵第 8 列
      + delegation_tier_never_escalates 6 用例过。）

## 2. dilu-core 执行面

- [x] 2.1 `delegate.rs`：`SubagentRunner`（受限 AgentLoop 组装：内存 journal、
      8 次上限、深度 +1、档位继承）+ `DelegateTool` 同步路径 + 单测；绿记录。
      （`SUBAGENT_TOOL_CALL_LIMIT = 8`；`MemoryJournal` 不落盘；深度封顶先于执行；
      宽档压回继承档 + 注记。绿：missing_provider_fails_typed_not_panic、
      depth_cap_rejects_further_delegation、delegate_tool_projects_provider_failure_with_notes、
      invalid_tier_string_is_rejected_before_execution 5/5。）
- [x] 2.2 后台路径：线程 + mpsc 回执进 `BackgroundTaskTable` 事件槽 +
      `BackgroundTaskCompleted` 事件 + 打断隔离单测；绿记录。
      （起点简化：完成事件先落 `DelegateTool.completed_events` 槽，
      `take_completed_events()` 供宿主注入下轮 respond；mpsc sender 可选接事件泵。
      绿：background_start_returns_immediately_and_records_event——started 即回、
      provider 缺失线程落地后事件槽记 failed、不阻塞不 panic。）
- [x] 2.3 端到端：mock provider 父会话委托 → 子代理用工具 → 摘要回父会话树；
      `cargo test -p dilu-core --locked`、clippy、fmt 全绿。
      （绿：end_to_end_delegate_round_trip_returns_subagent_summary——父 respond →
      delegate → 子 AgentLoop 调 probe_tool → "sub done" 摘要落父 journal Tool 消息
      → 父最终 "parent done"；97 unit + 3 integration 全过，clippy -D warnings 绿。）

## 3. 接线与收尾

- [x] 3.1 dilu registry 注册 `delegate` 工具（执行档可见）；集成测试过。
      （build_registry 带 workspace 参数构造 SubagentRunner；RuntimeBackend registry
      Arc 化后 attach runner（tools.rs `Tool::as_delegate_tool` 下转型钩子，默认 None
      不影响其他工具）；集成测试 backend_delegates_in_execute_tier_and_lands_summary 过：
      会话树 5 条、子中间消息不入树。41 unit + 97 core 绿。）
- [x] 3.2 workspace 全量测试 + clippy + fmt + `openspec validate --all --strict`。
      （绿：workspace 192 passed / 3 ignored / 0 failed；clippy -D warnings 全绿；
      fmt 绿；openspec validate --all --strict 12 passed / 0 failed。）
- [x] 3.3 独立评审（Article 6 三红线逐条 + 打断隔离 + IO 纪律）。
      （评审结论：核实 6 项过；P1 深度未随 ToolContext 传播已修——
      execute_tool builder 补 `with_delegation_depth(self.delegation_depth)`，
      新增真实链路回归 subagent_inner_delegate_via_agent_loop_is_rejected
      （6 次模型请求计数断言，未传播时会 7 次）；P2 已随修：spec/proposal
      改「最多两次委托（深度 0/1/2）」口径、proposal 事件槽如实披露、
      失败路径注记并入错误文本（ToolError.detail 字段）对模型可见、
      后台计时测试改轮询。修复后 workspace 194 passed / 3 ignored / 0 failed，
      clippy + fmt 绿。）
- [x] 3.4 归档本 change，ROADMAP M1 两条子代理条目勾稽回写。
      （归档 2026-12-23；ROADMAP M1「子代理」「子代理后台化 + 完成回调」两条已勾并
      注明交付形态。spec delta 已 sync 进 openspec/specs/subagent-delegate/。）
