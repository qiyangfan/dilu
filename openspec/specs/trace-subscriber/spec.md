# trace-subscriber Specification

## Purpose

trace 订阅者插件能力域：工具 / provider / MCP 调用 span 落本地 JSONL，事件 schema 带耗时 / 重试 / 计量字段；span 引用会话树中的任务级 input / output（不复制 payload），默认不上屏；OTLP 远端导出 opt-in（ADR-0016）。

## Requirements

### Requirement: trace 默认关闭零行为

trace 订阅者 SHALL 默认关闭：无 `.dilu/trace.json` 或 `enabled` 非 true 时，
不创建 trace 文件、不挂订阅者，会话行为与无 trace 能力时完全一致。

#### Scenario: 无配置文件

- **WHEN** 会话启动且项目内无 `.dilu/trace.json`
- **THEN** 不创建任何 trace 文件，事件发射无订阅者（成本趋零），会话行为不变

#### Scenario: 显式关闭

- **WHEN** `.dilu/trace.json` 存在且 `enabled` 为 false
- **THEN** 不创建任何 trace 文件，会话行为不变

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

### Requirement: trace 写入 fail-open

trace 属诊断口径非原始记录：单条 span 写盘失败 SHALL 只丢弃该条并继续消费
后续事件，SHALL NOT 阻断或终止会话（与会话 JSONL 的 fail closed 语义严格区分）。

#### Scenario: 写失败不阻断会话

- **WHEN** trace 文件写盘失败（如目录被删、磁盘满）
- **THEN** 该 span 丢弃，会话继续，后续事件照常消费

### Requirement: 无外发路径

trace 数据 SHALL 只落项目内本地文件；OTLP 或任何远端导出 SHALL NOT 在本能力域
存在。配置 `export` 字段值域 SHALL 锁定 `"none"`，出现其他值按配置损坏处理
（不启用 trace）。含用户代码摘要与会话元数据的 trace 文件永不默认外发。

#### Scenario: 非法导出配置拒启用

- **WHEN** `.dilu/trace.json` 含 `"export": "otlp"` 或其他非 `"none"` 值
- **THEN** trace 不启用（会话照常运行，无 trace 文件），不出现任何网络外发路径
