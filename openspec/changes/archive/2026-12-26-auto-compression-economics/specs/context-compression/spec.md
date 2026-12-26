# context-compression Delta

## MODIFIED Requirements

### Requirement: Automatic token-limit compression respects tool-call pairing

上下文超过显式 token 阈值触发自动压缩时，系统 SHALL 将压缩候选范围应用到完整工具轮次边界：对齐后任一轮次要么整体被摘要替代、要么整体保留在视图中，最新工具轮次不得被拆散；摘要失败或无摘要执行器时行为不变（原样返回视图）。

自动压缩的候选范围端点 SHALL 从产生候选范围的同一消息序列解析会话记录标识：当已有覆盖层改变该序列时，端点标识必须跟随生效视图序列，不得使用未应用覆盖层的全量序列下标混用两套坐标。违反时 SHALL 视为实现缺陷并以类型化错误拒绝落盘。

#### Scenario: Auto compression keeps the newest tool turn intact
- **WHEN** 自动压缩候选范围的终点落在工具轮次中间
- **THEN** 该轮次整体退出覆盖范围、完整留在视图中，覆盖层替代的其余历史不出现悬空 tool_calls

#### Scenario: Auto compression without a tool boundary still compresses
- **WHEN** 自动压缩候选范围未触及任何工具轮次
- **THEN** 生效范围与候选范围一致，压缩按原语义执行

#### Scenario: Endpoint identifiers resolve against the applied view sequence
- **GIVEN** 会话已有一个生效覆盖层，视图序列比全量记录序列短
- **WHEN** 视图再次超过阈值触发自动压缩
- **THEN** 新覆盖层的端点按视图序列解析且应用校验通过，不出现跨坐标系的端点错位

## ADDED Requirements

### Requirement: Auto compression triggers behind an economic gate

自动压缩 SHALL 以有效窗口（模型窗口 × `effective_window_ratio`，缺省 0.6，可配置）为触发线，且同时满足：对齐后可折叠量 ≥ `min_fold_tokens`（缺省 50000，可配置）且预估净收益（预估节省 − 折叠点之后的缓存重付）> 0。不满足时系统 SHALL 挂起本次折叠并在后续触发点重估，不得为凑量拆小折叠。折叠完成后 SHALL 进入死区：只有再次超过回水位（等于触发线）才重新评估。显式 token 阈值路径（既有需求）语义不变；有效窗口与显式阈值同时配置时取先触发者。

#### Scenario: Fold fires when gate conditions are all met
- **GIVEN** 有效窗口 0.6、可折叠量与净收益均过线
- **WHEN** 上下文超过有效窗口
- **THEN** 自动折叠执行并落盘覆盖层

#### Scenario: Small foldable volume is deferred, not split
- **GIVEN** 上下文超过有效窗口但可折叠量低于 `min_fold_tokens`
- **WHEN** 触发评估
- **THEN** 不执行折叠、不产生更小粒度的覆盖层，挂起待后续重估

#### Scenario: Hysteresis prevents immediate re-fold
- **WHEN** 折叠完成后的视图仍接近但未超过回水位
- **THEN** 不立即再次折叠，直到上下文重新超过回水位

#### Scenario: Explicit threshold path is unchanged
- **WHEN** 仅配置显式 token 阈值且未达有效窗口语义的启用条件
- **THEN** 自动压缩按既有显式阈值行为执行

### Requirement: Fold summaries carry a verbatim retention list

折叠摘要 SHALL 原样保留：完整文件路径带行号、函数/接口签名、错误原文、数值及其口径、用户目标与硬约束；其余内容提炼。生成摘要的输入 SHALL 附带被折叠范围内既有覆盖层的摘要文本。新折叠范围完整包含旧覆盖层范围时，旧覆盖层 SHALL 被新覆盖层取代（既有语义）且其要点体现在新摘要中。子代理结果与技能内容 SHALL 强制保留进摘要；最近 `protect_recent_turns`（缺省 2，可配置）个完整工具轮次 SHALL 不进入折叠范围。

#### Scenario: Summary keeps verbatim items
- **WHEN** 折叠范围包含文件路径、报错原文与数值
- **THEN** 摘要中三者逐字保留，其余内容为提炼文本

#### Scenario: Nested fold carries prior summary essence
- **GIVEN** 旧覆盖层覆盖记录 1..10，新折叠对齐后范围为 1..20
- **WHEN** 新折叠执行
- **THEN** 旧覆盖层被取代，新摘要包含旧摘要的要点（未竟目标、关键数值不丢失）

#### Scenario: Protected recent turns stay out of the fold
- **WHEN** 候选范围末端触及最近 2 个工具轮次
- **THEN** 生效范围回退到这些轮次之前，它们完整留在视图

### Requirement: Fold economics are observable in status

系统 SHALL 在会话内记录自动折叠账目：每次折叠的输入成本、覆盖 token 量与后续请求的累计节省，并给出回本判定；`ContextStatusTool` SHALL 输出账目摘要。账目为会话内观测数据，不写入会话存储格式，不引入对外格式迁移。

#### Scenario: Status reports the fold ledger
- **WHEN** 会话内已执行至少一次自动折叠后调用 status 工具
- **THEN** 输出包含各次折叠的成本、覆盖量、累计节省与回本判定

#### Scenario: Ledger is session-local
- **WHEN** 会话结束或进程重启
- **THEN** 不存在账目残留文件，旧会话打开行为不变

### Requirement: Provider executor selection respects fold economics

配置为 provider 摘要执行器时，系统 SHALL 在发起折叠前按预估净收益（含缓存重付）判定选择：净收益为正用 provider，否则改用本地确定性抽取执行器并在摘要中标注本地来源；判定不影响既有失败回退与 3 次熔断语义。

#### Scenario: Negative expected gain routes to local executor
- **GIVEN** 执行器配置为 provider 且本次折叠预估净收益为负
- **WHEN** 折叠触发
- **THEN** 本次摘要由本地执行器生成并带本地来源标注，provider 通道不发起调用

#### Scenario: Fallback and circuit breaker unchanged
- **WHEN** provider 执行器被选中且调用失败
- **THEN** 按既有需求回退本地执行器、熔断计数照旧推进

### Requirement: Spilled and folded content is retrievable via local index

溢出落盘原文与折叠替代的原文 SHALL 可通过本地全文检索索引查询；`ContextSearchTool` SHALL 优先查索引、索引不可用时回退线性扫描且两种路径的返回结构一致。索引为会话本地派生物，可整库重建，不写入会话存储格式。

#### Scenario: Search finds spilled content
- **GIVEN** 一条超限工具输出已落盘
- **WHEN** 以其原文中的关键词调用 search 工具
- **THEN** 返回该条目的定位信息与片段，可据此读取原文

#### Scenario: Search falls back to linear scan
- **WHEN** 索引不可用（未建/损坏）
- **THEN** search 工具按既有线性扫描语义返回结果，返回结构与索引路径一致

#### Scenario: Index rebuild does not touch session storage
- **WHEN** 索引删除后重新搜索
- **THEN** 系统从会话记录重建索引内容，会话存储文件无任何改写
