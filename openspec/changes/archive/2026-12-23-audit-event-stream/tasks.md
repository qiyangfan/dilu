# 任务：审计决策事件流

- [x] 1. 事件扩展（红）：EventKind 增 AuthorizationDecision / BackgroundTaskStarted /
  BackgroundTaskExited / ProviderCompleted 四变体 + 构造函数 + JSON 视图 + digest 缝；
  测试先红（变体不存在编译失败）后绿
- [x] 2. 决策 emit 点：ToolContextBuilder::with_event_bus 注入缝；
  run_authorized / read_authorized 判定后发射决策事件（来源 application_tier）；
  agent.rs PreToolUse veto 点发射 hook_veto denied；测试覆盖三决策 × 来源
- [x] 3. 后台任务生命周期：BackgroundTaskTable::with_event_sink 回调缝；
  insert 发 started（命令 digest）、收割观测到退出发 exited（退出码）；
  runtime 组装段接线 sink → 总线
- [x] 4. provider 完成点：agent 回合循环 provider.complete 返回后发射
  ProviderCompleted（模型 / 耗时 / 输出规模摘要）
- [x] 5. 审计订阅者 dilu-core/src/audit.rs：默认启用、enabled 值域锁 true、
  export 值域锁 none、序号单调、fail-open 写入、创建失败显式告警；
  runtime 组装段挂载（审计订阅者永远挂，不受 trace 开关影响）
- [x] 6. 端到端集成测试：只读会话跑一条被拒命令 → 审计文件含 application_tier
  denied 行；hook veto → hook_veto 行；后台任务 started/exited 两行；
  全程无命令原文（dilu lib `audit_stream_on_by_default...` 真回合全绿；denied/hook_veto
  分支在 dilu-core run_authorized 决策与 veto 测试覆盖）
- [x] 7. 独立评审（fresh reviewer）：对照 spec 五个 Requirement 逐条核对；
  宪法 Article 8 遥测红线复查（无外发路径）——评审结论 BLOCK（2×P0/3×P1/7×P2），
  全文存 subagent-artifacts/outputs/audit-review.md，问题已全部修复（见 8）
- [x] 8. 修复评审问题；strict 校验 OpenSpec、归档本 change、ROADMAP M2 审计流勾稽回写
  ——修复清单：P0-1 started 事件补命令摘要（background_task 构造器加参，测试断言
  digest）；P0-2 子代理审计继承（delegate 同步/后台线程两路传总线，新增行为测试
  subagent_tool_decision_lands_in_inherited_audit_stream 证明子代理决策落同一账本）；
  P1-3 hook_veto 落审计测试；P1-4 denied 决策字段断言；P1-5 spec 补「模型回合
  完成事件」Requirement；P2：目标一律 digest-only（spec/design/注释三处收紧）、
  emit_decision 死语句删、幽灵 inode 平台行为 spec 备忘、list 收割与 status 同
  边沿发 exited、D4 措辞如实改（sink 是组装缝非第二套分发）、hooks 隐含订阅面
  design 备忘；clippy -D warnings 0 错，全 workspace 测试全绿
