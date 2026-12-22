# Tasks

## 1. 测试先行（红）

- [x] 1.1 `crates/dilu-core/src/tools/context.rs` 测试模块：压缩成功（overlay 生成、search 仍命中原文）、执行器失败类型化错误、decompress 恢复与未知索引、search 命中被覆盖消息与空查询、status 计数、无句柄类型化错误。红证据留存。

## 2. core 实现

- [x] 2.1 `ContextControl` + 四工具（`context_compress` / `context_decompress` / `context_search` / `context_status`）；`ToolContext::with_context_control`；`ToolAction::ReadContextControl` 归 Read 类。
- [x] 2.2 `AgentLoop::with_context_control`：respond 开始重灌快照；工具循环后对账写回 overlay 差量（compress/decompress）；`PluginRegistry` 注册四工具。
- [x] 2.3 `cargo test -p dilu-core --locked` + clippy + fmt 全绿。

## 3. app 接线

- [x] 3.1 `RuntimeConfig` 加 `DILU_CONTEXT_TOOLS`（off 关闭，默认开）；`build_registry` 条件注册；runtime 传句柄。测试：开关 off 时工具缺席。
- [x] 3.2 `cargo test --workspace --locked` 全量 + `openspec validate context-control-tools --strict`。

## 4. 收尾

- [x] 4.1 归档 change、ROADMAP 勾稽「模型自管理上下文四工具」（M0 功能条目全部完成）。
