# Proposal

## Why

TUI 上一版虽然已经去掉了大块边框，但顶栏、角色前缀、输入提示和底部多行信息仍显得像仪表盘，日常使用时视觉噪音偏多。用户希望界面向 Pi 那种克制、安静、内容优先的终端风格靠近，同时补齐中英双语、启动资源摘要和更实用的常驻状态信息。

## What Changes

- 去掉常驻顶栏，让对话从终端顶部开始；用户消息改为整行低饱和底色，助手消息保持干净正文，弱化角色前缀。
- 空状态显示品牌标识与只列真实加载资源的摘要（项目指令、技能、记忆、MCP、LSP、钩子、trace）。
- 输入区改为上方细线加单行输入，底部状态栏持续显示模型、输入/输出、缓存、思考、速率、当前目录和分支；窄终端按优先级收起次要信息。
- 支持中英双语界面，默认跟随系统语言，支持 `DILU_LANG` 和 `/lang` 实时切换。
- 修复启动资源摘要与实际加载不一致、子目录启动丢分支、预换行与滚动计算不一致等问题。

### Non-goals

- 不新增动画、定时刷新、主题配置或新的依赖。
- 不改变审批、提问、快捷键、权限、会话存储和模型上下文语义。

## Capabilities

### Modified Capabilities

- `interactive-tui`: 调整视觉分区、状态栏、空状态资源摘要、双语界面与语言切换要求。

## Impact

- `crates/dilu/src/tui.rs`、`runtime.rs`、`config.rs`
- `crates/dilu-core/src/{instructions,skills,usage}.rs`
- `README.md`、`openspec/specs/interactive-tui/spec.md`
