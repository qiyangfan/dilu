# Proposal

## Why

M0 需要一个统一的模型请求接口，能连接已选定的四类协议和 OpenAI 兼容的本地端点。没有这一层，agent 无法调用真实模型，也无法独立验证各协议行为。

## What Changes

- 新增模型接入能力，支持 Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini，以及可配置的 OpenAI 兼容本地端点。
- 统一请求、响应、工具调用、错误和模型能力信息；调用方不直接依赖厂商协议的数据结构。
- 为每种协议增加固定样例契约测试；真实端点检查单独记录，并仅在凭据可用时执行。

### Non-goals

- MCP 模型接入、服务端上下文压缩、自动故障切换、密钥轮换、流式传输和托管网关。
- 为共享契约无法表达的单一厂商功能增加专用能力。
- 修改现有会话格式或权限行为。

## Capabilities

### New Capabilities

- `model-providers`：通过共享契约向支持的模型协议和本地 OpenAI 兼容端点发送请求。

### Modified Capabilities

- 无。

## Impact

- 影响 crate：`dilu-core`、`dilu-providers` 和 `dilu` 应用组合层。
- 使用 ADR-0012 选定的 ureq HTTP 与 JSON 依赖；依赖许可和来源必须通过 `cargo deny`。
- 仓库目前没有可兼容的模型接入 API 或持久化数据格式，因此不改变既有外部接口或存储数据。
- 相关决策：ADR-0004 与 ADR-0009 确定协议层和 crate 边界；ADR-0010 至 ADR-0012 记录 HTTP 传输与 TLS 选择及其修订。
