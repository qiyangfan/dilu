# ADR-0032：供应商字符串身份、多协议预设与显式远程端点

- 状态：已接受（2026-12-31）
- 依据：宪法 Article 1（模型中立、配置驱动）、Article 2（安全面 fail closed）、Article 3（密钥只从环境变量读取，不写入配置文件）；ADR-0004（协议层对等）、ADR-0031（JSON 配置与供应商/协议拆分）；`openspec/changes/add-full-provider-support/`

## 决策

**供应商身份改为校验后的字符串 slug，协议显式枚举，二者解耦。** `VendorId` 只接受 `[a-z0-9][a-z0-9_-]*`，任何合法 slug 都可作为自定义供应商；`ProtocolId` 固定为 `anthropic`、`openai_chat`、`openai_responses`、`gemini`、`bedrock_converse`；`AuthMode` 固定七种模式。`Provider` 暴露 `vendor()`、`protocol()`、`default_model()`，不再用固定 `ProviderId` 枚举同时表达供应商和协议。模型目录、价格与能力按 `(vendor, model)` 精确匹配，未知保持未知；协议只决定序列化、端点与认证方式。

**内置预设是带来源和核验日期的数据表，协议适配器与供应商品牌分离。** 首批 22 个预设（`anthropic`、`openai`、`google`、`deepseek`、`qwen`、`zhipu`、`moonshot`、`minimax`、`volcengine`、`stepfun`、`xai`、`mistral`、`groq`、`openrouter`、`together`、`fireworks`、`siliconflow`、`azure_openai`、`vertex`、`aws_bedrock`、`ollama`、`lmstudio`）声明别名、支持协议、默认协议/认证/凭据变量、端点规则、选项白名单、文档来源与核验日期。预设不附带未核验的模型能力或价格。旧配置别名（如 `gemini`、`openai-compatible`、`dashscope`、`ark`、`bedrock`）继续接受并规范化。

**自定义供应商允许显式远程 HTTPS 端点；这是对 ADR-0031“自定义端点仅回环”的有意调整。** `base_url` 必须是 HTTPS（任意主机）或回环 HTTP，拒绝 userinfo、query、fragment、空主机与非法字符。预设固定端点与用户覆盖端点分别校验；显式 `vendor` + `protocol` 不在预设支持列表时必须提供 `base_url`，只设置 `protocol` 时按标准供应商推导。HTTP 客户端对远程 HTTPS 与回环 HTTP 都禁用重定向、限制 16 MiB 响应、60 秒超时、使用系统 TLS 校验，请求失败不自动回退供应商、端点或模型。

**认证集中在适配器/HTTP 层，凭据只从环境变量读取。** 支持 `bearer`、`x_api_key`、`api_key`、`x_goog_api_key`、`bedrock_sigv4`、`bedrock_bearer`、`none`；`auth` 与协议不匹配、凭据变量缺失/空白、SigV4 缺少必需 AWS 变量都在发请求前拒绝，错误只含字段名或变量名。`headers` 只允许非认证路由头，拒绝覆盖认证头、控制字符与超长值；日志、错误、trace 不含凭据或头值。

**云厂商端点选项先校验再构造。** Azure OpenAI 用 `resource` 或显式 `base_url`、`deployment`、`api_version` 构造官方部署 URL；Vertex AI 用 `project`、`location` 构造官方端点；Bedrock 用 `region` 构造区域端点。选项缺失或非法在启动前报错，未校验值不进入主机或路径。

**Bedrock Converse 走自研适配器与 SigV4。** 请求映射 system、messages、toolConfig、inferenceConfig，响应映射文本、toolUse、usage 与错误；图片按已有图片输入契约原生序列化为 Converse 图片块，不静默丢图。SigV4 用现有依赖（不引入 AWS SDK 或新 HTTP/TLS/加密 crate）实现 CanonicalRequest、StringToSign、派生密钥与三组认证头，并用 AWS 官方测试向量校验。不实现 AWS 凭据链、SSO 或自动刷新。

## 理由

- 供应商是按品牌变化的无穷集合，协议是有限线上格式；固定枚举每接一个兼容端点就要改枚举和匹配分支，无法覆盖长尾，也表达不了“任意厂商 + 同一协议”。字符串 slug + 显式协议让预设和自定义供应商共用同一套解析与适配器。
- 只允许回环自定义端点会挡住企业代理、自建网关、私有部署和 Azure/Vertex/Bedrock 等官方远程端点；远程 HTTPS + 系统 TLS + 禁重定向 + 响应上限已提供基础边界，继续死守回环让“配置驱动”名不副实。默认凭据仍只从环境变量读取，远程端点不能自带 URL 内密钥或任意认证头。
- 预设数据带文档来源与核验日期，避免凭记忆编造端点和能力；未知供应商/协议/模型能力明确报错或保持未知，符合诚实与 fail closed。
- 云选项白名单和预校验把用户输入限制在枚举或合法段内，避免路径/主机注入。

## 被否决的备选

- **继续扩展 `ProviderId` 枚举**：每加厂家就要改身份、注册、配置、测试多处 match，无法覆盖任意兼容端点；否决。
- **所有供应商都按 OpenAI 兼容处理**：丢失 Anthropic/Gemini/Bedrock 的工具调用、缓存、思考签名和 usage 差异；否决。
- **保留自定义端点仅回环**：挡住合法企业代理、私有网关与云官方远程端点，安全收益可用 HTTPS/系统 TLS/禁重定向/凭据隔离替代；否决。
- **按模型名或 URL 猜协议**：隐式猜测会把请求发到错误格式并提供混淆行为；否决，协议必须显式。
- **把凭据或认证头值写进 JSON 配置**：违反 Article 3 并扩大泄露面；否决，配置只保存环境变量名，`headers` 拒绝认证头。
- **引入官方 AWS SDK/第三方 AI SDK 处理 SigV4 与协议**：增加依赖、体积与供应链面，与本仓自研协议层和单二进制目标不符；否决。
- **自动发现模型列表、云凭据链、OAuth 登录、故障转移**：超出本轮范围且改变可解释性；否决，留待单独 ADR。

## 翻转触发条件

- 若后续需要 OAuth 授权码/设备码、SSO、云实例元数据凭据链或自动刷新，先新增 ADR 定义凭据存储与刷新边界，不在解析器里隐式读取。
- 若自研 SigV4 在真实 AWS 兼容端点出现无法覆盖的签名差异或维护成本明显超过收益，再用新 ADR 评估引入 AWS SDK 或独立签名 crate 的取舍。
- 若需要按命名 profile 切换多套供应商、自动故障转移或代理 UI，再设计命名 profile/路由层，不在此模型里硬塞。
- 若平台或代理需要自定义远程 HTTP（非回环）且能提供等价传输安全机制，先单独评估显式开关和风险说明。

## 后果与取代关系

- `ProviderId` 从供应商身份移除；新增 `VendorId`、`ProtocolId`、`AuthMode`、统一解析模块、五协议注册表、Bedrock Converse 适配器与 SigV4。
- `crates/dilu/src/config.rs` 支持 `vendor`/`protocol`/`base_url`/`credential_env`/`auth`/`options`/`headers`、未知字段校验与 review provider；事件、trace、TUI 供应商标识为 vendor slug，协议单独展示，会话格式版本不变。
- 本文取代 ADR-0031 中“`vendor` 固定为 `anthropic`/`openai`/`gemini`/`deepseek`/`custom` 枚举”和“`base_url` 仅允许本机回环地址”两处条款；ADR-0031 关于 JSON 配置、移除普通 `DILU_*` 变量、凭据只存环境变量名和供应商/协议拆分的决策继续有效。
- 旧配置别名与旧事件仍可读；显式远程 HTTPS 自定义端点成为正式支持能力，文档与安全模型同步更新。
