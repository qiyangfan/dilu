# Spec Delta

## MODIFIED Requirements

### Requirement: 模型回合完成事件
每次成功完成的模型请求 SHALL 产生一条 provider_completed 审计事件，保留既有 model、duration_ms、output_tokens 字段，并增加 provider_id 与可选的 `usage_summary`。事件 SHALL 继续与决策、生命周期事件共用同一序号单调递增的审计流，且不得包含请求或响应原文。

#### Scenario: Usage summary field semantics
- **WHEN** provider_completed has an available usage summary
- **THEN** it uses the same field names and provenance as JSONL; `cache_read_ratio` is cache reads divided by provider-reported input in the 0.0–1.0 range, and `input_window_ratio` is input divided by an input-only context window and may exceed 1.0

#### Scenario: 父子回合都留痕
- **WHEN** 一次委托产生父会话两回合与子代理两回合，且父会话启用审计
- **THEN** 审计流含四条 provider_completed 事件（父与子各两回合），序号单调递增，无任何消息原文

#### Scenario: 记录 provider 实际用量
- **WHEN** provider 回报 input/output 与缓存拆分用量
- **THEN** provider_completed 事件记录归一化数值、子集与请求耗时，不包含请求或响应正文

#### Scenario: 没有返回 usage
- **WHEN** provider 请求成功但没有返回 usage 对象或缺少 input/output 数值
- **THEN** 事件不记录估算 token、不记零，用量摘要保持缺失或未知

#### Scenario: 没有可靠或可比上下文资料
- **WHEN** 当前 provider/model 没有精确匹配的厂商上限，或上限口径不是 input_only
- **THEN** 事件不生成输入占窗口比例，且不输出费用字段

#### Scenario: 不把整次请求速率称作生成 TPS
- **WHEN** 成功请求有输出 token 数但没有 streaming 时间戳
- **THEN** 事件可记录整次请求平均输出速率，并保留请求耗时；不生成 TTFT 或生成 TPS
