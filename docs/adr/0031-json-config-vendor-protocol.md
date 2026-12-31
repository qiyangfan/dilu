# ADR-0031：运行配置改为 JSON 配置文件，拆开供应商与协议

- 状态：已接受（2026-12-30）；固定供应商枚举与自定义端点仅回环条款由 ADR-0032 取代
- 依据：宪法 Article 1（配置驱动、模型中立）、Article 3（密钥只从环境变量读取，不写入配置文件）、Article 8（诚实，不猜测配置）；ADR-0004（四协议对等）；配置系统调研（2026-12-30，见 `openspec/changes/add-config-system/proposal.md`）

## 决策

**运行配置只从 JSON 配置文件读取。** 默认路径为 macOS 的 `~/Library/Application Support/dilu/config.json`、Linux 的 `$XDG_CONFIG_HOME/dilu/config.json`（未设置时为 `~/.config/dilu/config.json`）、Windows 的 `%APPDATA%\dilu\config.json`；`--config PATH` 可覆盖路径，`DILU_CONFIG` 不再生效。配置文件不存在时按空配置处理，仍必须配置 `vendor` 或 `protocol`，其余字段使用默认值；读取失败、JSON 非法、未知顶层或 section 字段均拒绝启动。

**模型接入拆成“供应商”和“协议”两个独立字段（供应商枚举范围与端点规则已被 ADR-0032 取代）。** `vendor` 表示模型供应商（`anthropic`、`openai`、`gemini`、`deepseek`、`custom`），`protocol` 表示通信协议（`anthropic`、`openai_chat`、`openai_responses`、`gemini`）。同时设置时协议必须属于该供应商支持的协议；只设置 `vendor` 时使用该供应商的默认协议；只设置 `protocol` 时按协议推导供应商并可使用官方端点或本机回环 `base_url`。`Provider` 契约提供 `vendor`、`protocol`、`default_model`，不再要求每个供应商实现绑定一个固定协议。

**普通 `DILU_*` 配置环境变量全部移除，环境只保留凭据和少量放行项。** 凭据通过供应商默认环境变量（`ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY`、`DEEPSEEK_API_KEY`）或配置的 `credential_env` 读取；`DILU_TUI_STATUS`、`DILU_LANG`、`DILU_USER_QUESTION_*`、`DILU_COMPAT_CLAUDE`、`DILU_SANDBOX`、`DILU_EGRESS_ALLOW`、`DILU_CODE_MODE`、`DILU_CONTEXT_*`、`DILU_SUMMARY_EXECUTOR`、`DILU_GUARD_*`、`DILU_LSP_SERVER`、`DILU_SESSION_FILE`、`DILU_APPROVAL_*`、`DILU_REVIEW_*`、`DILU_MCP_*`、`DILU_AGENT_PROMPTS_DIR` 均不再被读取。`DILU_LANG` 改为配置 `tui.language` 与命令行 `--lang`，状态栏密度改为配置 `tui.status_mode` 与命令行 `--status`；TUI 只接受注入的偏好，不直接读取环境。

**敏感配置不允许通过命令行参数传入。** `--config` 只指定文件路径；配置里只保存 `credential_env` 变量名，不保存密钥值。审批、问题等待、压缩守护、MCP、模型能力覆盖和独立审批模型全部放进同一份配置，避免分散在多个文件和多个环境变量里。

## 理由

- 之前 provider 选择依赖 `DILU_PROVIDER` 的字符串值同时表达供应商和协议，`openai-chat` / `openai-responses` / `openai-compatible` 被当成并列 provider，导致“供应商”和“协议”概念混在一起；拆分后模型中立和四协议对等更清楚。
- 几十个 `DILU_*` 环境变量没有统一的发现、校验和帮助入口，用户只能靠文档和源码猜；一份 JSON 配置可以用规格、ADR 和启动错误统一说明，未知字段也能明确报错。
- 密钥仍然只从环境变量读取，不进入配置文件，符合宪法 Article 3；普通配置项不再被环境变量隐式覆盖，排查“为什么行为和配置文件不一样”更容易。
- TUI 渲染路径不再读取环境变量，测试可以注入偏好，不依赖修改进程全局环境。

## 被否决的备选

- **继续用 `DILU_*` 环境变量作为唯一配置**：每个配置项一个变量，没有统一 schema、默认值和未知项校验，且与“配置驱动”的三立场不一致；否决。
- **配置文件与环境变量并存、环境变量覆盖文件**：会出现两套配置源和隐式优先级，旧变量残留时行为难预测；否决，环境只保留凭据和放行项。
- **把 API key 写进配置文件**：密钥落盘扩大泄露面，违反 Article 3；否决，配置只保存变量名。
- **把 `vendor` 和 `protocol` 合并成单一 provider 字符串**：无法表达“同一协议接不同兼容端点”和“同一供应商支持多协议”，又回到现在的概念混淆；否决。
- **引入 TOML/YAML 配置并新增解析依赖**：JSON 已有 `serde_json`，配置结构简单，新增格式和依赖收益不足；否决。
- **保留旧 `DILU_*` 变量兼容层**：会让两套配置长期共存、增加测试和维护成本；项目尚未发布稳定版，直接切换并记录迁移说明；否决。

## 翻转触发条件

- 若配置文件需要表达复杂表达式、注释或环境变量插值，且 JSON 明显不够用，再评估是否引入 TOML/YAML 或模板机制。
- 若未来需要为不同项目或不同会话同时切换多套配置，再引入命名 profile 与配置继承；当前只支持单文件和 `--config`。
- 若发布稳定版后必须兼容旧 `DILU_*` 变量，再单独设计一次性迁移提示和兼容层，不在本 ADR 中预先保留。

## 后果

- `crates/dilu/src/config.rs` 改为 JSON 配置文件加载与校验，新增 `vendor`/`protocol` 解析、`review`、`models`、`mcp_servers`、`tui`、`compression`、`guard`、`approval`、`user_question` 等 section。
- `Provider` trait 新增 `vendor`、`protocol`、`default_model`；`AgentLoop` 根据供应商与协议检查模型能力并校验图片输入。
- `crates/dilu/src/main.rs` 新增 `--config`、`--lang`、`--status`；移除所有 `std::env::var("DILU_*")` 配置读取；`runtime.rs` 和 `tui.rs` 接收注入的配置与偏好。
- 旧环境变量配置不再生效，升级时需要把配置写入 JSON 文件；凭据环境变量保持不变。
- 规格与文档同步更新；`docs/ROADMAP.md` 记录本次配置系统切换。
