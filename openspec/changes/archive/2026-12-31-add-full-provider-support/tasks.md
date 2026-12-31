# Tasks

## 1. 决策与契约同步

- [x] 1.1 新增 `docs/adr/0032-full-provider-support.md`，记录供应商/协议解耦、显式远程 HTTPS 自定义端点、云认证与 Bedrock 自研 SigV4 的取舍、被否决备选和翻转条件，明确取代 ADR-0031 中固定供应商枚举与自定义端点仅回环的相关条款，并更新 `docs/adr/README.md`。
- [x] 1.2 核对本变更与 `openspec/changes/add-image-input/`、`openspec/changes/slash-command-discovery/` 的 delta：确认 `add-image-input` 只改 `model-providers` 与图片输入语义，`slash-command-discovery` 的语言/状态栏与附件规则不改变模型能力声明与拒绝场景，并确认模型元数据覆盖和 Bedrock Converse 图片行为在合并后无冲突。
- [x] 1.3 更新 `docs/安全模型.md`、`docs/技术附录-安全与协议.md`、`docs/ROADMAP.md`、`README.md` 中的供应商、协议、端点安全、凭据和配置说明；明确记录这是对旧“自定义端点仅回环”规则的有意调整。

## 2. 核心身份与注册表重构

- [x] 2.1 在 `crates/dilu-core/src/lib.rs` 定义 `VendorId`（校验后的 slug 类型）、`ProtocolId` 枚举和 `AuthMode` 枚举，提供解析、规范化和显示；保留旧配置别名映射。
- [x] 2.2 把 `Provider` trait 改为暴露 `vendor()`、`protocol()`、`default_model()`，移除 `ProviderId` 作为供应商身份；迁移 `ModelRegistry`、`AgentLoop`、工具/子代理、事件、trace、TUI 和所有测试调用点。
- [x] 2.3 迁移 `crates/dilu-providers/src/catalog.rs` 和 `pricing.rs` 到 `(vendor, model)` 键，保持别名归一化与旧事件可读；为跨协议同一模型共享元数据/价格补测试。
- [x] 2.4 调整 `crates/dilu-providers/src/lib.rs` 导出和注册表构造，确保协议适配器与供应商预设/端点解析分离，不保留按模型名猜协议的路径。
- [x] 2.5 保持现有文本请求序列化、usage 归一化、图片输入能力校验和错误分类行为等价；迁移旧测试并补旧配置/旧事件兼容测试。

## 3. 端点、认证与安全校验

- [x] 3.1 新增统一的供应商配置解析模块（建议 `crates/dilu-providers/src/resolve.rs` 或 `dilu-core` 配置类型），定义 `ResolvedProviderConfig { vendor, protocol, endpoint, auth, options, default_model }` 和字段级错误类型。
- [x] 3.2 实现 `base_url` 校验：显式 HTTPS 任意主机、HTTP 仅回环、拒绝 userinfo/query/fragment、空主机、非法字符；保留 `validate_loopback_endpoint` 供本地协议端点使用，并区分预设固定端点与用户覆盖端点。
- [x] 3.3 实现认证模式：`bearer`、`x_api_key`、`api_key`、`x_goog_api_key`、`bedrock_sigv4`、`bedrock_bearer`、`none`；认证头生成集中在适配器/HTTP 层，凭据只从指定环境变量读取，缺失/空白 fail closed。
- [x] 3.4 实现 `headers` 校验：仅非认证路由头，拒绝认证头覆盖、控制字符和超长值；确保日志、错误、trace 不包含凭据或头值。
- [x] 3.5 确保 HTTP 客户端对远程 HTTPS 与回环 HTTP 都禁用重定向、限制 16 MiB、60 秒超时、系统 TLS 校验，且请求失败不自动回退供应商/端点/模型；补相应测试。
- [x] 3.6 实现 `options` 白名单校验与端点构造，禁止未校验值进入主机/路径；Azure、Vertex、Bedrock 选项缺失或非法时在启动前报错。

## 4. 协议适配器

- [x] 4.1 把 Anthropic Messages、OpenAI Chat Completions（含兼容/DeepSeek 路径）、OpenAI Responses、Gemini generateContent 重构为按 `ProtocolId` 注册的适配器，注入解析后的端点与认证，不改变现有请求/响应语义。
- [x] 4.2 新增 `crates/dilu-providers/src/bedrock_converse.rs`：实现 Converse 请求体（system、messages、toolConfig、inferenceConfig）、响应解析（文本、toolUse、usage）、错误映射和认证模式选择。
- [x] 4.3 实现 AWS SigV4 签名（CanonicalRequest、StringToSign、派生密钥、Authorization/X-Amz-Date/X-Amz-Security-Token），使用官方测试向量做单元测试；不引入 AWS SDK 或新依赖。
- [x] 4.4 为每个协议适配器补充文本、工具调用、usage（含零值/缺失）、HTTP 错误、超限响应和认证头测试；为 Bedrock 补请求/响应/工具/错误/认证测试。
- [x] 4.5 检查图片输入能力在五协议中的行为：已有四协议保持既定图片内容块；Bedrock Converse 原生序列化图片内容块（格式与大小沿用图片输入契约），补文本加图片顺序、格式校验和缺图能力拒绝测试，禁止静默丢图。

## 5. 供应商预设

- [x] 5.1 定义预设数据结构与校验：规范 slug、别名、支持协议、默认协议、官方端点、默认凭据变量、默认认证、选项规则、官方文档来源与核验日期。
- [x] 5.2 逐个对照官方文档核验并录入首批预设：`anthropic`、`openai`、`google`（别名 `gemini`）、`deepseek`、`qwen`（`dashscope`）、`zhipu`（`zai`/`glm`）、`moonshot`（`kimi`）、`minimax`、`volcengine`（`ark`）、`stepfun`、`xai`、`mistral`、`groq`、`openrouter`、`together`、`fireworks`、`siliconflow`、`azure_openai`、`vertex`、`aws_bedrock`、`ollama`、`lmstudio`；协议列表、默认认证和默认凭据变量以设计文档的设计表为基准，核验结果与设计表不一致时先更新设计表再实现；未核实端点的供应商不录入。
- [x] 5.3 实现预设解析与自定义供应商规则：未知 slug 必须显式协议和 `base_url`；显式 vendor+protocol 不在预设支持列表时必须有显式 `base_url`；只设置 protocol 时按文档规则推导标准供应商。
- [x] 5.4 为每个预设添加默认端点/认证/协议解析测试、未知/非法选项测试、官方端点来源核验记录检查；确保预设不附带未核验模型能力或价格。
- [x] 5.5 实现 Azure OpenAI、Vertex AI 的官方端点构造和认证测试（API key/Entra bearer、project/location、部署 URL 与 api-version）。

## 6. JSON 配置与运行时接入

- [x] 6.1 扩展 `crates/dilu/src/config.rs` 的 provider 配置结构与未知字段校验，支持 `auth`、`options`、`headers`，保持 `vendor`、`protocol`、`model`、`base_url`、`credential_env`、`models`、`review` 和旧别名兼容。
- [x] 6.2 接入 `ResolvedProviderConfig` 到 `build_provider`、review provider 构造和 `runtime` 启动路径；启动前完成供应商/协议/选项/端点/凭据校验，错误信息含字段路径且不泄露值。
- [x] 6.3 保持无 provider 选择时的 fail-closed、`DILU_*` 不覆盖配置、凭据只来自环境变量的既有行为；补自定义供应商、预设覆盖、云选项缺失、认证模式冲突、认证头覆盖、凭据缺失和 review 配置测试。
- [x] 6.4 调整事件、trace、TUI 用量/错误展示中的供应商标识为 vendor slug，协议单独展示（如适用）；保持旧事件/会话记录可读，不改变会话格式版本。

## 7. 文档与验证

- [x] 7.1 更新 `README.md`、配置示例和 ADR/安全文档，给出内置预设清单、字段说明、自定义供应商示例、Azure/Vertex/Bedrock 示例、迁移说明和安全边界；不写入真实凭据。
- [x] 7.2 运行 `cargo fmt --all --check`、`cargo clippy --workspace --all-targets --locked -- -D warnings`、`cargo test --workspace --locked`，补所有新增模块测试和回归测试。
- [x] 7.3 运行 `make check`（含 deny、gitleaks、文档链接、OpenSpec strict、actionlint）并修复全部失败。
- [x] 7.4 运行 `openspec validate add-full-provider-support --strict` 和 `openspec validate --all --strict`，确认 delta 与主规格合并无冲突。
- [x] 7.5 更新本任务清单勾选状态并在完成后报告验证命令与实际输出摘要；不执行提交或推送，除非用户明确要求。
