# lsp-bridge 设计

## D1 进程与协议面：lsp-server std 同步

`lsp-server`（rust-analyzer 官方生态同款）提供 stdio JSON-RPC 通道对
（crossbeam-channel），同步 `send/recv`——不需要 tokio。`LspBridge::start(
server_path) -> Result<Arc<LspBridge>, LspError>`：spawn 子进程、initialize/
initialized 握手（带 5s 硬超时）、随后按请求 `request/response`。每请求
`recv_timeout`；超时 = Unavailable（进程标记为坏，后续请求直接 Unavailable，
避免逐请求等满超时）。

## D2 降级缝：工具层双源

`FindDefinitionTool::execute`：先 `bridge.definition(...)`（桥为 None → 直接
AST）；`Ok(hit)` → `source: "lsp"`；`Err(LspError)` → AST 路径 → `source: "ast"`。
references 同理。AST 路径即 symbol-navigation 现有实现（同名口径），零重复
代码（直接调 `find_definition_in_workspace`）。崩溃自动降级：LspBridge 检测
通道断开/子进程退出 → Unavailable → AST。**降级静默且透明**：不报错、输出带
source 标注，模型与用户都知道答案来自哪层。

## D3 超时与回收纪律

- initialize 握手超时 5s；请求超时 5s；shutdown/exit 优雅关闭 2s，超时 kill。
- 坏进程回收：通道断开或超时后 `kill` + `wait`（不留僵尸）；之后每次请求
  快速返回 Unavailable（不重启——重启风暴留给运维层，M1 不做）。
- 子进程环境：最小环境（PATH 必需），不透传 KEY/SECRET/TOKEN（宪法 Article 3；
  复用 config 的 shell_environment 减法口径——LSP 服务器不需要 shell 全环境，
  用固定最小集）。

## D4 假语言服务器测试面

测试用 `DILU_LSP_SERVER` 指向测试自带 stub（tests/fixtures/fake-lsp/，一个
极简 JSON-RPC echo：initialize → 应答 capabilities，definition 请求 → 固定
位置）。崩溃降级测试：stub 收到 initialize 后立即 exit——LspBridge 通道断开 →
Unavailable → 工具降级 AST → 输出 source: "ast"。真 rust-analyzer 命中测试
标 `#[ignore]`（PATH 环境相关，CI 不跑）。

## D5 被否决备选

- tower-lsp / async-lsp：都绑 async 运行时（tokio），dilu 现无 async 运行时，
  为一个试点引入运行时不值；lsp-server 同步面 + 现有线程模型匹配。
- 自己写 JSON-RPC over stdin/stdout：协议细节（Content-Length 头、分帧）容易
  错，lsp-server 是官方生态同款、双许可干净，复用。
- 把 LSP 缝做进 dilu-providers 或 dilu：LSP 是语言能力不是模型能力，独立
  crate 边界干净；dilu-core 不引进程管理面（保持纯核心）。
