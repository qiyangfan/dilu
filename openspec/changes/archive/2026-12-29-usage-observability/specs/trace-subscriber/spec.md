# Spec Delta

## MODIFIED Requirements

### Requirement: 开启后逐事件落 JSONL
`.dilu/trace.json` 为 `{"enabled": true}` 时，每个生命周期事件 SHALL 追加一行 JSON span 到 `.dilu/trace-<pid>.jsonl`。span 字段 SHALL 含时间戳、事件类型、尝试次数，可用时含工具名、输入摘要前缀（SHA-256 前 16 hex，非原文）、耗时、回合序号及 provider/model 标识。provider 完成事件有用量时 SHALL 包含与 JSONL 相同的可选 `usage_summary` 字段。SHALL NOT 含工具输入输出、prompt、response 或凭据原文。

#### Scenario: 工具调用落两条 span
- **WHEN** 开启 trace 的会话执行一次工具调用
- **THEN** trace 文件追加 pre_tool_use 与 post_tool_use 两行 JSON，两行的工具名一致，post_tool_use 行含耗时毫秒数，均不含输入原文

#### Scenario: 输入只落摘要
- **WHEN** 工具输入含任意文本
- **THEN** trace span 中该输入只以 SHA-256 前缀（16 hex）出现，原文不可由 trace 文件单独还原

#### Scenario: Provider 用量进入完成 span
- **WHEN** 开启 trace 的会话完成一个带有用量摘要的 provider 请求
- **THEN** provider-completed span 包含 `provider_id` 及可用的 `usage_summary`，其 token、缓存、窗口与速率口径与 JSONL 一致，且不包含请求或响应正文

#### Scenario: 未知 provider 指标不被推算
- **WHEN** provider 没有回报 cache 字段或没有精确匹配的 model context metadata
- **THEN** trace 中缺少的字段保持未知，不从文本或本地压缩阈值补造
