# 设计：压缩视图保持工具调用配对完整

## D1 配对完整性定义为「完整工具轮次」（选轮次吸附而非成对修补）

一轮 = assistant（携带 tool_calls）+ 紧随的每调用一条 tool 结果消息。压缩边界切进
轮次中间时把边界吸附到轮次边界，而不是「保留 tool result」或「给悬空 call 补占位」：
后两者要改 Message 结构 / journal 编码 / 各 provider 适配层，影响面大；吸附只改
「生效范围」这一层语义，磁盘零迁移。方向固定：

- **起点向回吸附**：切在轮次中间时，start 扩到该轮 assistant 消息——旧历史多压一点
  无信息损失风险（摘要覆盖更多源），且不把半轮留在摘要侧。
- **终点向前回退**：切在轮次中间时，end 回退到轮次开始前（该轮整体退出覆盖范围，
  全部留在视图）——最新工具轮保持完整，模型拿得到刚执行的工具结果；同时规避
  「视图以 System 摘要收尾、后面直接跟 assistant」的新序列风险。

效果：视图一侧的每个 assistant(tool_calls) 的所有结果要么全在、要么全不在；
摘要一侧同理。

## D2 单点实现：apply_summary_overlays 内吸附 + 协议校验（选集中而非散点修补）

三个区间生产方（agent.rs 自动压缩、context.rs 工具路、旧会话回放）共用
`apply_summary_overlays`，吸附逻辑放它内部一处，所有消费方同愈。新增两个纯函数
（可独立红测试）：

- `snap_range_to_tool_turns(messages, start, end) -> (start, end)`：按 D1 对齐；
  O(边界邻域) 不全扫。
- `view_pairs_complete(messages) -> Result<(), 缺口列表>`：校验视图内每个
  tool_call_id 都有同轮 tool 结果、每条 tool 消息的 id 都有出处 call——这是
  OpenAI 系/DeepSeek/Anthropic/Gemini 消息序列的公共协议要求，单点收口。

apply 流程：吸附每个 active 区间 → 按吸附后区间装配视图 → `view_pairs_complete`
校验 → 不过则 `SummaryError::DanglingToolCalls`（新变体），调用方不落盘不应用。

## D3 自动压缩路与工具路的接入差异

- **agent.rs `compress_view_if_over_limit`**：不改它选区间的代码（纯位置选择
  保持），吸附发生在 apply 内部——选出来的 [start_index, end_index] 若拆轮，
  实际生效范围自动对齐。摘要输入 messages 仍按原区间取：摘要内容多覆盖半轮无害，
  overlay 端点用吸附后的（`SummaryOverlay::new` 对吸附后 id 构造，journal 校验
  天然通过）。
- **context.rs `ContextCompressTool`**：模型给的 start/end 先吸附再构造 overlay，
  `covered_messages` 回报吸附后实际覆盖数（input schema 不变，模型侧透明）。
  吸附后区间若与既有 overlay 相交且不包含（apply 的部分重叠校验会拒绝），
  返回既有 `InvalidInput` 类型化错误——与现行为一致，只是触发面更明确。

## D4 旧会话兼容（宪法 Article 4：旧格式永远能读）

- **读取时修正**：已落盘的拆对 overlay 端点原样保留（磁盘不动），replay / load_context
  构建视图时按 D2 语义修正生效范围——修正发生在内存视图层，不产生迁移写。
- **跳过不可应用 overlay**：吸附后仍无法通过配对校验的 overlay（理论极端：
  两个旧 overlay 共切同一轮且互不包含），回放时跳过该 overlay 并继续（会话可打开，
  视图退化但不悬空）；不阻断、不报 InvalidRecord——现状里这类会话直接打不开
  （replay_records 报错），跳过是行为增强。
- 原始消息记录永不改写：悬空序列若本来就存在于原始记录（历史上工具结果落账失败
  造成的），视图原样透传、不做修补——harness 不比会话原始记录更权威。

## D5 hidden_indexes 口径统一（工具路视图计算与 apply 同源）

context.rs 的 `hidden_indexes` 目前独立按端点标 hidden，同样存在拆对问题。改为
复用吸附语义：对每个 overlay 先吸附再标 hidden，保证 `context_status` 的
view_messages 统计与真实模型视图一致；`context_decompress` 移除 overlay 后视图
由同一语义重算，自动恢复完整。

## 被否决的备选

- **保留 tool result（把结果留在视图、call 进摘要）**：需 assistant 消息可部分
  持有 tool_calls（结构改动）或在 journal 引入新消息形态，破坏 Article 4 编码
  稳定面；且「结果在、调用的理由不在」对模型同样不可读。
- **给悬空 call 补空占位结果**：制造伪记录，污染模型对工具结果的信任（安全面
  不可接受），且占位内容本身要占 token。
- **只在 agent.rs 选区间时避开**：只堵一条路，context_compress 与旧会话回放
  两处照旧悬空；且选区间处拿不到吸附所需的轮次判定逻辑（散点修补）。
- **区间起点向后吸附（把半轮挤进摘要）作为终点方向**：视图侧最新工具轮会缺结果，
  模型丢失刚拿到的执行证据；摘要侧端点切在轮中间仍产生摘要内悬空（部分执行器
  也会校验序列）。
