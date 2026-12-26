# Proposal: auto-compression-economics

## Why

首轮无损 vs 摘要基准（docs/benchmarks/2026-12-25-lossless-vs-compress-first-round.md）暴露：60k 翻页场景下自动摘要通道 18 次折叠累计消耗约 19 万输入 token，总成本反超无损路线——当前自动压缩「超限即压、一次压一点」，没有经济学约束。四个已验证参考系（DCP、billion-context、Context Mode、magpie/bili 缓存账本）提供了成熟机制，本 change 把它们落到 ADR-0007 的五层管道骨架上，让每次折叠都「净赚才做」。同批修复自动压缩路径的一个已证实缺陷（视图/全量下标错位）与配套字节纪律（请求体键序确定性显式化）。

## What Changes

- **经济闸门调度器**（新增）：自动压缩触发从「超过显式阈值」改为「超过有效窗口（宣传窗口 × `effective_window_ratio`，默认 0.6）且净收益 > 0 且可折叠量 ≥ `min_fold_tokens`（默认 50000）」；不满足则挂起，合并到下一个折叠时机一次执行；折叠后设死区（回水位 = 触发线），防抖动。
- **缓存账本与漏损归因**（新增）：会话内记录每次请求的输入/命中/输出与折叠账目（每笔折叠的成本、节省、回本判定），`ContextStatusTool` 输出账本摘要；命中率 SLO ≥ 90%（验收口径，非硬门禁）。
- **无损可检索索引**（新增）：溢出落盘与折叠摘要的原文可经本地全文检索索引查询；`ContextSearchTool` 从「线性扫视图」升级为「索引优先、线性兜底」。
- **折叠摘要保留清单与嵌套**（修改 L4）：摘要 MUST 原样保留路径带行号/签名/错误原文/数值口径/用户目标硬约束；新折叠范围包含旧覆盖层时旧摘要要点并入新摘要；子代理结果与技能内容强制保留进摘要；最近 `protect_recent_turns`（默认 2）个工具轮不折叠。
- **执行器缓存账**（修改 L5）：provider 执行器只在含缓存重付在内的净收益为正时选用，否则本地确定性抽取（加在既有「可插拔 + 回退 + 3 次熔断」之上，不改熔断语义）。
- **请求体字节纪律**（修改 model-providers）：workspace 显式声明 `serde_json` features = ["preserve_order"]，请求体键序确定性从「碰巧成立」变为显式契约。
- **缺陷修复**（已证实）：`agent.rs` `compress_view_if_over_limit` 以视图下标索引全量 `message_ids`，已有覆盖层生效时端点 id 错位——先红后绿修复。
- **BREAKING**：无（全部为新增机制与内部行为修正，对外契约不变）。

## Capabilities

### New Capabilities

（无——全部行为落在 `context-compression` 与 `model-providers` 既有能力边界内，不另立车道。）

### Modified Capabilities

- `context-compression`：新增经济闸门、账本、检索索引、保留清单、执行器缓存账五组需求；自动压缩触发阈值语义细化（显式阈值与有效窗口双线并存，显式阈值语义不变）。
- `model-providers`：新增请求体序列化确定性需求（键序稳定契约）。

## Impact

- 代码：`crates/dilu-core/src/agent.rs`（下标缺陷修复 + 闸门挂载点）、`crates/dilu-core/src/compression.rs`（闸门/账本/保留清单）、`crates/dilu-core/src/tools/context.rs`（status 账本输出、search 索引化）、`crates/dilu/src/session_journal.rs`（索引持久化面）、`Cargo.toml`（serde_json 特性显式化）。
- ADR：遵循 ADR-0007（五层管道、无损优先、覆盖层非破坏）；不推翻任何既有 ADR。
- 不做（Non-goals）：message 级逐条压缩（DCP 自标实验性）；中间代理拦截（ADR-0007 已否决）；KV 层压缩（ADR-0008 已否决）；ctx_ 路由插件形态（可绕过，ADR-0007:23 维持不收）；每轮实时去重（每轮打翻缓存，去重只绑折叠时机）。
