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
当前两层整理仍不能满足预算时，系统 SHALL 使用可替换的摘要执行器；成功后恢复最近 5 个文件、当前启用的技能和可用工具定义。连续 3 次失败后，系统 SHALL 熔断并返回原始上下文，不得继续调用摘要执行器。

#### Scenario: Restore working context after summarization
- **WHEN** 摘要执行成功
- **THEN** 返回的模型视图包含摘要、最近 5 个文件、当前启用的技能和可用工具定义

#### Scenario: Stop after three summary failures
- **WHEN** 同一会话的摘要执行器连续失败 3 次
- **THEN** 熔断器停止后续调用并返回未压缩的原始上下文
