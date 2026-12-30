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

运行前必须明确选择 provider，凭据通过对应环境变量提供。Gemini 和 DeepSeek 在未设置 `DILU_MODEL` 时使用各自内置模型；其他 provider 需要显式设置模型。

```sh
export DILU_PROVIDER=gemini
export GEMINI_API_KEY='你的 API key'
# 可选：export DILU_MODEL=gemini-3.5-flash-lite
dilu
```

支持的 `DILU_PROVIDER` 值：`anthropic`、`openai-chat`、`openai-responses`、`gemini`、`openai-compatible`、`deepseek`。本地 OpenAI 兼容端点还需要 `DILU_OPENAI_COMPATIBLE_BASE_URL`。

## 交互键位（TUI）

- 界面语言：默认跟随系统语言（中文系统显示中文，其他系统显示英文），也可用 `DILU_LANG=zh` 或 `DILU_LANG=en` 指定；在输入框发送 `/lang zh`、`/lang en` 或 `/lang` 可实时切换全部界面文案，不发给模型
- `Enter`：提交输入 / 软退出（空闲时；回合结束收尾后退出）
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
- 等待策略：默认 `DILU_USER_QUESTION_WAIT_MODE=wait_forever` 永久等待，没有超时；设为 `recommended_after_timeout` 时，`DILU_USER_QUESTION_TIMEOUT_SECS` 控制整组问题的超时秒数（默认 300，必须为 `1..=3600` 的整数，非法值启动失败）。定时模式会在界面上标记推荐项但从不预选，到期后丢弃整份未提交答卷，只按各题显式推荐项结算并标记 `recommended_timeout`。
- 隐私与界限：问题和答案会写入本地会话记录、发送给当前模型，不是安全输入框；模型被要求不要索取密码、API key、token 等凭据，请不要在 `Other` 或回答里填写凭据。`dilu run`、btw、子代理和 code mode `call_tool` 不提供此工具。

## 用量显示

底栏显示最近一次完成 provider 请求的可选摘要，`Ctrl+O` 面板列出当前进程的逐请求与累计用量与费用。token 数值只取 provider 回报的 usage，缺失时显示未知，不做本地 token 估算也不按零累计；总量已包含缓存读写与 reasoning 子集，子集不重复相加。

上下文窗口只采用内置目录里精确匹配模型的官方上限，并标明“仅输入 / 输入输出共享 / 未说明”口径；只有“仅输入”口径显示请求输入占上限比例，且它不是当前上下文占用率。速率是整次请求平均输出速率，不是生成 TPS。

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
