# Design: context-guard-tier

## 位置：管道终点，不是平行机制

ADR-0007 五层管道（落盘 → 清理 → microcompact → 非破坏折叠 → 兜底摘要）之外，此前不存在第 6 个机制。守护层不另起炉灶：它的产出就是一张覆盖层（`SummaryOverlay`），只是摘要文本不是模型生成的，而是本地确定性生成的占位说明。由此免费获得：

- 审计留痕：占位覆盖层走 `journal.append_summary_overlay` 落盘，符合「model-visible means logged」（DeepSeek 调研铁律）；claude-code CHANGELOG #4883 证明「塞了东西不告知」是缺陷温床。
- 坐标投影：`view_sources` 自动携带源区间映射，落盘端点解析复用既有投影折算路。
- 配对校验：`apply_summary_overlays_with_projection` 的端点吸附与悬空检测照常生效。
- 检索还原：占位文本指明 `context_search` / `context_decompress` 用法，与四工具的既有语义闭环。

## 判定：guard_decision 纯函数

与 `fold_decision` 同风格同位置（compression.rs），签名：

```rust
pub enum GuardDecision {
    /// 移出 [start_index, end_index]（视图坐标，已对齐完整工具轮次）
    Evict { start_index: usize, end_index: usize },
    /// 无需守护（估算 ≤ 触发线）或无法腾挪（ NothingEvictable）
    StandDown { reason: GuardStandDownReason },
}

pub enum GuardStandDownReason {
    /// 估算占用未超守护触发线
    BelowGuardLine,
    /// 只剩系统提示 + 保护区 + 最新轮，移不出足够空间
    NothingEvictable,
}

pub fn guard_decision(
    view: &[Message],
    guard_trigger_limit: u32,   // context_token_limit × guard_trigger_ratio
    guard_target_limit: u32,    // context_token_limit × guard_target_ratio
    config: &GuardTierConfig,
) -> GuardDecision;
```

算法：估算超触发线时，从最老端起累积完整工具轮次（复用 `snap_range_to_tool_turns` 的轮次定义），直到累计移出量使剩余估算 ≤ 目标线；尾端排除最新一条与 `protect_recent_turns` 保护区（与 fold_decision 同一保护语义）。剩余 ≤ 触发线但 > 目标线时也移（尽力降回死区），无法降到触发线下且无可移时报 `NothingEvictable`。

## 关键决策与理由

**D1 守护线缺省 0.9、目标线 0.8**：摘要折叠路在 0.6 有效窗口先行，守护线 0.9 只在折叠路失效（挂起/熔断/无执行器）时才实际触发，二者相隔足够远；0.8 目标线留下 10% 死区，防止「移一轮 → 下轮又超 → 又移」的逐轮蚕食。字节上界估算天然偏保守（UTF-8 字节 ÷ 3 加常数的上界口径），真实占用率更低，安全余量充足。

**D2 覆盖层留痕而非内存态**：曾考虑「只改本轮请求的内存视图，不落盘」（pi/codex 的机械截断即如此）。否决理由：① 会话记录与模型视图不一致，事后审计无法知道模型看过什么（违反宪法 Article 8 诚实原则与 Article 4 可回放性）；② 下一轮重新应用覆盖层时同样区间要重新判定，无谓重复；③ 落盘后 `context_decompress` 天然可还原，内存态还得另建还原缝。

**D3 移出粒度 = 完整工具轮次**：与 fold_decision 的吸附语义完全一致（`snap_range_to_tool_turns`），不存在「为了能移出更多而拆散配对」的选项——配对破坏是 DeepSeek 400 的直接原因（benchmarks 2026-12-25 全 ❌ 的根因）。

**D4 NothingEvictable 显式报错**：新增 `AgentError::ContextOverflow`。codex（压缩失败 → turn error 终止）与 pi（compact-and-retry 一次后停机）共同哲学：把注定失败的请求发出去，不如本地明确失败。错误信息含估算值、触发线、可移区间耗尽的说明，用户看到后自然缩短输入或开新会话。

**D5 摘要路优先，守护路只补位**：编排顺序固定为「fold_decision 先判 → Fold 则摘要折叠 → 摘要未发生（Defer/熔断/无执行器/覆盖层应用失败）且估算超守护线 → guard_decision → Evict 则确定性占位覆盖层落盘」。守护层永不与摘要层同一轮次竞争：正常路径守护线根本到不了。

**D6 熔断语义修订而非推翻**：原条款「熔断并返回原始上下文」在「原始上下文本身已超硬窗口」时逻辑不完备（发出去就是 400）。修订为三态：窗口内原样返回（不变）→ 越守护线守护接管 → 无可移报错。熔断器本身（3 次计数、不再调执行器）语义不变。

## 编排重构

`compress_view_if_over_limit` 拆为：

- `fold_candidate(...)` → `FoldDecision`（既有纯函数，不动）
- `run_summary_fold(...)` → `Option<SummaryOverlay>`（摘要路：熔断器、嵌套摘要、账本记账，原逻辑搬移）
- `run_guard_evict(...)` → `Result<Vec<Message>, AgentError>`（守护路：guard_decision、占位覆盖层、账本记账）
- 编排体留在 `compress_view_if_over_limit`，预期缩到 40 行以内

`AgentError` 增加变体后，所有 `match` 点（主循环收尾、CLI 错误输出）补分支：守护超限按用户可见错误文本英文输出（"Context exceeds the hard window limit even after guard eviction; start a new session or shorten the input."），不改退出码语义。

## 配置面（配置驱动立场）

`GuardTierConfig { guard_trigger_ratio: 0.9, guard_target_ratio: 0.8 }`，env `DILU_GUARD_TRIGGER_RATIO` / `DILU_GUARD_TARGET_RATIO`，非法值（≤0、>1、target ≥ trigger）拒绝启动——与 FoldGateConfig 的解析层拒绝同构。未配置 `context_token_limit` 时守护层整体不运行（无窗口即无上限语义，不猜）。

## 被否决备选

- **内存态截断不落盘**（见 D2，否决）。
- **直接复用摘要执行器做守护摘要**：守护层触发时熔断器多半已开（执行器连续失败才会走到这），依赖它会撞同一堵墙；本地确定性占位不依赖任何外部能力，永远可用。
- **按 user 轮移出**：单 user 轮的长工具循环下整个循环是一轮，粒度太粗；工具轮次粒度与既有吸附函数完全同构。
- **守护层做在 provider 层**（请求发出前最后拦截）：越层触发会话写操作违反分层；agent 层持有 journal 与覆盖层设施，是唯一正确的位置。

## 翻转条件

- 厂商普遍提供 KV 级/服务端压缩接口且能力对等可验证时，守护移出可由服务端机制替代（ADR-0025 记翻转触发）。
- 真实 usage 口径（usage 回填账本）落地后，若实测显示 0.9/0.8 过于保守（频繁守护触发但摘要路本可承接），触发线下调至 0.85 并复核。
