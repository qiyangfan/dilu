# 提案：摘要执行器可插拔与生产接线（summary-executor-pluggable）

## Why

context-compression 已归档（2026-12-22），但生产 runtime 从不注册摘要执行器：
`build_registry` 只有测试路径放 `StubSummaryExecutor`（固定文本
"earlier exchange summarized"），生产路径 `first_summary_executor()` 恒
None，压缩第二层（摘要恢复）实际不可达。同时执行的摘要器是硬编码桩，没有
「用模型生成摘要」的真实现，也没有配置口选择执行器。这是 M1「上下文压缩」
退出判据的缺口：判据要求压缩链路端到端可用，不是仅单测覆盖契约。

## What Changes

- 新增本地抽取式摘要执行器 `LocalSummaryExecutor`（dilu-core）：确定性算法
  （按消息角色抽取边界行 + 截断标记），无网络、无凭据、永不失败（除执行
  环境错误），作为兜底层。
- 新增模型摘要执行器 `ProviderSummaryExecutor`（dilu）：包装主 provider
  （`Arc<dyn Provider>` + 模型名），用压缩提示词调 `complete()` 生成摘要；
  provider 调用失败时内部回退本地执行器（兜底在执行器内完成，Fallback
  三次熔断语义不变——熔断现在熔的是「provider+local 都失败」的复合执行器）。
- 配置口 `DILU_SUMMARY_EXECUTOR`：`provider`（默认，缺 provider key 时构建
  降级为 `local` 并警告）| `local`；非法值报错（fail closed，与
  DILU_APPROVAL_MODE 同型）。
- 生产接线：`build_registry` 按配置注册执行器；压缩链路从此端到端可达。
- Non-goals：不改 SummaryFallback / overlay / 会话记录格式（契约不变）；
  不做摘要质量评测基准（RULER/LongMemEval/ContextBench 需外部资源，标待
  确认）；不做每 provider 专属摘要端点（复用主 provider complete）；
  不动上下文三层整理的第一、二层。

## Capabilities

### 修改能力域

- `context-compression`（delta）：摘要执行器要求从「可替换的本地摘要执行器」
  扩展为「本地抽取式兜底 + 模型摘要（可配置选择，模型失败回退本地）」；
  新增生产必须注册执行器的 requirement。

## Impact

- `crates/dilu-core/src/compression.rs`：LocalSummaryExecutor（新）。
- `crates/dilu/src/summary_provider.rs`（新）：ProviderSummaryExecutor。
- `crates/dilu/src/config.rs`：DILU_SUMMARY_EXECUTOR 解析 + build_registry 注册。
- `crates/dilu/src/runtime.rs`：删除/保留测试桩按需（Stub 由注入替代）。
- 会话与协议无新记录 kind；凭据仍只在请求头（provider 复用既有通道）。
