# Design

## Context

当前实现与目标的差距：

- `crates/dilu-core/src/lib.rs` 的 `ProviderId` 枚举同时表示供应商和协议：`Anthropic`、`OpenAiChat`、`OpenAiResponses`、`Gemini`、`OpenAiCompatible`、`DeepSeek`。`Provider::vendor()` 和 `protocol()` 只是从枚举做固定映射，`ModelRegistry` 也以 `(ProviderId, model)` 为键。
- `crates/dilu/src/config.rs` 的 `PROVIDERS` 只有六项固定组合，`resolve_provider` 和 `build_provider_instance` 用固定 `match` 构造实例；`base_url` 对 `openai_chat`/`deepseek` 只允许本机回环地址，`openai-compatible` 必须有回环 `base_url`。
- `crates/dilu-providers/src/http.rs` 的 `validate_loopback_endpoint` 只允许 `localhost` 或回环 IP；`ProviderHttpClient` 已具备系统 TLS、禁用重定向、60 秒超时、16 MiB 响应上限，可作为远程自定义端点的基础。
- 现有适配器覆盖 Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini generateContent；DeepSeek 走 OpenAI Chat 兼容路径。`catalog.rs` 有 13 条精确模型元数据，`pricing.rs` 按 `ProviderId + model` 匹配价格。
- ADR-0031 已决定配置只读 JSON、拆开 `vendor` 和 `protocol`、凭据只存环境变量名、移除普通 `DILU_*` 配置变量；但尚未实现“任意供应商 + 显式协议/端点 + 多协议预设”。

同类工具调研（2026-12-30）：

- OpenCode 用 `@ai-sdk/openai-compatible` 等适配器定义自定义供应商，协议由 `npm`/`api` 字段显式选择；pi 在 `models.json` 中把 `baseUrl`、`api`、`apiKey`、`headers`、模型元数据分开；Codex CLI 用 `model_providers.<id>` 配置 `base_url`、`env_key`、`wire_api`；Claude Code 通过 `ANTHROPIC_BASE_URL`、Bedrock/Vertex 开关和 `apiKeyHelper` 接入；Kimi Code、MiniMax Code、Step Code 都提供多协议 provider 配置和自定义端点；MiMo Code 要求显式选择 `@ai-sdk/openai-compatible` 等 npm 适配器；ZCode 用 `provider_config.json` 的 `providerRules` 选择 `api.type`（含 `openai-chat-completions`、`openai-responses`、`anthropic-messages`、`google-generative-ai`）和 `baseUrl`。
- 共同结论：**协议必须显式选择，供应商配置只负责端点、认证、默认值和模型目录；不要把供应商和协议合成一个枚举，也不要靠模型名或 URL 猜协议。**

## Goals / Non-Goals

**Goals:**

- 任意主流供应商无需改代码即可接入：内置预设覆盖常见托管服务，自定义供应商可用任意合法 slug 配协议、HTTPS 端点、认证和凭据变量。
- 协议适配器覆盖 Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini generateContent 和 AWS Bedrock Converse；兼容厂商复用已有协议，不为每个供应商复制适配器。
- 云厂商官方端点与认证正确：Azure OpenAI 的部署 URL/API 版本/`api-key` 或 Entra Bearer，Google Vertex AI 的项目/区域/Bearer，AWS Bedrock 的区域/SigV4 或 API key。
- 配置解析、错误信息和安全边界确定、可测试；凭据不落盘、不进 URL、不进日志。
- 模型元数据和价格按“供应商 + 模型”精确匹配，未知保持未知；协议切换不改变同一模型的元数据。
- 保持现有配置别名、会话记录、事件字段和图片输入能力的兼容性。

**Non-Goals:**

- 不做交互式登录、OAuth 授权码/设备码流程、订阅账号登录、云厂商凭据链自动刷新、自动从环境/实例元数据发现云凭据；只读取配置指定或预设固定的环境变量。
- 不做模型列表自动发现、按价格/延迟自动路由、多供应商并发故障转移、同一会话多模型并行、命名 profile 切换。
- 不做流式响应、自动重试/熔断、代理设置 UI、本地 token 估算、PDF/音频/视频等非图片模态。
- 不引入第三方 AI SDK、新 HTTP/TLS/加密依赖；SigV4 使用现有 `sha2` 实现或现有依赖能力，不新增 crate。
- 不改变工具权限、沙箱、审批、会话存储格式、TUI 布局和现有图片输入规格。

## Decisions

### 1. 供应商是字符串身份，协议是显式枚举

引入两个概念：

- **供应商（vendor）**：小写 slug，格式 `[a-z0-9][a-z0-9_-]*`，例如 `anthropic`、`openai`、`google`、`deepseek`、`qwen`、`zhipu`、`moonshot`、`volcengine`、`azure_openai`、`vertex`、`aws_bedrock`、`custom`。内置预设使用规范 slug；任何合法 slug 都可作为自定义供应商。
- **协议（protocol）**：有限枚举，表示线上请求/响应格式：
  - `anthropic`：Anthropic Messages；
  - `openai_chat`：OpenAI Chat Completions（含所有兼容实现、DeepSeek 兼容路径）；
  - `openai_responses`：OpenAI Responses；
  - `gemini`：Gemini generateContent；
  - `bedrock_converse`：AWS Bedrock Converse。

`Provider` 契约改为暴露 `vendor() -> &VendorId`（或等价字符串类型）、`protocol() -> ProtocolId` 和 `default_model()`；`ProviderId` 不再作为公开的供应商身份。模型注册表、价格表、能力校验和事件查询改以 `(VendorId, model)` 为键；协议只决定序列化、端点构造和认证方式。

兼容规则：

- 旧配置值 `vendor: "gemini"`、`"openai-compatible"` 和旧 `protocol` 别名继续接受并规范化到新身份；旧 `models` 覆盖键 `"provider/model"` 按别名映射到 `"<vendor>/<model>"`。
- 只设置 `protocol` 时，沿用 ADR-0031 的推导规则映射到该协议的标准供应商（`anthropic` → `anthropic`，`openai_chat`/`openai_responses` → `openai`，`gemini` → `google`）；`protocol: "openai-compatible"` 或自定义供应商必须同时提供 `base_url`。没有 `vendor` 也没有 `protocol` 仍拒绝启动。
- 显式 `vendor` + `protocol` 时，协议必须是该预设支持的协议；预设不支持的协议必须同时显式提供 `base_url`（按自定义端点处理），否则报配置错误。

替代方案是继续扩展 `ProviderId` 枚举：每接一个供应商就增加枚举项和匹配分支，无法覆盖长尾兼容端点，也永远无法表达“任意厂商 + 同一协议”，否决。替代方案是把所有供应商都当成 OpenAI 兼容：会丢失 Anthropic/Gemini/Bedrock 的工具调用、缓存、思考签名和 usage 差异，否决。

### 2. 协议适配器与端点/认证解耦

协议适配器只关心请求体、响应体和错误映射，不关心供应商品牌；端点、认证、默认模型由供应商预设或自定义配置解析后注入。构造链为：

1. 解析 `vendor`、`protocol`、`model`、`base_url`、`credential_env`、`auth`、`options`、`headers`；
2. 用预设填充缺省值并校验组合；
3. 构造 `ResolvedProviderConfig { vendor, protocol, endpoint, auth, options, default_model }`；
4. 按 `ProtocolId` 从协议注册表选择适配器，注入统一 HTTP 客户端、端点、认证配置；
5. 适配器只在该协议无法表达请求能力时返回 `UnsupportedCapability`。

新增 `bedrock_converse`：

- 请求使用 Bedrock Converse API 的 `messages`、`system`、`toolConfig`、`inferenceConfig` 结构，工具结果/工具调用映射到 Converse 的 `toolResult`/`toolUse` 内容块；响应映射文本、工具调用、usage 和 provider 错误。
- 认证支持两种模式：`bedrock_sigv4` 用标准环境变量 `AWS_ACCESS_KEY_ID`、`AWS_SECRET_ACCESS_KEY` 和可选 `AWS_SESSION_TOKEN`，按区域构造 SigV4 `Authorization`、`X-Amz-Date`、`X-Amz-Security-Token` 头；`bedrock_bearer` 用 `AWS_BEARER_TOKEN_BEDROCK` 或配置的 `credential_env` 发送 Bearer。SigV4 使用现有依赖实现 HMAC-SHA256/SHA-256，并用 AWS 官方测试向量校验；不引入 AWS SDK。
- 不实现 AWS 凭据链、SSO 或自动刷新；环境变量缺失时在发请求前返回 `MissingCredential`。

Azure OpenAI 不新增协议：使用 `openai_chat` 或 `openai_responses` 协议，由 `azure_openai` 预设根据 `options` 的 `resource`（或显式 `base_url`）、`deployment`、`api_version` 构造官方部署 URL；`auth` 为 `api_key`（`api-key` 头）或 `bearer`（Entra ID 访问令牌，从 `credential_env` 读取，令牌刷新由外部完成）。Google Vertex AI 使用 `gemini` 协议，由 `vertex` 预设根据 `options` 的 `project`、`location` 构造官方 `projects/.../locations/.../publishers/google/models/...:generateContent` URL，`auth` 为 `bearer`，访问令牌从 `credential_env`（默认 `GOOGLE_ACCESS_TOKEN`）读取。两者都要求对应选项完整，缺项报配置错误。

认证模式与请求头、凭据来源、适用协议的固定对应关系如下（预设可以覆盖默认认证模式，但不能改变头部格式）：

| `auth` 模式 | 生成的认证头 | 凭据来源 | 允许协议 | 说明 |
|---|---|---|---|---|
| `bearer` | `Authorization: Bearer <token>` | `credential_env` 指定变量 | `anthropic`、`openai_chat`、`openai_responses`、`gemini` | `openai_chat`/`openai_responses` 默认；Azure Entra、Vertex 使用此模式 |
| `x_api_key` | `x-api-key: <key>` | `credential_env` 指定变量 | `anthropic` | `anthropic` 协议默认 |
| `api_key` | `api-key: <key>` | `credential_env` 指定变量 | `openai_chat`、`openai_responses` | Azure OpenAI 默认 |
| `x_goog_api_key` | `x-goog-api-key: <key>` | `credential_env` 指定变量 | `gemini` | Gemini 开发者 API 默认 |
| `bedrock_sigv4` | `Authorization: AWS4-HMAC-SHA256 ...`、`X-Amz-Date`、可选 `X-Amz-Security-Token` | `AWS_ACCESS_KEY_ID`、`AWS_SECRET_ACCESS_KEY`、可选 `AWS_SESSION_TOKEN` | `bedrock_converse` | `bedrock_converse` 默认；不使用 `credential_env` |
| `bedrock_bearer` | `Authorization: Bearer <token>` | `credential_env`（默认 `AWS_BEARER_TOKEN_BEDROCK`） | `bedrock_converse` | Bedrock API Key 认证 |
| `none` | 不发送认证头 | 不读取凭据变量 | `anthropic`、`openai_chat`、`openai_responses`、`gemini` | 只用于明确无需认证的端点；`ollama`/`lmstudio` 预设默认 |

`auth` 与协议不匹配、`credential_env` 缺失或指向未设置的变量、SigV4 缺少必需 AWS 变量时，都在发送请求前报错，错误只包含字段名或变量名。

### 3. 内置供应商预设是带来源的数据表

预设不是协议适配器，只是解析默认值和端点规则的数据。每个预设至少声明：

- 规范 `vendor` slug、显示名、别名；
- 支持的 `protocol` 列表和默认协议；
- 每个协议的官方 base URL（需要区域时列出允许的区域和对应 URL，不拼接任意用户输入）；
- 默认 `credential_env`、默认 `auth`、认证所需环境变量规则；
- 必填/可选的 `options` 键及允许值；
- 官方文档来源 URL 与核验日期。

首批覆盖目标：`anthropic`、`openai`、`google`（别名 `gemini`）、`deepseek`、`qwen`（别名 `dashscope`）、`zhipu`（别名 `zai`/`glm`）、`moonshot`（别名 `kimi`）、`minimax`、`volcengine`（别名 `ark`）、`stepfun`、`xai`、`mistral`、`groq`、`openrouter`、`together`、`fireworks`、`siliconflow`、`azure_openai`、`vertex`、`aws_bedrock`、`ollama`、`lmstudio`。调研已核实部分官方地址（例如百炼 `https://dashscope.aliyuncs.com/compatible-mode/v1` 与 `/apps/anthropic`、智谱 `https://open.bigmodel.cn/api/paas/v4`、`/api/v1`、`/api/anthropic`、火山方舟 `https://ark.cn-beijing.volces.com/api/v3` 与 `/api/compatible`）；其余预设的端点、默认协议、凭据变量名必须在实现任务中逐个对照官方文档核验并记录来源和日期，未核验不得凭记忆填入。预设只提供默认模型（若有官方依据），不编造模型能力、上下文窗口或价格。

下表锁定首批 22 个预设的协议、默认认证、默认凭据变量和选项；“按协议默认”指上表中该协议的默认认证模式，`*` 表示默认协议。端点核验状态只说明当前掌握的证据，未核实项在实现任务中先核对官方文档再写入数据表，核验不通过则不加入预设。

| 预设 slug（别名） | 支持协议（`*` 为默认） | 默认认证 | 默认凭据环境变量 | 选项 | 端点核验状态 |
|---|---|---|---|---|---|
| `anthropic` | `anthropic*` | 按协议默认 | `ANTHROPIC_API_KEY` | 无 | 官方端点已有，实现时记录来源与日期 |
| `openai` | `openai_chat*`、`openai_responses` | 按协议默认 | `OPENAI_API_KEY` | 无 | 官方端点已有，实现时记录来源与日期 |
| `google`（`gemini`） | `gemini*` | 按协议默认 | `GEMINI_API_KEY` | 无 | 官方端点已有，实现时记录来源与日期 |
| `deepseek` | `openai_chat*` | 按协议默认 | `DEEPSEEK_API_KEY` | 无 | 官方端点已有；如官方另有 Anthropic 兼容端点，核验后加入协议列表 |
| `qwen`（`dashscope`） | `openai_chat*`、`anthropic` | 按协议默认 | `DASHSCOPE_API_KEY` | 无 | 已核实兼容模式与 Anthropic 兼容路径；区域站点实现时核验 |
| `zhipu`（`zai`、`glm`） | `openai_chat*`、`anthropic` | 按协议默认 | `ZHIPU_API_KEY` | 无 | 已核实 v4、v1、Anthropic 兼容路径；默认变量名实现时以官方文档为准 |
| `moonshot`（`kimi`） | `openai_chat*` | 按协议默认 | `MOONSHOT_API_KEY` | 无 | 待核验；如官方另有 Anthropic 兼容端点，核验后加入 |
| `minimax` | `openai_chat*` | 按协议默认 | `MINIMAX_API_KEY` | 无 | 待核验；如官方另有 Anthropic 兼容端点，核验后加入 |
| `volcengine`（`ark`） | `openai_chat*`、`anthropic` | 按协议默认 | `ARK_API_KEY` | 无 | 已核实 `/api/v3` 与 `/api/compatible`；认证方式实现时核验 |
| `stepfun` | `openai_chat*` | 按协议默认 | `STEPFUN_API_KEY` | 无 | 待核验；如官方另有 Anthropic 兼容端点，核验后加入 |
| `xai` | `openai_chat*` | 按协议默认 | `XAI_API_KEY` | 无 | 待核验 |
| `mistral` | `openai_chat*` | 按协议默认 | `MISTRAL_API_KEY` | 无 | 待核验 |
| `groq` | `openai_chat*` | 按协议默认 | `GROQ_API_KEY` | 无 | 待核验 |
| `openrouter` | `openai_chat*` | 按协议默认 | `OPENROUTER_API_KEY` | 无 | 待核验；路由标识头走 `headers` |
| `together` | `openai_chat*` | 按协议默认 | `TOGETHER_API_KEY` | 无 | 待核验 |
| `fireworks` | `openai_chat*` | 按协议默认 | `FIREWORKS_API_KEY` | 无 | 待核验 |
| `siliconflow` | `openai_chat*` | 按协议默认 | `SILICONFLOW_API_KEY` | 无 | 待核验 |
| `azure_openai` | `openai_chat*`、`openai_responses` | `api_key`（可显式改 `bearer`） | `AZURE_OPENAI_API_KEY`；`bearer` 时由 `credential_env` 指定 | `resource` 或显式 `base_url`、`deployment`、`api_version` | 端点模板和 `api_version` 白名单实现时核验 |
| `vertex` | `gemini*` | `bearer` | `GOOGLE_ACCESS_TOKEN` | `project`、`location` | 端点模板实现时核验 |
| `aws_bedrock` | `bedrock_converse*` | `bedrock_sigv4`（可显式改 `bedrock_bearer`） | `AWS_ACCESS_KEY_ID`、`AWS_SECRET_ACCESS_KEY`、可选 `AWS_SESSION_TOKEN`；`bedrock_bearer` 用 `AWS_BEARER_TOKEN_BEDROCK` | `region` | 端点规则与 SigV4 实现时用官方测试向量核验 |
| `ollama` | `openai_chat*` | `none` | 无 | 无；可显式 `base_url` 覆盖为其他回环地址 | 本地默认 `http://localhost:11434/v1`，实现时核验 |
| `lmstudio` | `openai_chat*` | `none` | 无 | 无；可显式 `base_url` 覆盖为其他回环地址 | 本地默认 `http://localhost:1234/v1`，实现时核验 |

未知 `vendor` 或 `custom` 预设允许任意协议（含新增协议）配合显式 `base_url`；未设置 `protocol` 的自定义供应商拒绝。没有匹配预设的模型元数据保持未知，除非用户在 `models` 中显式声明。

替代方案是像 OpenCode/MiMo 一样按 npm 包名动态加载适配器：会引入动态加载、第三方 SDK 和依赖供应链风险，违背 ADR-0004 自研协议层和单二进制约束，否决。替代方案是给每个供应商写独立配置文件：与 ADR-0031 的统一 JSON 配置和未知字段校验冲突，否决。

### 4. JSON 配置扩展与解析规则

在现有配置结构上增加三个字段，保留 `vendor`、`protocol`、`model`、`base_url`、`credential_env`、`models`、`review` 及现有 section：

```json
{
  "vendor": "qwen",
  "protocol": "openai_chat",
  "model": "qwen-plus",
  "auth": "bearer",
  "credential_env": "DASHSCOPE_API_KEY",
  "headers": { "X-Title": "dilu" },
  "models": {
    "qwen/qwen-plus": { "context_window": 131072 }
  }
}
```

云厂商示例：

```json
{
  "vendor": "azure_openai",
  "protocol": "openai_chat",
  "model": "gpt-4o",
  "credential_env": "AZURE_OPENAI_API_KEY",
  "options": {
    "resource": "my-resource",
    "deployment": "gpt-4o",
    "api_version": "2024-10-21"
  }
}
```

```json
{
  "vendor": "vertex",
  "protocol": "gemini",
  "model": "gemini-2.5-pro",
  "credential_env": "GOOGLE_ACCESS_TOKEN",
  "options": { "project": "my-project", "location": "us-central1" }
}
```

```json
{
  "vendor": "aws_bedrock",
  "protocol": "bedrock_converse",
  "model": "anthropic.claude-sonnet-4-5-20250929-v1:0",
  "auth": "YOUR_API_KEY",
  "options": { "region": "us-east-1" }
}
```

自定义供应商示例：

```json
{
  "vendor": "my-gateway",
  "protocol": "openai_chat",
  "model": "my-model",
  "base_url": "https://llm.example.com/v1",
  "credential_env": "MY_GATEWAY_KEY",
  "auth": "bearer"
}
```

字段规则：

- `vendor`：小写 slug；不合法格式直接报错。内置 slug 使用预设；未知 slug 走自定义规则。
- `protocol`：上述五个规范值及兼容别名；未知值报错。
- `auth`：`bearer`、`x_api_key`、`api_key`、`x_goog_api_key`、`bedrock_sigv4`、`bedrock_bearer`、`none`；缺省由协议/预设决定；与协议不匹配或与 `credential_env` 缺失冲突时报错。`none` 只用于明确不需要认证的端点，显式写出即可，不自动猜测。
- `base_url`：覆盖预设官方端点或为自定义端点指定完整基础 URL；不带末尾斜杠归一化；不得含用户信息、查询串或片段；协议适配器在基础 URL 后追加固定路径，不拼接未校验的路径片段。Azure 部署名、Vertex 项目/区域等只从 `options` 白名单构造，不从 URL 拼接。
- `credential_env`：环境变量名，不是密钥值；未设置时使用预设默认变量名；值缺失、空串或仅空白时在启动/发请求前返回 `MissingCredential`，错误只含变量名。
- `options`：字符串到字符串的映射，只接受当前预设/协议声明且合法的键（`region`、`project`、`location`、`deployment`、`api_version`、`resource` 等）；未知键、缺失必填键、非法值均报配置错误。选项值只用于白名单端点构造，不写入日志或会话。
- `headers`：可选的非认证 HTTP 头映射，用于 `X-Title`、`HTTP-Referer` 等路由/标识头；禁止 `authorization`、`proxy-authorization`、`x-api-key`、`api-key`、`x-goog-api-key`、`x-amz-date`、`x-amz-security-token` 等认证或签名头（认证只能由 `auth` + `credential_env` 控制）；拒绝换行/控制字符和超长值；头值不写入日志。
- `models`：键为 `"<vendor>/<model>"`，兼容旧键映射；用户显式声明的能力（含图片输入）和上下文窗口覆盖预设和内置目录，未声明的字段保持未知；价格元数据只能来自带官方来源和核验日期的内置条目，配置里不提供价格覆盖字段，出现即按未知字段拒绝。
- `review`：复用同一供应商解析器、预设、认证和端点校验，不允许另一套简化规则。

### 5. 端点安全策略

这是对现有“自定义端点只允许回环”规格的有意修改，实现阶段必须新增 ADR（`docs/adr/0032-full-provider-support.md`）记录理由与翻转条件：

- 内置预设的默认端点固定：托管供应商为官方 HTTPS URL，本地运行时预设（`ollama`、`lmstudio`）为固定回环 HTTP URL；用户不配置 `base_url` 时不能改主机；预设端点更新需要修改数据表并附官方来源。
- 用户显式配置的 `base_url` 允许 HTTPS（任何主机），但必须通过 URL 校验：拒绝 `http://` 非回环地址、拒绝 URL 内嵌用户名/密码、拒绝查询串和片段、拒绝空主机；HTTP 只允许 `localhost`、`127.0.0.1`、`::1` 等回环地址。
- 凭据只在端点校验通过后加入请求头；认证头由 `auth` 模式生成，`headers` 不能覆盖；禁止把凭据放进 URL、查询参数、路径或错误文本。
- 继续禁用重定向（`max_redirects(0)`）、限制响应 16 MiB、保持 60 秒超时和系统 TLS 证书校验；请求失败不自动切换到其他端点、供应商或模型。
- 这是有意的安全边界变化：用户显式配置远程 HTTPS 端点意味着信任该端点接收其凭据，但传输必须加密且用户必须显式写出地址；不提供隐式端点发现或凭据自动探测。

### 6. 模型元数据、价格与事件兼容

- 内置 `catalog.rs` 与 `pricing.rs` 改以 `(vendor, model)` 匹配；同一供应商通过不同协议访问同一模型时元数据和价格一致；别名不自动继承价格，自定义端点/自定义供应商默认未知，能力和上下文窗口可由用户在 `models` 中显式声明，价格只能来自官方来源条目。
- 预设不自动附带模型价格或能力；价格条目继续要求官方来源、核验日期、币种和计费条件，过期/条件缺失保持未知（见 `usage-cost-estimation`）。
- 事件、trace、TUI 用量摘要：保留现有 `provider_id` 字符串字段兼容，值为规范 vendor slug；新增可选 `protocol` 字段记录协议。旧事件没有 `protocol` 时仍可读，不回溯改写。会话 journal 的 provider 字符串使用 vendor slug，模型字符串不变，不改变会话格式版本。
- `SessionInfo` 和 TUI 展示使用 vendor + model，不把协议当成供应商名称；错误提示区分“供应商不支持该协议”“协议不支持该能力”“端点无效”“凭据缺失”。

### 7. 运行时解析与失败时机

- 启动时（进入 TUI 或 headless 运行前）完成配置解析、预设/自定义组合校验、选项校验、端点校验和凭据存在性检查；失败返回带字段路径的配置错误，不输出凭据值。
- 运行时每次请求仍由适配器校验协议能力（例如未来协议无法表示图片）并返回 `UnsupportedCapability`；网络/HTTP 错误沿用现有 `ProviderError` 分类。
- 配置错误与网络错误分离：配置错误不进入重试或回退；`ProviderHttpClient` 仍不重定向、不自动重试。
- 保留现有 `review` 与摘要 provider 的独立配置解析；如果 `review` 未配置则沿用当前行为，不因新增预设改变默认值。

### 8. 实施顺序与兼容

1. 写 ADR-0032 并更新 ADR 索引，明确取代 ADR-0031 中固定供应商枚举与自定义端点仅允许回环的相关条款及端点安全策略变化；同步本变更的规格。
2. 核心身份重构：`VendorId`/`ProtocolId`、`Provider` trait、`ModelRegistry`、价格/事件调用点迁移；保持旧配置别名和旧事件可读测试。
3. 端点/认证校验与协议注册表；先迁移四个已有协议，确保文本与图片请求体逐字节兼容（与 `add-image-input` 协同）。
4. 新增 Bedrock Converse 适配器与 SigV4 签名，补请求/响应/认证/错误测试。
5. 增加供应商预设表与官方来源核验；逐个供应商添加预设测试和配置解析测试。
6. 扩展配置 schema、`options`/`headers`/`auth` 解析、启动错误与文档；最后运行 `make check` 和 `openspec validate --all --strict`。
7. 回退策略：本变更不改会话格式；如回退代码，旧配置别名仍由旧版本识别（旧版本不支持的新预设/远程 HTTPS 自定义端点会被拒绝并提示，不会静默回退到其他端点）。端点安全策略变更需通过新 ADR 翻转，不靠隐藏开关绕过。

## Risks / Trade-offs

- [放开远程 HTTPS 自定义端点会改变现有安全契约] → 用显式配置 + HTTPS + 禁止 URL 凭据/重定向 + 认证头白名单约束；写 ADR 记录，所有拒绝路径加测试；不提供隐式发现。
- [供应商预设的官方端点或凭据变量可能变化] → 预设条目强制记录官方来源与核验日期；测试覆盖默认端点；文档说明更新流程；不凭记忆填地址。
- [Bedrock SigV4 实现复杂且容易签错] → 使用 AWS 官方测试向量做单元测试；签名范围限定 Converse 所需最小头；失败返回类型化错误，不泄露 secret；支持 Bearer 作为替代路径。
- [供应商数量多导致配置表面膨胀] → 预设只提供默认值，用户配置字段保持少量固定字段；未知字段和非法选项严格报错；模型能力不自动猜测。
- [与 `add-image-input` 的模型能力、协议图片序列化改动重叠] → 只在 `model-providers` 规格上有重叠，实现前对齐 `add-image-input` 的图片能力声明与拒绝场景；身份重构保持 `ModelCapability::ImageInput` 和图片内容块语义不变；新增 Bedrock Converse 适配器原生支持图片内容块（按 Converse 的 image 块格式序列化并沿用图片输入契约的格式和大小校验），不拒绝、不静默丢图。
- [云厂商选项（区域、部署、项目）拼接 URL 可能注入] → 选项只允许白名单值或经校验的安全字符，不能改变主机；自定义 `base_url` 不接受查询串；所有端点构造有单测覆盖。

## Migration Plan

1. 发布前：新增 ADR-0032 并明确取代 ADR-0031 中固定供应商枚举和自定义端点仅回环的条款；把本变更的 `model-providers` 规格 delta 与 `add-image-input` 的对应 delta 对齐，确认图片输入能力声明、拒绝场景、模型元数据覆盖和 Bedrock Converse 图片行为在合并后无冲突。
2. 代码迁移：先完成身份/注册表/价格/事件兼容层并保持全部现有测试通过，再启用新配置字段和预设；每一步保持旧配置可解析（旧别名映射到新身份）。
3. 文档迁移：README、配置说明、安全模型、ROADMAP 更新为新字段和预设列表；保留旧字段别名说明和弃用提示，不保留隐式环境变量兼容层（ADR-0031 已决定）。
4. 验收：`cargo test --workspace --locked`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`make check`、`openspec validate --all --strict`；用本地 mock HTTP 服务覆盖每个协议和认证模式，真实云服务凭据只做可选人工冒烟，不写入仓库或测试。

## Open Questions

无。供应商预设清单在实现时按官方文档逐个核验；若某供应商没有可核验的官方端点或协议，则不加入预设，保留自定义配置路径，不猜测。
