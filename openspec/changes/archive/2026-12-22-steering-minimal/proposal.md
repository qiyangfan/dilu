# Proposal: steering-minimal

## Why

ROADMAP M0「运行控制面最简形态：硬打断 + 消息排队」仍未完成（ADR-0017 第一批）。
TUI 现在忙时不收第二条指令（interactive-tui 快照明确排除排队/打断），用户既停不了
跑偏的任务，也排不下一条指令——端到端编程任务的「可交互」底线不成立。

## What Changes

- `dilu-core` AgentLoop 增加中断标志（`AtomicBool`）：模型请求前与每次工具执行前检查；
  打断时未执行的待处理工具调用以类型化错误工具结果补齐入会话，再追加一条打断通知
  助手消息并结束回合（返回 `Ok`，内容为打断说明）。
- `dilu` RuntimeBackend / ConversationBackend 增加打断句柄；`respond` 每回合换新标志。
- TUI：Ctrl+I 触发硬打断（busy 时可用，无回合运行时无操作）；忙时提交的指令进入
  显示队列，回合结束后按提交顺序逐条发给后端（不再拒绝第二条）。
- 不做：合适时机插入（缓存边界注入）、btw、回溯、撤回编辑（ADR-0017 第二批，M1）。

## Capabilities

### 修改能力域：agent-runtime

- 硬打断语义（内核保证、自然边界生效、打断事实入原始记录）
- 忙时排队（顺序保持、回合结束逐条投递）

## Impact

- 代码：`crates/dilu-core/src/agent.rs`、`crates/dilu/src/runtime.rs`、`crates/dilu/src/tui.rs`
- 规格：openspec specs/agent-runtime（新 capability 归档时落）
- 不改 provider/协议/会话存储格式；journal 只增不改（append-only 保持）

## Non-goals

- 时机插入与缓存边界优化（M1）
- btw / 回溯 / 撤回编辑（M1/M2）
- 中断点细粒度到工具执行内部（工具自身有超时与转后台语义，足矣）
