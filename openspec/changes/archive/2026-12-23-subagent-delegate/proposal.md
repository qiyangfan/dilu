# Proposal: subagent-delegate

## Why

ROADMAP M1「子代理（委托深度封顶、权限只减不增、预算熔断）」与「子代理后台化 +
完成回调」。宪法 Article 6 红线直通实现要求：自主任务带 token/轮次预算；子代理委托
深度封顶（默认两层）；权限只减不增，强制继承父会话。当前工具面没有委托能力，长检索
类任务只能在前台 turn 内串行完成。

## What Changes

- 新增 `dilu-core/src/tools/delegate.rs`：`DelegateTool`（工具名 `delegate`）与
  `SubagentRunner`。工具入参 `prompt` + 可选 `permission_tier`（只能比父会话更严）。
- `ToolAction::Delegate { prompt, tier }` → `AccessClass::Execute`；执行档才可委托。
- 红线三项：
  - 深度封顶：委托链最多两次委托（父会话 = 第 0 层，子代理 = 第 1 层，
    孙代理 = 第 2 层，`MAX_DELEGATION_DEPTH = 2`，第 3 层禁止）。
    实现为 `ToolContext` 携带委托深度（`AgentLoop::execute_tool` 逐层传播），
    子代理上下文深度 +1，达上限即拒。
  - 权限只减不增：子代理档位必须 ⊆ 父会话档位（ReadOnly ⊂ WorkspaceWrite ⊂
    CommandExecution 单调序），请求更宽档位按继承档执行并注记。
  - 预算熔断：子代理最多 8 次工具调用 / 单次回复，超限即终止并返回已得摘要
    （与 MAX_TOOL_CALLS_PER_TURN 同型的独立上限，防委托逃逸）。
- 子代理内嵌一个受限 `AgentLoop`：同一 provider/registry，独立 journal（内存），
  完成后只把最终文本与工具调用计数返回父会话（任务级 IO 纪律：不复制中间 payload）。
- 后台化 + 完成回调（ADR-0018 M1 条目）：`background: true` 入参把子代理转入
  独立线程执行（不继承父 `InterruptFlag`，硬打断不影响）；完成事件记录任务 id、
  状态与结果摘要，暂存于 delegate 工具的完成事件槽（`take_completed_events`），
  宿主取走后在下一回合注入主对话（排队可见、不抢占当前生成）。统一事件总线与
  bash 后台进程表合流不在本 change 范围（M3 候选）。
- 非目标（Non-goals）：不做子代理流式实时监管面板（M3 候选）；不做跨进程子代理；
  不做子代理独立会话持久化（内存 journal 即弃，防会话树膨胀）。

## Impact

- Affected specs: subagent-delegate（新能力域）
- affected code: dilu-core（tools.rs 新 ToolAction + delegate.rs 新模块 + permissions.rs
  一行映射 + agent.rs 子代理受限构造）、dilu（registry 注册）
- 测试先行域：权限判定（继承/只减/深度/预算四类拒绝路径全部先红后绿）。
