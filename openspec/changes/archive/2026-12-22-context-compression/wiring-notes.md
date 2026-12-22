# Compression wiring — M0 context-compression 4.1 实现方案（自行裁决记录）

## 决策
`AgentLoop::respond` 的模型请求改为走 `journal.load_context()` 返回的 `ContextSnapshot`，
经 `apply_summary_overlays` 生成模型视图后发给 provider；journal 原始消息仍用于本地追加
与空会话判定。这是 overlay 进入模型视图的生产调用点（spec「Use an overlay in a model
view」的 WHEN 分支）。

## 理由
- spec 已定契约：模型视图可用覆盖层替代对应范围、原始记录始终可读。此前 respond 直接
  `load_messages()` 原文发送，overlay 有存储无调用方，等于契约未落地。
- design 决策 5 明确核心只依赖 trait（已满足：AgentJournal 默认 load_context），
  SessionJournal 已实现真实快照与验证，只差消费方。
- 不在本次实现 DILU_CONTEXT_TOKEN_LIMIT + SummaryFallback 触发：spec 三条 Requirement
  的触发条款（何时压缩）不在编号任务内，tasks.md 只要求「exercise offload, session
  overlay, and a model-facing context view」。overlay 由既有测试路径（runtime.rs 测试）
  与未来触发旋钮写入；本轮把「读取 → 模型视图」链路打通并测试。触发旋钮记为已知限制，
  随任务报告上报，不静默扩需求。

## 实现
1. respond 开头：`load_messages()` 判空追加 system（不变）；此后维护
   `ContextSnapshot`（复用 journal.load_context() 重建，或在追加后本地维护
   message_ids）。最小结构：追加 system/user/assistant/tool 消息后，模型请求消息列表 =
   `apply_summary_overlays(&snapshot.message_ids, &snapshot.messages,
   &snapshot.overlays)?`。
   - 简化：每次循环迭代调用一次 `journal.load_context()`，取最新快照做 overlay 映射，
     追加的新消息用 message-N 之外的真实记录 id。MemoryJournal 的默认 load_context 用
     `message-{index}`，与 SessionJournal 的真实 id 行为一致（测试兼容）。
   - SummaryError → AgentError::Session（覆盖层非法属于会话状态问题，fail closed）。
2. 新测试（先红）：`OverlayJournal`（自定义 load_context 返回含 overlay 的快照）+
   MockProvider 捕获请求，断言捕获到的请求消息里源范围消息被摘要 System 消息替代，
   且 journal.0 原始消息仍完整（原件可读）。
3. 既有测试保持绿：MemoryJournal 无 overlay → apply 后视图等于原消息列表。

## 验证
`cargo test -p dilu-core --locked`、core clippy `-D warnings`、fmt；然后 dilu 工作区
测试回归；strict openspec validate；勾选 tasks 4.1，4.2 跑聚焦验证并记录。
