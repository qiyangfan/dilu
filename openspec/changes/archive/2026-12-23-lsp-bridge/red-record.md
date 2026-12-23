# lsp-bridge 红记录（测试先行）

## 红：桥核心三场景（tests/bridge.rs，harness=false）

实现 `LspBridge` 前，三个场景测试先行（此文件最初版本在 `from_child` /
`definition` / `LspError` 尚未实现时编译失败，即为红）：

```
error[E0432]: unresolved import `dilu_lsp`
  --> tests/bridge.rs: 没有从库导出 LspBridge / LocationHit / LspError
```

（更早的红：占位测试 `placeholder_until_bridge_exists` 在库不存在时编译失败。）

## 绿：桥核心三场景

`cargo test -p dilu-lsp --locked`：

```
bridge_answers_definition_from_stub: ok
stalled_server_times_out_unavailable: ok
crashed_server_degrades_and_leaves_no_zombie: ok
3 test(s) passed
```

- stub 命中：假服务器应答 definition → 桥返回 `LocationHit`（1-based 换算验证）。
- 硬超时：stub 应答 initialize 后对 definition 沉默 → 5s 超时 → `Unavailable`，
  且耗时 ≥ REQUEST_TIMEOUT − 200ms。
- 崩溃降级：stub 应答 initialize 后 `exit(101)` → 桥 `Unavailable`；shutdown 后
  `wait()` 回收（无僵尸，退出码非零）。

## 过程教训（不属契约，只留档）

- stub 初版按 `lines()` 读请求：lsp-server 的 `Message::write` 一次写入整帧，
  `BufRead::lines` 在管道模式下囤到 EOF 才吐出，握手必挂——改为按
  Content-Length 精确读帧（`read_frame`）后通过。python 独立探针证实：
  stdin 关闭（EOF）时 lines() 版能答，保持打开时不能——根因是缓冲而非协议。
- 测试二进制兼任 stub 进程：`harness = false` 自管入口；libtest 参数用 `--`
  分隔传给 stub 分支（否则 libtest 报 unrecognized option）。

## 工具缝红（dilu-core，source 标注 + 降级路径）

实现前红证据（SymbolNavigationEnhancer / with_symbol_enhancer 尚不存在）：

```
error[E0432]: unresolved imports: dilu_core::symbol::{
    DefinitionHit, FindDefinitionTool, ..., SymbolNavigationEnhancer, ...}
error[E0599]: no method named `with_symbol_enhancer` found for struct `ToolContextBuilder`
```

文件：crates/dilu-core/tests/symbol_seam.rs（4 用例）。绿证据：

```
cargo test -p dilu-core --locked symbol_seam → 4 passed
  enhancer_hit_marks_source_lsp / enhancer_unavailable_degrades_to_ast /
  no_enhancer_answers_pure_ast / references_tool_marks_source_ast_when_enhancer_fails
```

降级红证据（真进程）：tests/bridge.rs crashed_server_degrades_and_leaves_no_zombie
（stub exit(101) → 桥 Unavailable → 工具缝转 AST 应答，无僵尸）。

## 评审返工记录（3.3）

- P2 子代理不继承语义缝：已修——delegate.rs 同步链与后台线程链均补
  `with_symbol_enhancer_opt(context.symbol_enhancer().cloned())`（Arc 克隆进线程）；
  ToolContext.delegation_notes 由 RefCell 改 Mutex（子代理线程须持整个 context，
  Send+Sync 需要），行为不变。返工后 dilu-core 141+4+4 测试绿、workspace clippy/fmt 绿。
- P3 proposal 措辞（DILU_LSP=on vs 实际 DILU_LSP_SERVER 单变量）：以实现为准，
  spec「默认关」语义未变；在 proposal 补注实现口径。
- P3 path_to_uri 百分号编码、(1,1) 锚点真服务器语义、真 rust-analyzer #[ignore]
  测试：随「首个语言服务器试点」真机验证核销（M1 判尺只要求缝与降级，
  最坏降级 AST 不炸）。
- P3 SHUTDOWN_TIMEOUT 未用：代码已有 shortcut 注释与翻转条件，保持现状。
