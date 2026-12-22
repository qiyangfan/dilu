# 提案：编辑路径 AST 语法校验（tree-sitter）

## Why

ROADMAP M0 功能条目「编辑路径 AST 语法校验」尚未完成。ADR-0014 第二层要求：tree-sitter
进程内解析（error-tolerant、无守护进程），`write_file` / `edit_file` 写盘前校验，坏语法
即时报错，不把破损文件留给后续工具链。当前锚点层只保证「改对行」，不保证「改后语法完好」。

## What Changes

- 新增 `dilu-core::syntax` 模块：基于 tree-sitter 的进程内语法校验器。
  - 按扩展名选择 grammar（首批：Rust、Python、JavaScript、TypeScript——M0 编辑最高频四类）；
  - 解析后检测 `ERROR` 节点与缺失节点（MISSING），有则判为语法破损；
  - 无对应 grammar 的扩展名直接放行（校验属效率增强层，ADR-0014 降级纪律：不阻塞未知语言）。
- `ToolErrorKind` 新增 `SyntaxInvalid`，错误文案英文（对外文本规范）。
- `write_file` / `edit_file` 在 `atomic_write` 前对最终全文校验；破损即拒绝写盘。
- 新依赖（精确锁版）：`tree-sitter`（核心 runtime）+ 四个 grammar crate
  （`tree-sitter-rust` / `tree-sitter-python` / `tree-sitter-javascript` / `tree-sitter-typescript`，
  均 MIT，进 deny 白名单无需改动）。

## Impact

- affected specs：新增 `edit-ast-validation` 能力域规格。
- affected code：`crates/dilu-core/src/tools.rs`（错误枚举）、`crates/dilu-core/src/tools/file.rs`
  （两个写路径工具）、新增 `crates/dilu-core/src/syntax.rs`、`crates/dilu-core/Cargo.toml`、根锁文件。
- 兼容性：只增不改——未匹配语言行为与现状完全一致；已有 API 签名不变。
- Non-goals：符号索引 / 代码跳转（M1）、LSP 接入（M1 opt-in，ADR-0014 第三层）、
  流式增量解析、语法修复建议。

## 决策记录

- 校验失败语义选「拒绝写盘」而非「警告放行」：ADR-0014 明文「坏语法即时报错，不把破损文件
  留给后续工具链」；效率层的降级发生在「无 grammar」维度，不在「有 grammar 却检出差」维度。
- 未知语言放行而非拒绝：grammar 注册表是白名单扩展机制，未知 ≠ 破损；拒写会把校验层变成
  语法层 fail-closed，违反 ADR-0014 降级纪律。
