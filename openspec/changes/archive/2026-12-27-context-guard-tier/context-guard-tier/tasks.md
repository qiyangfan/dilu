# Tasks: context-guard-tier

## 1. 纯函数判定（compression.rs，测试先行）

- [x] 1.1 先红：`guard_decision` 单测——估算超守护线且摘要未折 → Evict（区间对齐工具轮次、排除保护区与最新轮）；估算 ≤ 守护线 → StandDown(BelowGuardLine)；只剩系统提示+保护区+最新轮 → StandDown(NothingEvictable)；移出区间累积到目标线以下即止（`cargo test -p dilu-core guard_decision` 红）
- [x] 1.2 实现 `GuardTierConfig { guard_trigger_ratio: 0.9, guard_target_ratio: 0.8 }`（Default 同构 FoldGateConfig）与 `guard_decision` 纯函数（复用 `snap_range_to_tool_turns` / `protect_recent_turn_boundary` 的轮次定义）；1.1 转绿
- [x] 1.3 配置解析：`DILU_GUARD_TRIGGER_RATIO` / `DILU_GUARD_TARGET_RATIO`（缺省 0.9/0.8；≤0、>1、target ≥ trigger 拒绝启动），`with_guard_tier_config` builder 注入；先红后绿（`cargo test -p dilu config`）

## 2. 守护移出执行（agent.rs，测试先行）

- [x] 2.1 先红：集成测试——闸门挂起（可折叠量不足）且估算超守护线 → 守护覆盖层落盘、视图缩短、原文可 `context_search` 检索；熔断开且超守护线 → 同上；无可移 → `AgentError::ContextOverflow`；`context_token_limit` 未配置 → 守护不运行
- [x] 2.2 实现 `run_guard_evict`：guard_decision → 视图坐标投影折算源坐标（复用既有 view_sources 折算）→ 确定性占位文本（列移出范围 + `context_search` / `context_decompress` 找回方式）→ `append_summary_overlay` 落盘 → 账本记守护事件
- [x] 2.3 `AgentError` 新增 `ContextOverflow` 变体 + 全部 match 点补分支（CLI 用户可见文本英文）；错误信息含估算占用与触发线

## 3. 编排重构（agent.rs compress_view_if_over_limit 拆分）

- [x] 3.1 拆为「fold_candidate 判定 → run_summary_fold（摘要路：熔断器/嵌套摘要/账本搬移）→ run_guard_evict（守护路）」编排，编排体 ≤ 40 行；行为等价（既有自动压缩/熔断/闸门测试全绿）
- [x] 3.2 编排顺序落地：Fold 执行成功则守护路不进；摘要未发生且估算超守护线才进守护路；账本守护事件与摘要事件可区分
- [x] 3.3 status 输出：守护事件进账本摘要（`cargo test -p dilu-core` 覆盖）

## 4. 门禁收尾

- [x] 4.1 `openspec validate --all --strict` 通过
- [x] 4.2 `make check` 全绿（fmt/clippy/test/deny/secrets/doclink/spec-check/ci-lint）
