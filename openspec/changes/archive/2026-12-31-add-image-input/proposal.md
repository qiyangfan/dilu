# Proposal

## Why

当前 dilu 的 TUI 只支持粘贴文字，用户无法把截图或图片直接交给模型；而同类终端编码工具普遍支持 `Ctrl+V` 粘贴剪贴板图片、粘贴图片路径和图片附件，并直接作为多模态内容发送给支持图片的模型。补齐图片输入需要同时贯通界面、会话记录、模型能力和四协议请求，不能只加一个快捷键。

## What Changes

- 新增图片输入能力：在 TUI 中通过 `Ctrl+V`（Windows/WSL 可用 `Alt+V`）读取系统剪贴板图片，也支持粘贴或拖入已有图片文件路径；输入框显示待发送图片附件，可删除，提交时随文字一起发送。
- 支持图片格式 PNG、JPEG、WebP、GIF；单条消息最多 10 张、单张最多 5 MiB、总计最多 20 MiB，超限或无效图片明确拒绝且不丢失已有草稿。
- 引入明确的图片输入模型能力声明：只有声明支持图片输入的模型才允许发送图片；未知能力不猜测，发送前给出明确的不支持错误。内置目录按官方资料登记能力；能力跟随模型元数据，不通过环境变量声明。
- 四个协议适配器按各自原生格式序列化用户消息中的图片：Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini；纯文本请求体保持不变。
- 会话记录升级到格式版本 2：消息记录以可选字段内联保存图片附件（base64），版本 1 会话继续可读并按确定性迁移链加载；旧二进制遇到版本 2 记录明确拒绝而不是静默丢图。
- 图片附件随排队消息、编辑、分叉、回溯、撤回保留在会话记录中；导出只输出附件摘要，不输出 base64；btw 旁路仍为纯文本。
- 界面提供中英文附件提示与错误文案，保持现有审批、问题面板、用量面板、鼠标区域和终端恢复逻辑不变。

### Non-goals

- 不实现终端内联图片预览（Kitty/iTerm2/Sixel 图形协议）或图片编辑、裁剪、缩放、格式转换。
- 不实现 CLI `-i`/`--image` 参数、headless runner 图片输入、远程 SSH 读取本地剪贴板或剪贴板图片上传服务。
- 不新增第三方依赖，不引入后台常驻任务、动画或定时刷新。
- 不改变工具结果、系统提示、助手消息和 btw 的纯文本语义，不引入 PDF、音频、视频等其他媒体类型。

## Capabilities

### New Capabilities

- `image-input`: 图片附件的来源、校验与限制，输入框生命周期，排队/编辑/分叉/回溯/导出语义，以及发送前的能力闸门。

### Modified Capabilities

- `interactive-tui`: 新增剪贴板图片快捷键、附件展示与删除、粘贴图片路径行为和双语错误提示；调整括号粘贴规则以区分图片路径与普通文本。
- `model-providers`: 模型元数据新增图片输入能力声明；四个协议适配器新增原生图片内容序列化要求。
- `session-storage`: 会话格式升级到版本 2，支持版本 1 到版本 2 的确定性迁移与图片附件记录的读写校验。

## Impact

- `crates/dilu-core/src/lib.rs`、`agent.rs`：`Message` 附件字段、`ModelCapability::ImageInput`、请求校验、`UserInput` 与排队注入。
- `crates/dilu-providers/src/{anthropic,openai_chat,openai_compat,openai_responses,gemini,catalog}.rs`：图片内容序列化与模型能力目录。
- `crates/dilu-session/src/lib.rs`、`crates/dilu/src/session_journal.rs`：格式版本 2、附件编解码、重放/分支/导出。
- `crates/dilu/src/{tui,runtime,config}.rs`：剪贴板读取、附件草稿、提交与排队、能力查询和错误展示。
- `openspec/specs/{image-input,interactive-tui,model-providers,session-storage}/spec.md`、`README.md`、`docs/adr/0030-image-input.md`（实现阶段新增，引用 ADR-0004、ADR-0016、ADR-0017）。
- 不新增依赖；剪贴板读取优先使用操作系统现有命令，不改变审批、权限和沙箱边界。
