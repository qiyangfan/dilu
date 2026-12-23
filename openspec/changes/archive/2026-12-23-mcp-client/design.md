# Design

## 上下文

ADR-0006 押 MCP：薄封装包 rmcp、协议版本钉死、类型不泄漏。本 change 覆盖 stdio 连接面
（连接 / list_tools / call_tool）与工具注册接线（`mcp.<server>.<tool>` 命名空间进
`PluginRegistry`，AgentLoop 无需改动——它已通过 registry 分发任意 `Tool`）。

## 目标 / 非目标

- 目标：一个可测试、可组合的 MCP stdio 客户端；错误类型化；超时全覆盖。
- 非目标：OAuth（HTTP 传输语义，M2）、服务器治理白名单（M2 P1）、多传输（M1 只 stdio）。

## 关键决策

### D0：MCP 调用按执行类审批，不新增细粒度档位

`ToolAction::McpCall` 映射到 `AccessClass::Execute`（与 RunCommand/WebSearch 同类）。
理由：MCP 服务器工具可执行任意远端/本地操作，宿主无法可靠判断其副作用量级；把它当
只读是虚假安全（违反宪法 Article 2 fail closed 精神）。逐服务器/逐工具白名单是 M2
治理范围（ADR-0006 决策 5），M1 不预建。

被否决备选：映射为 Read 类让只读档也能用 MCP——虚假安全，否决；新增第四档
`McpEnabled`——档位组合爆炸且 M1 无真实需求信号，否决（信号出现时再收敛）。

### D1：自有 runtime 包裹，不进全局 tokio

dilu 主线程是同步世界（ureq 同步 HTTP、同步 TUI）。`McpConnection` 内部持有一个
单线程 tokio runtime，公开方法都是同步签名，`block_on` 进 runtime。连接可跨线程移动
（Send），调用串行化在 `tokio::sync::Mutex` 后面。

被否决备选：全局 `#[tokio::main]` 改造执行入口——影响面大且 M1 无必要；异步 trait 接口
泄漏——违反薄封装红线。

### D2：握手超时用外层 `tokio::time::timeout` 包 `serve_client`

rmcp `serve_client` 自带内部initialize 等待但无总超时参数；对静默服务器（`/bin/cat`）
必须外层兜底。超时归 `Timeout`，协议失败归 `Handshake`。

### D3：错误类型只带类别与服务器名

`McpError { kind, server_name }`。rmcp 错误、io 错误都不进文本——stdio 参数经常含
`--header "Authorization: Bearer …"` 这类凭据（宪法 Article 3）。测试断言错误文本不含
命令路径与参数。客户端侧输入校验失败（参数非 JSON 对象）用独立 `InvalidInput` 类别，
不冒充服务器错误（评审 P2-3）。

### D4：分页上限 64 页

与 rmcp `DEFAULT_LIST_ALL_MAX_PAGES` 同值。恶意服务器无限发 nextCursor 时止损。

### D4a：请求超时常量

握手超时走配置（`timeout_secs`，默认见实现）；`list_tools` 30 秒、`call_tool` 60 秒为
代码内常量——列表是启动路径需快速失败，调用可能长跑故更宽。评审 P2-2 备案：M2 治理
（ADR-0006 决策 5）如出现按服务器配置超时的需求信号再收编进配置。

### D5：stderr 丢弃

`Stdio::null()`。服务器日志可能回显环境与凭据，进模型上下文即泄漏（M2 白名单治理前的
保守面）。同理：MCP 服务器子进程不继承凭据环境变量——启动时清除 `*_API_KEY` /
`*_TOKEN` / `*_SECRET` 类变量（与 shell 工具同纪律）。

### D6：连接失败降级为警告，不阻断启动

MCP 是增强面而非必需路径；一个服务器配错不应让整个应用起不来。启动时逐个 connect，
失败收集为警告（含服务器名与错误类别），其余服务器照常注册。运行时该服务器工具不在
注册表中，模型调用返回未注册错误。单个工具名含 `.`（会破坏 `mcp.<server>.<tool>`
两段解析）只跳过该工具并继续，不作为服务器级失败——一台服务器的个别坏工具不应
拖垮其余工具（评审 P2-1）。

被否决备选：fail fast 让应用退出——配置一根坏服务器就全挂，可用性差且 MCP 生态常见
可选服务器；运行时惰性重连——M1 不做生命周期管理，重启进程即可恢复（记为已知限制）。

## 测试策略（先红后绿）

协议适配属测试先行域。红记录：首跑 `cargo test -p dilu-mcp --locked` 编译失败
（`unresolved CallToolRequestParam` / `no method serve`）+ 实现前接口不存在。
绿记录：真 python echo 服务器子进程 round trip 4/4 通过（连接+列表+调用、spawn 失败、
静默服务器超时 2s、错误文本不泄漏）。桥接层（McpBridge）红记录：`ToolAction::McpCall`
未定义时编译失败；绿记录：只读档拒绝、执行档放行、未注册安全错误、is_error 原样投影。

## 风险与回收

- rmcp 版本升级破坏 API：`+3.17.0` 钉死；升级必跑本 crate 测试即互操作回归（GATES）。
- 进程回收：依赖 rmcp `TokioChildProcess` drop 时的进程组清理（process-wrap kill_on_drop
  语义），测试覆盖静默服务器超时后不悬挂。
