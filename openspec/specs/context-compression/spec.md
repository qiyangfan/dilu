# context-compression Specification

## Purpose

让 harness 在不丢失原始会话内容的前提下减少模型请求中的重复文字和超长工具输出，并在兜底摘要失败时保留可继续工作的原始上下文。

## Requirements

### Requirement: Oversized tool results remain recoverable
当工具输出超过 50,000 个字符时，系统 SHALL 保存完整输出，并在模型上下文中提供不超过 2 KiB 的 UTF-8 预览与可由文件工具读取的路径；不超过阈值的输出 SHALL 保持原样。

#### Scenario: Offload an oversized tool result
- **WHEN** 工具返回超过 50,000 个字符的输出
- **THEN** 完整输出可通过返回路径读取，模型上下文只含不超过 2 KiB 的预览和该路径

#### Scenario: Keep a result within the limit inline
- **WHEN** 工具返回不超过 50,000 个字符的输出
- **THEN** 输出保持原样留在模型上下文中

#### Scenario: Fail closed when offload is not authorized
- **WHEN** 工具结果超过阈值但当前权限不允许写入 workspace
- **THEN** 不创建外存文件并返回授权拒绝错误

### Requirement: Only explicitly marked duplicate scaffolding is removed
系统 SHALL 只从模型上下文视图中移除 harness 明确标记且内容完全相同的重复脚手架消息，并 SHALL 将清理量反馈给同一上下文预算记账器；原始会话记录 SHALL 保持不变。

#### Scenario: Remove a duplicate marked scaffold
- **WHEN** 上下文中出现内容完全相同的重复标记脚手架消息
- **THEN** 模型视图只保留一份，并按相同预算单位记账被移除的重复项

#### Scenario: Preserve unmarked or distinct messages
- **WHEN** 消息未标记为脚手架，或标记消息内容不同
- **THEN** 模型视图保留该消息

### Requirement: Summary overlays preserve source history

系统 SHALL 将兜底摘要作为有版本号的覆盖层保存，覆盖层必须指向其替代的会话记录范围；模型视图可用覆盖层替代对应范围，但原始会话记录必须始终可读取。

#### Scenario: Use an overlay in a model view
- **WHEN** 为一段会话记录保存了有效摘要覆盖层并请求压缩视图
- **THEN** 模型视图包含该摘要和来源范围，原始记录仍可按原顺序读取

#### Scenario: Reject an overlay with an invalid source range
- **WHEN** 覆盖层引用缺失或顺序无效的会话记录
- **THEN** 系统返回格式错误且不改写会话记录或已有覆盖层

### Requirement: Fallback summary restores working context and stops after repeated failure
当前两层整理仍不能满足预算时，系统 SHALL 使用可替换的摘要执行器；成功后恢复最近 5 个文件、当前启用的技能和可用工具定义。连续 3 次失败后，系统 SHALL 熔断并停止调用摘要执行器，熔断后按视图占用分派：仍在硬窗口内返回未压缩视图；越过守护触发线由守护层接管移出；无可移内容以类型化错误终止本轮，不得静默发送注定被拒收的超窗请求。

摘要执行器 SHALL 为以下两种之一，由 `DILU_SUMMARY_EXECUTOR` 配置选择（`provider` 缺省 / `local`；非法值拒绝启动）：本地抽取式执行器（local，确定性、同输入同输出、显式截断标注、不访问网络与凭据）或模型摘要执行器（provider，复用主 provider 通道，凭据只在请求头；调用失败时回退 local 并标注来源，不向调用方返回失败）。

生产构建的插件注册表 SHALL 注册摘要执行器；未注册的生产路径 SHALL 视为实现缺陷（测试桩不受此约束）。

#### Scenario: Restore working context after summarization
- **WHEN** 摘要执行成功
- **THEN** 返回的模型视图包含摘要、最近 5 个文件、当前启用的技能和可用工具定义

#### Scenario: Stop after three summary failures
- **WHEN** 同一会话的摘要执行器连续失败 3 次
- **THEN** 熔断器停止后续调用并返回未压缩的原始上下文

#### Scenario: Model summarizer falls back to local on provider failure
- **WHEN** 配置为 provider 且模型调用失败（网络/凭据/限流）
- **THEN** 本次摘要由本地抽取式执行器生成并成功返回，熔断计数不推进
- **AND** 摘要文本带本地来源标注

#### Scenario: Local summarizer is deterministic
- **WHEN** 同一消息序列两次调用本地执行器
- **THEN** 两次输出逐字符一致且包含截断标注

#### Scenario: Production registry always has a summarizer
- **WHEN** 生产路径构建插件注册表且 `DILU_SUMMARY_EXECUTOR` 为缺省或合法值
- **THEN** 注册表中存在可用的摘要执行器（provider 不可用时降级注册 local 并告警）

#### Scenario: Circuit-open with oversized view hands over to guard tier
- **GIVEN** 摘要执行器已熔断且视图估算占用超过守护触发线
- **WHEN** 触发自动压缩判定
- **THEN** 守护层移出最老完整工具轮次并落盘占位覆盖层，不静默发送超窗请求

#### Scenario: Circuit-open with evictable-nothing fails the turn explicitly
- **GIVEN** 摘要执行器已熔断且守护层无可移内容
- **WHEN** 视图估算占用仍超过守护触发线
- **THEN** 本轮以类型化错误终止，provider 请求不发出

### Requirement: Guard tier evicts oldest tool turns before the hard window

估算占用超过守护触发线（`context_token_limit × guard_trigger_ratio`，缺省 0.9，可配置）且摘要折叠路未执行时，系统 SHALL 以本地确定性生成的占位说明覆盖层把最老完整工具轮次移出模型视图，直至剩余估算占用降到守护目标线（缺省 0.8，可配置）以下或无可移内容；会话原始记录 SHALL 不被修改，占位覆盖层 SHALL 落盘为普通覆盖层（与应用校验、坐标投影、检索还原同一语义）。移出粒度 SHALL 对齐完整工具轮次边界，视图中不得出现悬空 tool_calls。

#### Scenario: Guard evicts oldest turns when summary fold did not run
- **GIVEN** 摘要折叠路因闸门挂起、熔断或无注册执行器而未执行
- **WHEN** 视图估算占用超过守护触发线
- **THEN** 最老完整工具轮次被移出视图并以占位说明覆盖层留痕，原文仍在会话记录中可检索

#### Scenario: Guard placeholder text directs retrieval
- **WHEN** 守护移出生成占位说明
- **THEN** 占位文本明确列出被移出范围与找回方式（`context_search` 检索原文、`context_decompress` 还原进视图）

#### Scenario: Guard eviction respects tool-turn pairing
- **WHEN** 守护移出的边界落在某个工具轮次中间
- **THEN** 生效范围吸附到轮次边界，视图中不出现悬空 tool_calls 或悬空 tool 结果

#### Scenario: Guard target line forms a dead zone
- **WHEN** 守护移出完成后剩余估算占用低于守护目标线
- **THEN** 后续触发点在估算占用重新超过守护触发线之前不再移出

#### Scenario: Guard is inert without a configured token limit
- **WHEN** 未配置 `context_token_limit`
- **THEN** 守护层不运行，视图原样发送（不猜测模型窗口上限）

### Requirement: Guard tier fails explicitly when eviction is exhausted

移到无可移内容（仅剩系统提示、保护轮次与最新消息）仍超过守护触发线时，系统 SHALL 以类型化错误终止本轮，不发送注定被厂商拒收的请求；错误 SHALL 说明估算占用与窗口上限。

#### Scenario: Explicit failure instead of oversized request
- **GIVEN** 视图估算占用超过守护触发线且全部可移轮次已移出
- **WHEN** 再次触发守护判定
- **THEN** 本轮以类型化错误终止，provider 请求不发出

#### Scenario: Protected tail is never evicted
- **WHEN** 仅剩系统提示、保护区轮次与最新消息可保留
- **THEN** 保护区轮次与最新消息留在视图中，系统不移动它们来腾挪空间

### Requirement: Guard tier configuration rejects invalid ratios

守护触发线与目标线 SHALL 由 `DILU_GUARD_TRIGGER_RATIO` / `DILU_GUARD_TARGET_RATIO` 配置（缺省 0.9 / 0.8）；取值超出 (0,1) 区间或目标线不小于触发线时 SHALL 拒绝启动。

#### Scenario: Invalid ratio refuses startup
- **WHEN** 配置 `DILU_GUARD_TRIGGER_RATIO=1.2` 或目标线大于等于触发线
- **THEN** 启动失败并给出非法配置说明

#### Scenario: Guard events are observable in status
- **WHEN** 守护移出发生
- **THEN** 折叠账本记录守护路径事件，`ContextStatusTool` 输出可区分于摘要折叠

### Requirement: Overlays preserve tool-call pairing

覆盖层的选取与应用 SHALL 保持工具调用配对完整：每个携带 tool_calls 的 assistant 消息与其全部 tool 结果消息构成完整工具轮次，覆盖范围的边界 SHALL 对齐到轮次边界（起点向回吸附到轮首、终点回退到轮次之前），使任一轮次要么整体在覆盖范围内、要么整体在模型视图中。

#### Scenario: Overlay range is snapped to complete tool turns
- **WHEN** 覆盖范围边界切在某个工具轮次中间（assistant 的 tool_calls 与其 tool 结果被分到边界两侧）
- **THEN** 生效范围对齐到轮次边界，视图中不出现悬空 tool_calls 或悬空 tool 结果

### Requirement: Applied view protocol validation

覆盖层应用后的模型视图若出现原始记录中不存在的配对破坏，系统 SHALL 返回类型化错误且不落盘、不应用；已落盘覆盖层的磁盘端点 SHALL 保持不变（不做迁移写），读取构建视图时按对齐语义修正生效范围，无法应用的已落盘覆盖层在回放时 SHALL 跳过且不阻断会话打开。原始记录自身已有的悬空序列 SHALL 原样透传。

#### Scenario: Applied view never introduces dangling tool calls
- **WHEN** 覆盖层应用产出的模型视图存在原始记录中不存在的配对破坏
- **THEN** 系统返回类型化错误，不落盘覆盖层、不应用视图

#### Scenario: Legacy session with pair-splitting overlays stays readable
- **WHEN** 打开包含拆对覆盖层记录的旧会话
- **THEN** 磁盘端点不变，视图按对齐语义修正生效范围（无法应用的覆盖层跳过），会话正常打开且视图无悬空 tool_calls

#### Scenario: Dangling sequence in raw records passes through unchanged
- **WHEN** 原始会话记录本身已存在悬空 tool_calls 序列且无覆盖层触及
- **THEN** 模型视图原样透传该序列，系统不修补、不拒绝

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
