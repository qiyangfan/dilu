# 的卢 (dilu)

> 的卢马跃檀溪——坐骑驮人过河，harness 驮着模型干活。

**模型中立、安全优先、配置驱动**的开源 AI coding agent harness，核心用 Rust，发布形态是「一个原生可执行文件」的终端工具。

**状态**：立项完成，M0（可用核心）未开始。立项与调研文档见 [docs/](docs/)。

## 三立场

1. **模型中立**：不绑任何模型厂商。Anthropic / OpenAI / Gemini / 本地模型四类协议直连，自带密钥，你的模型随便换，harness 不换。
2. **安全优先**：系统级沙箱（三平台）、分级审批、决策审计、密钥路径隔离，从第一天是一等公民。安全模型诚实明写，不藏着掖着。
3. **配置驱动**：提示词、工具定义、审批策略、技能全部是数据文件，改动即时生效、可审计、可回滚。

## 路线

| 里程碑 | 内容 | 状态 |
|---|---|---|
| M0 | 可用核心：四协议直连、五件套工具、树形会话、基础压缩、TUI | 未开始 |
| M1 | 行业底线配置 12 条补齐（MCP、技能标准、子代理、hooks 等） | 未开始 |
| M2 | 三支柱立住：沙箱三平台、出口代理、哈希信任、审计流 | 未开始 |
| M3 | 生态与放大（服务器化、界面插件、记忆系统）——按用户增长启动 | 未开始 |

阶段判据与排序详见 [docs/ROADMAP.md](docs/ROADMAP.md)（只设闸门不设日期）。

## 本地启动

运行配置放在 JSON 文件里：默认读取 macOS 的 `~/Library/Application Support/dilu/config.json`、Linux 的 `$XDG_CONFIG_HOME/dilu/config.json`（或 `~/.config/dilu/config.json`）、Windows 的 `%APPDATA%\dilu\config.json`，也可以用 `dilu --config /path/to/config.json` 指定。配置文件不存在时按空配置处理，仍必须配置 `vendor` 或 `protocol`，其余字段使用默认值；未知字段会拒绝启动。环境变量只用于提供凭据和少量放行项，普通 `DILU_*` 配置环境变量不再生效。

```json
{
  "vendor": "gemini",
  "model": "gemini-3.5-flash-lite"
}
```

```sh
export GEMINI_API_KEY='你的 API key'
dilu
```

- `vendor` 是模型供应商标识（小写 slug，如 `anthropic`、`openai`、`deepseek`、`azure_openai`、`aws_bedrock`，也可自定义），`protocol` 是显式通信协议（`anthropic`、`openai_chat`、`openai_responses`、`gemini`、`bedrock_converse`）。二者解耦：供应商决定端点规则、默认协议、凭据变量、云选项与模型元数据，协议决定请求序列化与认证方式。旧配置中的供应商与协议别名（如 `gemini`、`openai-compatible`、`dashscope`、`ark`、`bedrock`）仍会规范化读取。
- 内置 22 个供应商预设：`anthropic`、`openai`、`google`、`deepseek`、`qwen`、`zhipu`、`moonshot`、`minimax`、`volcengine`、`stepfun`、`xai`、`mistral`、`groq`、`openrouter`、`together`、`fireworks`、`siliconflow`、`azure_openai`、`vertex`、`aws_bedrock`、`ollama`、`lmstudio`。只写 `vendor` 时使用其默认协议与官方端点；自定义供应商可写 `vendor` + `protocol` + `base_url`，也可只写已知 `protocol` 推导标准供应商。端点允许远程 HTTPS，或仅指向本机回环地址的 HTTP；拒绝 URL 内凭据、查询串、片段和非法字符。HTTP 请求禁用重定向、限制 16 MiB 响应与 60 秒超时，并使用系统 TLS 校验。
- 不写 `model` 时，内置目录有默认模型的供应商会使用默认值，其他供应商必须显式配置。模型目录、价格与能力按 `(vendor, model)` 匹配；未知能力保持未知。
- 凭据只从环境变量读取，配置里只写变量名 `credential_env`（默认按预设，如 `ANTHROPIC_API_KEY`、`OPENAI_API_KEY`、`GEMINI_API_KEY`、`DEEPSEEK_API_KEY`、`AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_SESSION_TOKEN`）。认证模式 `auth` 支持 `bearer`、`x_api_key`、`api_key`、`x_goog_api_key`、`bedrock_sigv4`、`bedrock_bearer`、`none`；不匹配协议、缺少凭据或在发请求前校验失败会直接报错。`headers` 可用于自定义非认证路由头，但禁止覆盖认证头、控制字符与超长值；日志和错误不输出凭据或头值。
- 云厂商选项通过 `options` 对象提供：Azure OpenAI 需 `resource`（或显式 `base_url`）、`deployment`、`api_version`；Vertex 需 `project`、`location`；Bedrock 需 `region`。选项先校验后构造端点，缺失或非法值在启动前报错；未知字段也拒绝。
- 旧配置的固定枚举/仅回环条款已由 ADR-0032 取代；字段、预设来源与安全边界详见 `docs/adr/0032-full-provider-support.md`、`docs/安全模型.md` 与规格文档。示例（凭据留在环境变量）：

```json
{
  "protocol": "openai_chat",
  "vendor": "custom",
  "base_url": "https://gateway.example.com/v1",
  "credential_env": "GATEWAY_API_KEY",
  "auth": "bearer",
  "model": "your-model",
  "headers": { "X-Team": "platform" }
}
```

```json
{
  "vendor": "azure_openai",
  "protocol": "openai_chat",
  "credential_env": "AZURE_OPENAI_API_KEY",
  "model": "your-deployment-model",
  "options": {
    "resource": "my-resource",
    "deployment": "my-deployment",
    "api_version": "2024-10-21"
  }
}
```

- 其他配置项见 `docs/adr/0031-json-config-vendor-protocol.md` 与规格文档；`review` 可配置独立的审批模型，`models` 可覆盖模型能力，`mcp_servers` 配置 MCP 服务器，`tui.language` / `tui.status_mode` 控制界面语言和状态栏密度。

## 交互键位（TUI）

- 界面语言：默认跟随系统语言（中文系统显示中文，其他系统显示英文），配置 `tui.language` 为 `zh` / `en` 或命令行 `--lang zh|en` 可指定
- 状态栏密度：配置 `tui.status_mode` 或命令行 `--status` 设为 `full`（默认）、`compact` 或 `minimal`；`minimal` 只保留当前模型和上下文占用，`compact` 隐藏思考 token 与精确上下文用量。设置 `NO_COLOR`（非空）会关闭所有颜色，界面仍靠文字和符号区分状态
- `Enter`：提交输入 / 软退出（空闲时；回合结束收尾后退出）
- `Shift+Enter`：在输入框中换行，不发送消息（终端需支持区分修饰键，如 Kitty、WezTerm、Ghostty、iTerm2 等）
- 粘贴：启用括号粘贴，多行内容粘贴到输入框后保留换行、过滤终端控制字符且不自动发送或执行斜杠命令；审批、用量面板打开时忽略粘贴，问题面板聚焦 `Other` 时可粘贴自定义回答（最多 4000 个字符）
- `Ctrl+V`：读取系统剪贴板图片并作为待发送附件加入输入框（Windows/WSL 同时接受 `Alt+V`）；仅在主输入框可用，审批、问题面板、用量面板打开时忽略。macOS 使用系统自带 `osascript`，Linux 依次尝试 `wl-paste`、`xclip`，Windows/WSL 使用 PowerShell；读取在后台线程执行并带超时，命令缺失或没有图片时提示改用图片文件路径
- 图片附件：支持 PNG、JPEG、WebP、GIF；单条消息最多 10 张、单张解码后最多 5 MiB、合计最多 20 MiB，按实际字节校验格式，不信任扩展名。输入框上方显示编号附件摘要，文字为空时按 `Backspace` 删除最后一张；也可以把图片路径粘贴或拖入输入框转为附件，路径不会进入模型上下文
- 模型必须显式声明支持图片输入（由内置模型目录登记，不使用环境变量声明）；未声明时发送会被拒绝并保留文字与附件草稿。仅图片消息允许发送；`Ctrl+B` 旁问只支持文字，带附件时拒绝
- `Ctrl+Y`：复制最后一条助手回复到系统剪贴板（通过终端 OSC 52 序列，不调用外部命令，也不写入磁盘）；终端不支持时提示复制失败
- 斜杠命令：输入 `/` 打开当前可用命令菜单，继续输入可筛选；方向键选择、Tab 补全、Enter 执行，Esc 关闭并保留草稿。粘贴的斜杠文本只作为输入，不会打开菜单或执行命令
- 会话命令：`/usage` 查看用量明细；`/btw <question>` 旁问，`/btw back` 带回最近旁问；`/fork`、`/export`、`/rewind` 分别分叉、导出和回溯会话
- MCP 管理：`/mcp list` 查看连接状态；`/mcp install <name> <json>` 保存一个停用的 stdio 服务器定义；`/mcp start <name>`、`/mcp stop <name>`、`/mcp reconnect <name>` 管理单个服务器。安装定义示例：`/mcp install local {"command":"npx","args":["-y","example-mcp-server"]}`。变更需要执行权限；敏感环境变量默认不会传给 MCP 子进程，本命令不提供凭据托管或 HTTP/OAuth 配置
- 技能管理：`/skills list` 查看工作区技能；`/skills install <local-path>` 从本地目录安装；`/skill <name> [request]` 只为当前请求调用技能。安装需要执行权限；技能正文作为临时指令使用，不写入会话记录
- `Ctrl+C`：空闲时立即退出；回合进行中第一次按下硬打断当前回合（排队消息保留），再按一次立即退出
- `Esc`：待审批时先拒绝；回合进行中时也会打断；空闲且用量面板打开时关闭面板
- `Ctrl+I`：硬打断正在进行的回合；待审批时先拒绝再打断（用户主权，不可拦截）
- `Ctrl+D`：空闲且输入框为空时退出
- `Ctrl+O`：打开/关闭用量明细面板（仅当前进程，包含子代理与摘要调用；方向键滚动，空闲时 `Esc` 关闭，不保存到磁盘）
- 待审批时上下键切换“拒绝 / 批准”，`Enter` 执行当前项（默认拒绝）；鼠标左键点击对应操作；`y` 直接批准，`n` / `Esc` 拒绝
- `Ctrl+B`：发送 `btw` 旁问；`Ctrl+G`：召回 `btw` 旁问；`Ctrl+U`：撤回最近一条用户消息；`Ctrl+W`：用输入框内容编辑最近一条用户消息；`Ctrl+F` / `Ctrl+E` / `Ctrl+R`：分叉 / 导出 / 回溯
- 排队消息：busy 时输入 `Enter` 入队，工具边界注入或回合后接续投递

### 问题面板（ask_user_question）

模型需要澄清时会在决策区显示问题面板，与审批面板互斥；审批到达时问题状态和剩余时间冻结，审批结束后恢复。

- 键位：`↑` / `↓` 移动选项或 `Other`，`Space` 切换多选；单选 `Enter` 选中并确认，多选 `Enter` 确认当前题；`Other` 直接输入文本（最多 4000 个 Unicode 标量，纯空白不提交）；`Tab` / `Shift+Tab` 在选项、`Confirm` / `Submit`、`Cancel` 间移动，`Enter` 触发当前控件。面板严格向前，已确认的题不能返回修改。
- 鼠标：单击单选即确认，多选单击切换；点击 `Other` 聚焦，点击 `Confirm` / `Submit` / `Cancel` 执行对应动作。
- 取消：`Cancel` 只取消当前问题并让回合继续；`Esc` / `Ctrl+I` / `Ctrl+C` 取消当前问题后继续硬打断回合；问题待答时不打开用量面板（`Ctrl+O` 被忽略）。
- 等待策略：配置 `user_question.wait_mode` 默认 `wait_forever` 永久等待，没有超时；设为 `recommended_after_timeout` 时，`user_question.timeout_secs` 控制整组问题的超时秒数（默认 300，必须为 `1..=3600` 的整数，非法值启动失败）。定时模式会在界面上标记推荐项但从不预选，到期后丢弃整份未提交答卷，只按各题显式推荐项结算并标记 `recommended_timeout`。
- 隐私与界限：问题和答案会写入本地会话记录、发送给当前模型，不是安全输入框；模型被要求不要索取密码、API key、token 等凭据，请不要在 `Other` 或回答里填写凭据。`dilu run`、btw、子代理和 code mode `call_tool` 不提供此工具。

## 用量显示

底栏显示最近一次完成 provider 请求的可选摘要，`Ctrl+O` 面板列出当前进程的逐请求与累计用量与费用。token 数值只取 provider 回报的 usage，缺失时显示未知，不做本地 token 估算也不按零累计；总量已包含缓存读写与 reasoning 子集，子集不重复相加。

上下文窗口只采用内置目录里精确匹配模型的官方上限，并标明“仅输入 / 输入输出共享 / 未说明”口径；只有“仅输入”口径显示请求输入占上限比例，且它不是当前上下文占用率。底栏和用量面板把该比例画成 5 格进度条并显示百分比与“已用/窗口”数值（`0%–69%` 绿色、`70%–89%` 黄色、`90%` 以上红色）；`Ctrl+O` 面板中的“最近上下文”始终取最近一次已知请求，不受之后未知请求清空累计的影响。速率是整次请求平均输出速率，不是生成 TPS。

回合进行中，底栏会显示当前工具名与已用时间（只记录工具名和耗时，不保存参数或结果），分支名后显示 `*`（有未提交改动）、`↑n` / `↓n`（领先/落后远端提交数）。回合结束后，对话区会追加一行非持久化的耗时与输出摘要，不写入会话记录。输入框的提交与排队行为保持不变。

费用优先显示 provider 回报的实际金额，否则按带来源、核验日期和币种的内置价格规则计算本地估算，并明确标注不是账单；缺少计费条件或 token 拆分时显示未知，不填零。详见 [docs/用量与速度显示现状.md](docs/用量与速度显示现状.md)。

## 治理

| 文档 | 内容 |
|---|---|
| [CONSTITUTION.md](CONSTITUTION.md) | 宪法：不可协商红线（三立场、安全、数据、诚实、工程纪律） |
| [docs/NORTH-STAR.md](docs/NORTH-STAR.md) | 北极星：定位、验收判尺、明确不做 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | 路线图：里程碑闸门、非目标、风险 |
| [docs/adr/README.md](docs/adr/README.md) | ADR 索引：已拍板决策与翻转条件 |
| [GATES.md](GATES.md) | 门禁总表：命令、负向验收、阈值台账 |
| [AGENTS.md](AGENTS.md) | AI/协作者工作契约 |
| [openspec/AGENTS.md](openspec/AGENTS.md) | 规格驱动流程（spec-driven） |
| [.github/SECURITY.md](.github/SECURITY.md) | 安全漏洞报告与安全模型披露 |

## 许可与贡献

- 许可：[Apache-2.0](LICENSE)。
- 当前阶段（M0–M1）只收 issue，暂不接受代码贡献；开放贡献前会先公布 CLA（ADR-0002）。
- 安全漏洞：见 [.github/SECURITY.md](.github/SECURITY.md)，不要开公开 issue。
