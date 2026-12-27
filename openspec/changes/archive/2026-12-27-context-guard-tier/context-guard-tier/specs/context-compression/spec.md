# context-compression Delta

## ADDED Requirements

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

## MODIFIED Requirements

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
