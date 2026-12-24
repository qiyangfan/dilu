## MODIFIED Requirements

### Requirement: Fallback summary restores working context and stops after repeated failure
当前两层整理仍不能满足预算时，系统 SHALL 使用可替换的摘要执行器；成功后恢复最近 5 个文件、当前启用的技能和可用工具定义。连续 3 次失败后，系统 SHALL 熔断并返回原始上下文，不得继续调用摘要执行器。

摘要执行器 SHALL 为以下两种之一，由 `DILU_SUMMARY_EXECUTOR` 配置选择
（`provider` 缺省 / `local`；非法值拒绝启动）：

- **本地抽取式执行器（local）**：确定性算法从被压缩消息抽取边界片段并
  显式标注截断；同输入同输出；不访问网络与凭据。
- **模型摘要执行器（provider，缺省）**：复用主 provider 通道（凭据只在
  请求头）生成语义摘要；模型调用失败时 SHALL 回退本地抽取式执行器并在
  摘要中标注来源为本地，不向调用方返回失败。

生产构建的插件注册表 SHALL 注册摘要执行器；未注册任何执行器的生产路径
SHALL 视为实现缺陷（测试路径的显式桩不受此约束）。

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
