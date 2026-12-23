# lsp-bridge Tasks

## 1. 测试先行（红）

- [x] 1.1 假语言服务器 stub + LspBridge 红（握手/请求/超时/崩溃降级）；
      工具缝红（source 标注、降级路径）；红记录落 red-record.md。

## 2. 实现（绿）

- [x] 2.1 `crates/dilu-lsp`：LspBridge（start/definition/references/shutdown，
      超时与回收纪律）+ workspace 成员接线 + Cargo.toml 依赖（lsp-server、
      crossbeam-channel）+ `cargo generate-lockfile`。
- [x] 2.2 `dilu-core` FindDefinitionTool/FindReferencesTool 增 LSP 前置缝
      （Option<Arc<LspBridge>>，Unavailable 静默降级 AST，source 标注）+
      config.rs `DILU_LSP`/`DILU_LSP_SERVER` 接线。

## 3. 验证与收尾

- [x] 3.1 `openspec validate lsp-bridge --strict` 通过。
- [x] 3.2 独立评审（fresh reviewer）：降级纪律、超时回收、环境减法、授权面。
- [x] 3.3 评审返工（如有）+ 复验；降级路径红一次证据（杀进程测试）；归档本 change，
      ROADMAP M1「LSP 适配器缝」勾稽回写。
