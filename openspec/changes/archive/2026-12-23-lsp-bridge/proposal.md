# lsp-bridge 提案：LSP 适配器缝 + rust-analyzer 试点

## Why

ROADMAP M1 条目（ROADMAP.md:92-93）：LSP 适配器缝 + 首个语言服务器试点
（rust-analyzer）——opt-in 默认关闭、独立进程、硬超时、崩溃自动降级 AST 层
（ADR-0014；不入 12 条底线闸门，单独验收）。ADR-0014 三层栈的 LSP 层空缺：
AST 层（symbol-navigation，同名口径）已交付，语义精确度（类型感知 definition、
compile-accurate references）需要 LSP 补齐。验收判尺：definition 命中可用 +
杀 LSP 进程后编辑仍成功（降级路径红一次）。

## What Changes

- 新 crate `dilu-lsp`（MIT/Apache 双许可依赖仅在白名单内）：
  - `LspBridge`：`lsp-server`（stdio 同步面）驱动 `rust-analyzer` 子进程——
    initialize 握手、`textDocument/definition`、`textDocument/references`、
    `shutdown/exit`；每请求硬超时（默认 5s）；崩溃/超时 → `LspError::Unavailable`，
    进程自动回收（kill + wait）。
  - 独立子进程（不共享 dilu 进程状态）、PATH 查找 `rust-analyzer`（找不到 =
    Unavailable，opt-in 也不炸）。
  - 零 async 运行时（lsp-server 是 std 同步 crossbeam 通道面），零新增重依赖。
- `dilu-core` `LspDefinitionTool` 缝：工具内部先问 LspBridge（`Option<Arc<LspBridge>>`），
  LSP 命中即用（语义精确）；Unavailable / 超时 / 崩溃 → 静默降级 symbol-navigation
  的 AST 查询（同名口径），输出带 `source: "lsp" | "ast"` 字段透明标注。
  `ToolAction::ReadFile` 只读授权面不变。
- 配置：`DILU_LSP_SERVER` 设值才启用（默认 off，无独立 on/off 开关变量——实现口径
  以单变量为准）。off 时工具注册但桥为 None——工具全程走 AST 路径。
- 测试夹具：`cargo` 可用的假语言服务器（stdin/stdout JSON-RPC echo 服务器）+
  `DILU_LSP_SERVER` 指向；杀进程降级红一次用真 rust-analyzer 标 `#[ignore]`
  （环境相关），假服务器路径下用「启动后立即退出」的 stub 覆盖崩溃降级。

## Non-goals / Out of Scope

- 其他语言服务器（pyright、typescript-language-server）——缝已抽象（LspBridge
  按 DILU_LSP_SERVER 启任意服务器），试点只验 rust-analyzer。
- hover / diagnostics / formatting 等其他 LSP 能力——definition/references 足以
  验证缝与降级。
- 服务器自动安装/下载——PATH 没有 = Unavailable 降级，不装。
- LSP 进程池 / 多 workspace——单 workspace 单进程。

## Impact

- 规格：`openspec/specs/lsp-bridge/spec.md`（新能力域）。
- 代码：新 crate `dilu-lsp`（lsp-server + crossbeam-channel，均 MIT/Apache）+
  `dilu-core` 工具缝改造（FindDefinitionTool 加 LSP 前置）+ `dilu` config 接线
  （DILU_LSP 开关）。deny.toml 无需改（MIT/Apache 在白名单）。
- 兼容：默认关闭 = 现有行为零变化；开启后工具输出多 `source` 字段（模型可读，
  不破坏 JSON 结构）。
- 验收：definition 命中（假服务器 + 真服务器 ignore 测试）+ 杀进程降级红一次。
