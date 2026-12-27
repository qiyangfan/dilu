# Proposal: context-guard-tier

## Why

用户验收判尺是「上下文占用永不到 100%」。现有五层压缩管道的触发线在有效窗口（阈值 × 0.6），但存在三个可冲破硬上限的口子：

1. 经济闸门挂起时（可折叠量不足 / 净收益不成立 / 保护区吞掉候选），`compress_view_if_over_limit` 原样放行视图，单条超大消息落保护区或最新轮时占用一路上涨；
2. 摘要执行器连续 3 次失败熔断后，自动折叠整体停摆并原样返回视图（spec 现行条款只说「返回原始上下文」），视图继续增长直到被厂商 400 拒收；
3. 折叠成功但单轮增量巨大时，下一次触发前的视图可能瞬时越过真实上限。

外部证据（调研报告，2026-12-27）：codex 到限压缩失败即终止回合不静默发送；opencode 有 overflow 降级链但最终形态破坏工具配对结构；claude-code 历史上「塞摘要不告知」与「反复压缩失败后 Prompt is too long」是长期缺陷源（CHANGELOG #4883/#2250）。行业共识：没有一家静默硬删，末路只有三种诚实形态——摘要降级、明示占位、报错终止。

## What Changes

- **守护层（新增，管道终点）**：估算占用超过守护触发线（`context_token_limit × guard_trigger_ratio`，缺省 0.9）且摘要折叠路未执行（闸门挂起 / 熔断开 / 无注册执行器）时，从最老完整工具轮次起把轮次移出模型视图——原始记录不动（宪法 Article 4），以本地确定性生成的占位说明覆盖层留痕（写进会话记录，model-visible means logged），文本指明用 `context_search` 检索原文、`context_decompress` 还原进视图。移出目标线 `guard_target_ratio`（缺省 0.8），与触发线之间形成死区防抖。
- **极端兜底显式报错（新增）**：移到无可移（只剩系统提示、保护区与最新轮）仍超触发线时，本轮以类型化错误终止，不发送注定被拒收的请求。
- **熔断条款修订（修改）**：熔断后「返回原始上下文」细化为——视图仍在硬窗口内则原样返回（既有行为不变）；越过守护触发线则守护层接管；守护层也无法腾挪时报错终止，不再静默发送超窗请求。
- **编排重构**：`compress_view_if_over_limit` 现为一个函数塞下闸门判定、熔断、账本、落盘四件事（约 130 行），拆为「估算 → 摘要折叠路 → 守护移出路」的编排；判定逻辑下沉 compression.rs 纯函数 `guard_decision`（与 `fold_decision` 同风格同位置），agent.rs 只留薄编排。
- **可观测（新增）**：守护层移出事件入折叠账本（`ContextStatusTool` 可见），标注为守护路径。
- **BREAKING**：无对外契约变化；`AgentError` 新增类型化变体属 Rust 内部枚举扩展。

## Capabilities

### New Capabilities

（无——守护层是 ADR-0007 五层管道的终点延伸，落在 `context-compression` 既有能力边界内。）

### Modified Capabilities

- `context-compression`：新增守护层需求组（触发线、移出语义、留痕、显式报错、配置）；修订「熔断返回原始上下文」条款（MODIFIED，保留全部 Scenario 名）。

## Impact

- 代码：`crates/dilu-core/src/compression.rs`（`guard_decision` + `GuardTierConfig`）、`crates/dilu-core/src/agent.rs`（编排重构 + AgentError 变体）、`crates/dilu-core/src/tools/context.rs`（账本守护事件 + status 输出）、`crates/dilu/src/config.rs`（`DILU_GUARD_TRIGGER_RATIO` / `DILU_GUARD_TARGET_RATIO`，非法值拒绝启动）。
- ADR：新增 ADR-0025（守护层设计决策）；遵循 ADR-0007，不推翻任何既有 ADR。
- 受影响 spec：`openspec/specs/context-compression/spec.md` 的「Fallback summary restores working context and stops after repeated failure」（MODIFIED）。

## Non-goals（不做清单）

- 不做请求级机械截断（按字符砍消息尾部）：破坏配对与诚实留痕，opencode 降级链已证其形态代价。
- 不做 opencode 式整段历史扁平化为单条 user 文本：一次性补丁破坏后续所有轮次的结构可读性，且与覆盖层坐标系冲突。
- 不做未配置 `context_token_limit` 时的猜测兜底（不引入 pi 的 UNKNOWN_WINDOW=200_000 缺省）：窗口未知时守护层不运行，显式配置是责任边界。
- 不做服务端压缩接口对接（技术附录-压缩 §二的远期项，触发条件见 ADR-0025 翻转条件）。
- 不动经济闸门与显式阈值路径的既有语义。
