# Proposal

## Why

当前 dilu 只能接入少量写死在代码里的模型入口：`ProviderId` 把供应商和协议混成一个枚举，配置只能解析 `anthropic`、`openai-chat`、`openai-responses`、`gemini`、`openai-compatible`、`deepseek` 六个组合，自定义端点又被限制在本机回环地址。结果是：

- 阿里云百炼、智谱、Moonshot/Kimi、MiniMax、火山方舟、xAI、Mistral、Groq、OpenRouter、Together、Fireworks、SiliconFlow、StepFun 等大量供应商即使提供 OpenAI 或 Anthropic 兼容接口，也不能直接配置；
- Azure OpenAI、Google Vertex AI、AWS Bedrock 的官方端点和认证方式无法表达；
- 每增加一个供应商或协议都要改枚举、匹配分支和适配器构造代码，扩展成本随供应商数量线性增长；
- “供应商”和“协议”的概念仍然混在一起，无法表达“同一供应商多种协议”“同一协议接多个供应商”。

同类工具调研（2026-12-30）显示，OpenCode、pi、Codex CLI、Claude Code、Kimi Code、MiniMax Code、Step Code、MiMo Code、ZCode 的普遍做法是：**把协议适配器与供应商配置解耦，供应商只描述端点、认证和默认值，协议决定请求/响应格式**。它们支持自定义端点、环境变量凭据、内置主流预设和按模型显式声明能力；没有工具靠模型名猜协议，也没有工具把供应商列表写死成少量枚举。dilu 已经通过 ADR-0031 拆出 `vendor` 和 `protocol` 字段，但实现仍停在六个固定组合，需要补齐为真正的全量供应商支持。

## What Changes

- **拆开身份**：供应商是任意合法字符串（内置预设或自定义 slug），协议是有限枚举的协议适配器（`anthropic`、`openai_chat`、`openai_responses`、`gemini`、`bedrock_converse`）；模型元数据、价格和事件按“供应商 + 模型”识别，不再把协议当供应商。
- **补齐协议适配器**：保留四个已有协议，新增 AWS Bedrock Converse 原生适配器；Azure OpenAI、Google Vertex AI 通过端点构造和认证模式复用 OpenAI/Gemini 协议；所有兼容厂商复用 OpenAI Chat、Anthropic、Gemini 协议，不引入第三方统一 SDK。
- **增加供应商预设**：内置 Anthropic、OpenAI、Google Gemini、Google Vertex AI、Azure OpenAI、AWS Bedrock、DeepSeek、阿里云百炼 Qwen、智谱 GLM、Moonshot Kimi、MiniMax、xAI、Mistral、Groq、OpenRouter、Together、Fireworks、SiliconFlow、火山方舟、StepFun、Ollama、LM Studio 等预设；每个预设的官方端点、凭据环境变量和默认协议必须有官方来源与核验日期。未知供应商可用自定义协议、HTTPS 端点和凭据变量接入。
- **扩展 JSON 配置**：在现有 `vendor`、`protocol`、`model`、`base_url`、`credential_env`、`models`、`review` 基础上，增加 `auth`、`options`、`headers` 等字段；`options` 承载区域、项目、部署名、API 版本等预设参数，`headers` 只允许非认证路由头；凭据仍只保存环境变量名。
- **放开并约束远程自定义端点**：内置预设固定端点（托管供应商为官方 HTTPS 地址，本地运行时预设为回环 HTTP 地址）；用户显式配置的 `base_url` 允许 HTTPS 远程地址，HTTP 仍只允许本机回环；拒绝 URL 中的用户信息、查询串、片段和凭据；不跟随重定向、不静默回退，保持响应大小和超时限制。
- **补齐云厂商认证**：支持 Bearer、`x-api-key`、Azure `api-key`、Gemini `x-goog-api-key`、AWS Bedrock SigV4、Bedrock API key 和无认证本地端点；SigV4 使用标准 AWS 环境变量并在本地签名，不新增依赖。
- **显式模型元数据**：模型能力、上下文窗口和价格只按精确的“供应商 + 模型”匹配；用户可在配置里显式覆盖模型能力和上下文窗口，价格只能来自带官方来源和核验日期的条目；预设不编造模型元数据，未知保持未知；协议切换不改变同一供应商模型的元数据。
- **配置解析与错误处理**：内置预设和自定义供应商走同一套解析与校验；缺少必填字段、无效选项、不支持的协议/认证组合、缺失凭据在启动或发请求前报错，错误指出字段名且不泄露凭据。

### Non-goals

- 不实现交互式登录、OAuth 设备码、订阅账号登录、云厂商凭据链自动刷新（例如 `gcloud auth application-default login`、AWS SSO/实例角色自动获取）；凭据只从配置指定的环境变量读取，云厂商令牌由用户或外部工具刷新后放入环境变量。
- 不实现模型列表自动发现、模型路由/负载均衡、同一会话多供应商同时活跃、多套命名配置 profile 切换；仍是一份配置一个当前供应商和模型，加独立的 `review` 供应商。
- 不实现流式响应、自动重试/熔断、token 计数本地估算、代理自动配置、请求体压缩或 PDF/音频/视频等图片之外的新模态。
- 不引入第三方 AI SDK、新 HTTP/TLS 库或新依赖；协议层继续使用现有 `ureq` 和系统证书。
- 不改动工具权限、沙箱、审批、会话存储格式和图片输入语义；与 `add-image-input` 的模型能力与协议图片序列化要求保持兼容。

## Capabilities

### New Capabilities

无新能力名称；本变更扩展现有模型供应商和运行时配置能力。

### Modified Capabilities

- `model-providers`：协议适配器扩展、供应商/协议身份拆分、内置预设与自定义端点、认证模式、端点安全策略、模型元数据按供应商匹配。
- `agent-runtime`：配置选择支持预设与自定义供应商，解析与启动失败规则扩展到新字段和云厂商选项。
- `usage-cost-estimation`：价格规则按“供应商 + 模型”匹配，协议切换不改变价格，自定义供应商无价格规则时保持未知。

## Impact

- `crates/dilu-core/src/lib.rs`：`ProviderId` 拆分为供应商身份与协议枚举；`Provider` trait、`ModelRegistry`、`ModelRequest` 调用方与能力校验同步迁移。
- `crates/dilu-providers/src/`：新增供应商预设表、端点/认证构造、Bedrock Converse 适配器、SigV4 签名与测试；现有 Anthropic、OpenAI Chat/Responses、Gemini 适配器改为接受显式端点与认证配置；`catalog.rs`、`pricing.rs` 改按“供应商 + 模型”匹配。
- `crates/dilu/src/config.rs`：新增 `auth`、`options`、`headers`，移除六项固定 `PROVIDERS` 匹配和回环端点限制，改为预设/自定义解析与校验；`runtime.rs`、`summary_provider.rs`、`tui.rs` 同步供应商/协议展示与价格查询。
- `crates/dilu-core/src/{usage,trace}.rs`、`crates/dilu/src/session_journal.rs`：保留旧事件/会话字段兼容，新增协议标识；不改变会话格式版本。
- 文档与 ADR：实现阶段新增 `docs/adr/0032-full-provider-support.md`（记录端点安全策略变更、预设与自定义端点、认证模式及被否决备选），同步 `docs/adr/README.md`、`README.md`、`docs/安全模型.md`、`docs/ROADMAP.md` 及受影响规格；本变更的规格增量见 `specs/`。
- 不新增依赖；不改变审批、沙箱、工具权限和密钥不落盘的边界。
