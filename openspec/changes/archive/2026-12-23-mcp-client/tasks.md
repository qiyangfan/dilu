# Tasks

## 1. stdio 连接面（dilu-mcp，先行完成）

- [x] 1.1 Test-first：写真实 python echo 服务器子进程 round trip 测试（连接/列工具/调工具）、
      二进制不存在 spawn 失败、静默服务器握手超时、错误文本不泄漏连接参数；首跑红
      （接口未实现编译失败记录留存）。
- [x] 1.2 实现 `dilu-mcp`：`connect`（握手全程超时、stderr 丢弃）、`list_tools`
      （分页 64 页上限）、`call_tool`（60s 超时、is_error 原样返回、非对象参数拒绝）；
      rmcp 类型不泄漏公共 API；绿记录 4/4。
- [x] 1.3 供应链：`rmcp =3.17.0` 钉死，deny.toml licenses 白名单加 Unlicense，
      `cargo deny check` 四项全过；clippy `-D warnings` + fmt 过。

## 2. 工具注册与接线（dilu-mcp-bridge）

- [x] 2.1 Test-first（红）：`McpBridge` 投影测试——工具名 `mcp.<server>.<tool>`、
      schema/description 直传、`PluginRegistry` 注册去重与冲突拒绝、调用走
      `ToolAction::McpCall`、错误投影为类型化 `ToolError`。
      （红记录：`ToolAction::McpCall` 未定义时 dilu-core/dilu-mcp 编译失败；绿记录：
      bridge 测试 11/11，只读档拒/写档拒/执行档放、is_error 原样投影、重名注册拒。）
- [x] 2.2 dilu-core：`ToolAction::McpCall { server, tool }` + `AccessClass::Execute`
      （MCP 服务器可执行任意操作，按执行类审批，不降级为只读）；`PluginCapability` 无需
      新变体（桥实现 `Tool`）。权限矩阵集成测试第 7 列：只读/写档全拒、执行档放行。
- [x] 2.3 dilu-mcp：`McpBridge::for_server(config) -> Vec<Self>`（共享一条连接）+
      `Tool` 实现（definition 动态取自 `list_tools`，execute 转发 `call_tool`，is_error 映射为
      `Ok(json)` 带错误标记不抛错）；另在 `connect` 内剥离子进程凭据环境变量（design D5）。
      注：任务原文 `connect(config) -> Self` 单工具形态在实现时改为每服务器多桥
      `for_server -> Vec<McpBridge>`，同一服务器工具共享连接，行为契约不变。
- [x] 2.4 dilu 配置接线：`DILU_MCP_SERVERS`（JSON 数组：name/command/args，回环约束与
      凭据不透传沿用 provider 纪律）→ 启动时逐个 connect，连接失败打警告不阻断启动
      （MCP 是增强面，非必需路径）；注册进 registry。注：MCP 服务器经本机 stdio 子进程
      启动，无网络端点，回环约束不适用（约束对象是 provider 自定义 HTTP 端点）；凭据
      不透传落实为子进程环境摘除 KEY/SECRET/TOKEN 段。

## 3. 验证与收尾

- [x] 3.1 workspace 全量测试 + clippy + fmt + `cargo deny check`。
      （绿记录：workspace 167 passed / 3 ignored，clippy -D warnings，fmt，deny 四项 ok。）
- [x] 3.2 独立评审（对照 ADR-0006 薄封装红线逐条核对公共 API 面 + 权限不降级审查）。
      （结论 OK with notes：无 P0/P1；P2-1 坏工具名拖垮服务器→已改跳过式 + 测试；
      P2-2 超时常量无出处→design D4a 备案；P2-3 错误类别误标→新增 InvalidInput kind；
      P2-4 Box::leak 取舍→维持注释备案，M2 治理时复评。）
- [ ] 3.3 `make check` 全量后归档本 change，ROADMAP「MCP 支持」条目勾稽回写（OAuth 部分
      标注 M2 HTTP 传输 + 服务器治理范围）。
