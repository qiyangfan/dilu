## MODIFIED Requirements

### Requirement: Summary overlays preserve source history

系统 SHALL 将兜底摘要作为有版本号的覆盖层保存，覆盖层必须指向其替代的会话记录范围；模型视图可用覆盖层替代对应范围，但原始会话记录必须始终可读取。

#### Scenario: Use an overlay in a model view
- **WHEN** 为一段会话记录保存了有效摘要覆盖层并请求压缩视图
- **THEN** 模型视图包含该摘要和来源范围，原始记录仍可按原顺序读取

#### Scenario: Reject an overlay with an invalid source range
- **WHEN** 覆盖层引用缺失或顺序无效的会话记录
- **THEN** 系统返回格式错误且不改写会话记录或已有覆盖层

## ADDED Requirements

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

#### Scenario: Auto compression keeps the newest tool turn intact
- **WHEN** 自动压缩候选范围的终点落在工具轮次中间
- **THEN** 该轮次整体退出覆盖范围、完整留在视图中，覆盖层替代的其余历史不出现悬空 tool_calls

#### Scenario: Auto compression without a tool boundary still compresses
- **WHEN** 自动压缩候选范围未触及任何工具轮次
- **THEN** 生效范围与候选范围一致，压缩按原语义执行
