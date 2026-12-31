# Tasks

> 说明：安全、权限、协议、会话、压缩属于测试先行域，以下每个实现任务前先补能失败的回归测试（红），再实现到通过（绿）。所有命令在仓库根目录执行；`cargo test --workspace --locked` 与 `make check` 为最终验收。

## 1. 核心数据模型与能力声明

- [x] 1.1 阅读 `crates/dilu-core/src/lib.rs`、`agent.rs`、`crates/dilu-providers/src/catalog.rs`、`crates/dilu/src/config.rs`，在 `docs/adr/0030-image-input.md` 记录决定（直接附件、内联 base64、格式 v2、显式能力、四协议）与备选方案，并更新 `docs/adr/README.md`。验证：`python3 scripts/check-doc-links.py`。
- [x] 1.2 先写失败测试：构造 `ImageAttachment` 覆盖 PNG/JPEG/WebP/GIF 接受、非图片字节/空文件/未知格式拒绝、单张 5 MiB/合计 20 MiB/10 张限制、顺序保持。验证：`cargo test -p dilu-core --lib --locked image` 先红。
- [x] 1.3 实现 `ImageAttachment`、`UserInput`、附件校验辅助函数和限制常量，`Message` 增加 `attachments` 字段（默认空，`Arc<[u8]>` 持有字节），保持现有消息构造调用点可编译。验证：`cargo test -p dilu-core --lib --locked`。
- [x] 1.4 先写失败测试：`ModelCapability::ImageInput` 在能力未知、明确不含、明确包含三种情况下对含图片/纯文字请求的 `validate_request` 行为；目录条目能声明图片能力；未登记模型保持未知。验证：`cargo test -p dilu-core --lib --locked capability` 先红。
- [x] 1.5 实现 `ModelCapability::ImageInput`、请求校验、目录能力字段与官方来源核验记录；能力只跟随模型元数据，不引入模型能力环境变量。验证：`cargo test -p dilu-core --lib --locked`、`cargo test -p dilu-providers --lib --locked`。

## 2. 会话格式版本 2 与附件持久化

- [x] 2.1 先写失败测试：版本 1 纯文字会话加载后附件为空且文件字节不变；版本 2 消息记录携带附件往返一致；版本 1 文件追加版本 2 记录后混合读取；未知/更新版本与畸形附件（坏 base64、不支持类型、超限）报错且不改文件。验证：`cargo test -p dilu-session --locked` 先红。
- [x] 2.2 实现会话格式版本 2：`CURRENT_FORMAT_VERSION`、版本 1 到版本 2 的确定性迁移、附件字段编解码与三处一致的校验、追加保持旧字节不变。验证：`cargo test -p dilu-session --locked`。
- [x] 2.3 更新 `crates/dilu/src/session_journal.rs` 的消息编码/解码与 `crates/dilu-session/tests/session_store.rs` 的版本化测试，确保旧测试仍通过并新增版本 2 用例。验证：`cargo test -p dilu --lib --locked session_journal`、`cargo test -p dilu-session --locked`。
- [x] 2.4 先写失败测试：含图片消息的 `export_text` 只含格式与大小摘要、不含 base64 与原文件名；撤回/编辑/分叉/回溯后活跃分支附件保留、原记录字节不变；上下文压缩省略旧图片后存储记录仍完整。验证：相关测试先红。
- [x] 2.5 实现导出摘要、撤回/编辑/分叉/回溯/压缩与附件字段的衔接，保持旧记录只读。验证：`cargo test -p dilu-core --lib --locked`、`cargo test -p dilu --lib --locked`。

## 3. 四个协议适配器的图片序列化

- [x] 3.1 先写失败测试（Anthropic Messages、OpenAI Chat Completions、OpenAI Responses、Gemini 各一组）：含文字与多张图片的用户消息输出协议原生图片块，顺序为文字后图片且按附件顺序，base64 为标准无换行编码；无图片请求体与改造前逐字节一致；无法表达图片的适配器返回 `UnsupportedCapability`。验证：`cargo test -p dilu-providers --locked` 先红。
- [x] 3.2 实现 Anthropic Messages 与 OpenAI Chat Completions（含 compatible 路径）的图片块序列化。验证：对应适配器测试通过。
- [x] 3.3 实现 OpenAI Responses 与 Gemini 的图片块序列化。验证：对应适配器测试通过。
- [x] 3.4 复核四个适配器的确定性序列化、工具结果/系统/助手消息仍为纯文本，并补齐请求校验与适配器自身拒绝路径的测试。验证：`cargo test -p dilu-providers --locked`。

## 4. 运行时、队列与旁路

- [x] 4.1 先写失败测试：带附件提交进入 `Message`；仅图片消息允许发送；空文字空附件拒绝；忙碌时排队保存附件并在投递时合并顺序；编辑用当前文字与附件替换且不继承旧附件；btw 带附件被拒绝且草稿保留。验证：`cargo test -p dilu-core --lib --locked`、`cargo test -p dilu --lib --locked` 先红。
- [x] 4.2 将 `UserInput` 接入 `BackendCommand::Prompt`、`EditLastUser`、`RuntimeBackend::run_prompt`、`AgentLoop::respond` 与 `QueuedInjection`，实现排队合并与能力/限制校验，确保失败不发送且保留草稿。验证：`cargo test -p dilu-core --lib --locked`、`cargo test -p dilu --lib --locked`。
- [x] 4.3 限制 btw 旁路只接受文字，斜杠命令不消费待发送附件；检查 fork/rewind/edit/retract 运行时路径都保留附件。验证：`cargo test -p dilu --lib --locked`。

## 5. 剪贴板读取与 TUI 交互

- [x] 5.1 先写失败测试：可注入命令执行器的剪贴板读取模块覆盖 macOS AppleScript 十六进制解码、Linux `wl-paste`/`xclip` 回退、Windows/WSL PowerShell、无图片/命令缺失/超时/超过单张上限的输出拒绝；TUI 测试覆盖 `Ctrl+V` 读取、读取中/错误状态、模态面板忽略、迟到结果丢弃。验证：`cargo test -p dilu --lib --locked` 先红。
- [x] 5.2 实现无新依赖的剪贴板图片读取模块：后台线程、超时、输出上限、平台命令固定参数、错误映射。验证：模块单元测试通过；macOS 真机执行一次 `Ctrl+V` 手工验证并记录结果。
- [x] 5.3 实现 TUI 附件草稿：输入框上方编号摘要、`Backspace` 空输入删除最后一张、提交/排队后清空、对话区与排队消息附件摘要；接入 `Ctrl+V`（Windows/WSL 也接受 `Alt+V`）与超时/失败提示。验证：`cargo test -p dilu --lib --locked tui::tests`。
- [x] 5.4 实现括号粘贴图片路径识别（整段为一个或多个存在的受支持图片路径时转附件，否则保持文本粘贴），并补齐多行文本粘贴、路径粘贴、无效路径仍为文本的回归测试。验证：`cargo test -p dilu --lib --locked tui::tests`。
- [x] 5.5 补齐中英文图片输入文案（进度、剪贴板错误、限制错误、模型不支持、附件摘要），并按 `tui.language`/`--lang` 启动语言偏好验证中英文文案；提交前按 `SessionInfo` 的能力提示不支持并保留草稿。验证：`cargo test -p dilu --lib --locked tui::tests`。

## 6. 集成、文档与收尾

- [x] 6.1 更新 `README.md` 交互键位与图片输入限制说明，更新受影响的规格说明与 `docs/用量与速度显示现状.md`（若用量口径需补充图片说明），确认文档链接无死链。验证：`make doclink`（或 `make check` 中对应目标）。
- [x] 6.2 运行完整门禁：`make check`，确认格式、clippy、全工作区测试、依赖许可、密钥扫描、文档链接、OpenSpec 严格校验和 actionlint 全部通过；运行 `git diff --check`。验证：记录命令输出摘要。
- [x] 6.3 复核工作区仅包含本变更文件，记录未实测平台（Linux/Windows 剪贴板路径与真实终端手工粘贴）和回退说明。验证：`git status --short`、`git diff --stat`。

## Workflow follow-up

- [x] 归档决定由用户明确确认后执行；当前变更仍在执行阶段（此前归档已撤销），不自动归档；归档前保持 `make check` 全绿并附证据。


## 执行记录（2026-12-30）

- 最终验证：`make check` 全部通过（fmt、clippy `-D warnings`、全工作区测试、`cargo deny check`、`gitleaks`、文档死链、OpenSpec strict 38 项、`actionlint`）；`git diff --check` 通过。
- 聚焦验证：`cargo test -p dilu --lib tui::tests --locked` 101 项通过；`cargo test -p dilu-session --locked` 10 项通过；`cargo test -p dilu-providers --locked` 全部通过；核心库、运行时与压缩相关新增测试通过。
- 5.2 macOS 真机验证：用 `osascript` 把真实 PNG 写入系统剪贴板，再通过临时集成探针调用 `read_clipboard_image()`，确认返回 `ClipboardImage::Image`、媒体类型 `image/png` 且字节完整；真实终端里的人工 `Ctrl+V` 按键未单独手工实测，按键路由与附件交互由 TUI 单元测试覆盖。
- 6.1 `docs/用量与速度显示现状.md` 未改动：图片输入不改变 token 计量、上下文窗口比例或费用口径，无需补充说明。
- 6.3 未实测平台/路径：Linux 的 `wl-paste`/`xclip` 与 Windows/WSL 的 PowerShell 剪贴板路径只通过可注入命令执行器的单元测试覆盖，未在对应系统真机运行；真实终端手工粘贴同样未验证。
- 环境变量审计：删除模型能力环境变量 `DILU_MODEL_IMAGE_INPUT`，图片能力只由模型目录元数据决定；后续配置系统整改（ADR-0031）已移除 `DILU_TUI_STATUS`、`DILU_LANG` 等普通 `DILU_*` 配置变量，语言与状态栏分别由 `tui.language`/`--lang`、`tui.status_mode`/`--status` 决定。
- 回退说明：本变更跨核心模型、会话格式、四协议与 TUI；若需回退，先停止发送含附件的新消息，再恢复旧版本二进制；旧版本读到版本 2 会话会返回 `UnsupportedVersion`，不会静默丢图，版本 1 旧会话字节不受影响。
