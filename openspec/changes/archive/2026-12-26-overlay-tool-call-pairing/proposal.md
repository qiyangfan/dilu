# 提案：压缩视图保持工具调用配对完整（修悬空 tool_calls）

## Why

2026-12-25 首轮长上下文对照中 auto_compress 组 10k/60k 两档全部 HTTP 400：上下文压缩触发后，
压缩视图保留了 assistant 的 tool_calls 消息但丢掉配对的 tool 结果（悬空 tool_calls），
DeepSeek 服务端校验消息序列直接拒绝。机制已实锤
（docs/benchmarks/2026-12-25-lossless-vs-compress-first-round.md §发现的缺陷）：

- `apply_summary_overlays`（crates/dilu-core/src/compression.rs:129-191）按区间替换消息，
  区间边界完全不感知 tool_calls↔tool 配对；
- 自动压缩区间按纯位置选取（crates/dilu-core/src/agent.rs:773-782，跳过系统提示、
  到「最新一条之前」），agent 主循环在工具轮之间触发压缩时，边界切在配对中间是常态而非边缘；
- 模型自管路 `context_compress`（crates/dilu-core/src/tools/context.rs:228-298）
  只校验 end≥start，同样不感知配对。

该缺陷阻塞压缩路线成本评测（评估口径判尺「无损组与有损组正确率一致」的直接反例），
也使真实长会话在压缩触发后不可用。受影响 ADR：ADR-0007（上下文压缩五层渐进管道）——
overlay 机制本身不动，本 change 只修区间选取与应用语义。

## What Changes

- 摘要覆盖层的选取与应用保持工具调用配对完整：覆盖范围对齐到完整工具轮次
  （assistant 的 tool_calls 与响应它的 tool 结果要么同在覆盖范围内、要么同在视图中），
  「配对被拆到视图边界两侧」的状态不再可能出现。
- 对齐方向固定：区间起点吸附回所切轮次的轮首（旧历史多压一点），区间终点回退到所切
  轮次之前（最新工具轮保持原样，同时规避「视图以 System 摘要收尾」的序列风险）。
- 协议校验兜底（fail closed）：覆盖层应用后的模型视图若出现「原始记录中本不存在」的
  配对破坏，返回类型化错误、不落盘不应用；原始记录自身已有的悬空序列原样透传
  （不比现状更差，会话仍可打开）。
- 旧会话兼容（宪法 Article 4）：已落盘的拆对 overlay 记录保留不删，读取时按对齐语义
  修正生效范围（磁盘端点不变）；无法应用的 overlay 记录在回放时跳过、不阻断会话打开。
- `context_compress` 工具：选区切在工具轮中间时静默对齐并如实回报实际覆盖数；
  对齐后仍与既有 overlay 冲突（相邻 overlay 共切同一轮）时回类型化 InvalidInput。

### Non-goals

- 不改 overlay 存储格式与磁盘端点（ADR-0007 非破坏 overlay 原样保留；对齐只发生在
  读取/应用时的生效范围，不产生迁移写）。
- 不引入「保留 tool result / 空占位结果」类方案（需改 Message 结构与 journal 编码，
  影响面大且无必要）。
- 不改自动压缩的触发阈值、token 估算、熔断语义与摘要执行器（ADR-0007 层级照旧）。
- 不修「自动压缩候选区间与工具路 overlay 部分重叠导致 append 失败」的既有潜在缺陷
  （另行报告，不进本 change 车道）。
- 不动摘要执行器的输入截断口径（24,000 字符）与回退链。

## Capabilities

### Modified Capabilities

- `context-compression`：Summary overlays preserve source history——overlay 选取与应用
  保持工具调用配对完整，旧会话拆对记录可读。
- `tools`：Model-initiated context compression tool——选区对齐工具轮次并如实回报，
  对齐冲突回类型化错误。

### Added Capabilities

- `context-compression`：Automatic token-limit compression respects tool-call pairing——
  自动压缩范围覆盖完整工具轮次，最新工具轮不被拆散。

## Impact

- 影响 spec：openspec/specs/context-compression/spec.md（Summary overlays requirement
  修改 + 新增自动压缩 requirement）、openspec/specs/tools/spec.md
  （context_compress requirement 修改）。
- 影响代码：crates/dilu-core/src/compression.rs（轮次吸附纯函数 + 视图协议校验 +
  apply 集成）、crates/dilu-core/src/agent.rs（自动压缩区间对齐）、
  crates/dilu-core/src/tools/context.rs（工具路对齐 + 类型化错误 + hidden 口径统一）、
  crates/dilu/src/session_journal.rs（回放跳过无法应用的 overlay）。
- 兼容性：磁盘格式零变化；新 overlay 端点即为对齐后端点；旧会话读取时视图自动对齐。
  `context_compress` 工具输入 schema 不变。
- 验收：dilu-core / dilu 单测先红后绿；`make check` 全绿；基准探针补跑 auto_compress
  10k/60k 两档成功，回填 docs/benchmarks/2026-12-25-lossless-vs-compress-first-round.md
  缺口（费用记入既有止损口径）。
