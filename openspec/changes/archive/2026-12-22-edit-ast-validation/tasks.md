# Tasks

## 1. 测试先行（红）

- [x] 1.1 syntax.rs 测试先行：7 例（红→绿，实现见 2.1）。

## 2. core 实现

- [x] 2.1 `SyntaxValidator` + 静态语言注册表（rs/py/js/mjs/cjs/ts）+ `validate` 全文解析查
      `ERROR`/`MISSING`；`ToolErrorKind::SyntaxInvalid` + Display 文案。
- [x] 2.2 `ToolContext::with_syntax_validator`；`WriteFileTool` / `EditFileTool` 写盘前校验
      （None 跳过 = 旧行为）。
- [x] 2.3 `cargo test -p dilu-core --locked` 全绿 + clippy + fmt。

## 3. app 接线与锁版

- [x] 3.1 `RuntimeConfig::build_registry` 注入 `SyntaxValidator`；精确锁版四 grammar +
      tree-sitter 核心，`cargo generate-lockfile`；`cargo deny check` 全绿。
- [x] 3.2 `cargo test --workspace --locked` 全量 + `openspec validate edit-ast-validation --strict`。

## 4. 收尾

- [x] 4.1 归档 change、ROADMAP 勾稽「编辑路径 AST 语法校验」（M0 功能条目全部完成）。
