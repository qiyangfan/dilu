# Proposal

## Why

的卢已有会话动作、MCP 客户端、插件管理器和技能索引，但缺少统一的命令发现入口；MCP 只能在启动时配置，技能只能由模型经只读工具自行读取。用户需要在 TUI 中发现可用命令、管理 MCP 连接、安装并单独调用技能，同时让所有会改变配置或运行外部进程的动作经过现有执行权限审批。

## What Changes

- 输入框中通过键盘输入 `/` 时显示可用命令和简短用途；继续输入按前缀筛选，方向键选择，Tab 补全，Enter 执行完整命令。
- 增加 `/usage`、`/btw <question>`、`/btw back`、`/fork`、`/export`、`/rewind`，复用现有行为。
- 增加 `/mcp list`、`/mcp install <name> <json>`、`/mcp start <name>`、`/mcp stop <name>`、`/mcp reconnect <name>`；MCP 定义写回当前生效的同一份 JSON 配置（默认路径或 `--config`），文件不存在时创建并只写入 `mcp_servers`，不新增第二份配置文件。启停只影响指定服务器。
- 增加 `/skills list`、`/skills install <local-path>` 和 `/skill <name> [request]`；只从本地安装到工作区 `.agents/skills/`，单独调用时只向本轮模型请求注入技能正文。
- MCP 配置写入、进程启停/重连和技能安装均走 `ToolAction::ManagePlugins` 的执行类审批并记录既有审计事件；未知命令仍作为普通消息，粘贴不执行命令。
- 移除未发布的 `/copy`、`/lang` 和 `/language`；保留 `Ctrl+Y` 复制最后一条助手回复以及启动时语言选择。

### Non-goals

- 不提供远程技能市场、技能删除、MCP HTTP/OAuth、敏感环境变量透传、远程服务器白名单管理、任意 shell 执行或 MCP 命令输出中的凭据回显。
- 不增加模型选择、审批策略修改、会话创建/恢复、清空记录或上下文压缩命令。
- 不改变会话追加写入、btw、分叉、导出和回溯既有语义；不增加依赖。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `interactive-tui`：命令菜单、会话动作以及 MCP/技能命令解析和分发。
- `mcp-client`：持久化配置、单服务器启停和重连、连接状态呈现及执行权限审批。
- `skills-compat`：安全的本地技能安装、即时索引刷新及单次调用注入。
- `plugin-manager`：TUI 管理动作复用同一审批与审计路径。

## Impact

- `crates/dilu/src/tui.rs`、`crates/dilu/src/runtime.rs`：命令发现、分发、管理动作和单技能调用。
- `crates/dilu/src/config.rs`、`crates/dilu-mcp/src/`：MCP 状态持久化和单服务器连接生命周期。
- `crates/dilu-core/src/agent.rs`、`crates/dilu-core/src/skills.rs`：审批入口和技能加载/索引。
- `openspec/specs/{interactive-tui,mcp-client,skills-compat,plugin-manager}/spec.md`、README、竞品调研记录。

受影响决策：ADR-0005（本地文件与进程安全）、ADR-0006（MCP stdio 边界）、ADR-0016（插件管理审批与审计）、ADR-0017（会话动作语义）。
