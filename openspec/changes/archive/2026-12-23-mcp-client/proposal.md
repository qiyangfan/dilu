# Proposal

## Why

M1 行业底线 12 条的第一条是 MCP 支持（ROADMAP M1 首项；ADR-0006 已押 MCP 方向）。M0 已有
模型、工具、会话与权限闭环，但没有外部工具生态入口；stdio MCP 是事实标准传输，rmcp 是官方
Rust SDK（Codex 级生产背书）。按 ADR-0006 押注：薄封装包住 rmcp、协议版本钉死、rmcp 类型
不泄漏进公共 API。

## What Changes

- 新增 `dilu-mcp` crate：rmcp 薄封装，对外只暴露 `McpConnection`、`McpServerConfig`、
  `McpToolDescriptor`、`McpToolOutcome`、`McpError` 五个自有类型；rmcp/tokio 类型止步内部。
- `connect()`：stdio 子进程传输（`TokioChildProcess` + `CommandWrap`），initialize 握手全程
  有超时上限（配置 `timeout_secs`，缺省 30，最小 1）；服务器 stderr 丢弃不入上下文。
- `list_tools()`：分页拉全（上限 64 页，防恶意 nextCursor）；`call_tool()`：单次调用 60 秒
  超时，`is_error` 结果原样返回由调用方降级。
- `McpError` 只含类别与服务器名，命令行、参数、环境变量不进错误文本（凭据不泄漏）。
- 协议版本钉死 `rmcp =3.17.0`（deny 白名单加 Unlicense 供 jiff 依赖；供应链条目走 GATES）。
- 连接级测试用真实 python echo 服务器子进程做 round trip（协议适配测试先行域：先红后绿）。
- MCP 工具注册进 `PluginRegistry`：`McpBridge` 实现现有 `Tool` trait，工具名
  `mcp.<server>.<tool>` 命名空间；新增 `ToolAction::McpCall` 按执行类（Execute）审批，
  不降级为只读（MCP 服务器可执行任意操作）。
- 应用配置 `DILU_MCP_SERVERS`（JSON 数组：name/command/args）启动时逐个连接；连接失败
  打警告不阻断启动（MCP 是增强面，非必需路径）。

### Non-goals

- 不做 OAuth 授权流（rmcp `auth` feature 需要 reqwest HTTP 栈；stdio 无 OAuth 语义，
  HTTP 传输 + OAuth 属 M2 服务器治理范围，ADR-0006 决策 5）。
- 不做 MCP 服务器白名单、名字与指纹双匹配、沙箱化（ADR-0006 决策 5，M2 P1）。
- 不做 SSE / Streamable HTTP / Unix socket 传输（M1 底线只要求可用生态入口，stdio 先行）。
- 不做 MCP resources / prompts / sampling 面（tools 面已覆盖 M1 底线诉求）。
- 不做 MCP 工具细粒度权限（逐服务器/逐工具白名单是 M2 治理范围；M1 沿用执行类审批档）。

## Capabilities

### New Capabilities

- `mcp-client`: 通过 stdio 子进程连接 MCP 服务器，列工具、调工具；服务器工具以
  `mcp.<server>.<tool>` 命名空间注册进现有工具面，按执行类权限审批；错误类型化且
  不泄漏连接参数。

### Modified Capabilities

- `application-permissions`: 新增 `McpCall` 动作按执行类（Execute）审批的映射。

## Impact

- 新增 `crates/dilu-mcp`（workspace member）；依赖 `rmcp =3.17.0`（+59 crates，全部在
  deny 白名单内，licenses 加 Unlicense）、tokio 最小 feature 集。
- dilu-core：`ToolAction::McpCall` 变体 + access class 映射（Execute）；不动现有动作语义。
- dilu：`DILU_MCP_SERVERS` 配置解析与启动注册；连接失败降级为警告。
- 遵循 ADR-0006（薄封装 + 版本钉死）、宪法 Article 2（fail closed：握手失败即错误、
  权限判定不降级）、Article 3（凭据不进错误文本、服务器子进程不继承凭据环境变量）。
