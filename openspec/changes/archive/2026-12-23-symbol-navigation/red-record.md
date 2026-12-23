# symbol-navigation 红绿记录

## 红（测试先行）

- 1.1 六条测试先行（definition_in_file_finds_function / references_in_file_classify
  / unsupported_language_is_typed_error / workspace_definition_finds_across_files /
  references_report_skips_broken_files / references_report_truncates_at_cap）。
- 首轮红：`error[E0432]: unresolved imports`（crate 无 symbol 模块）→ 建模块骨架后
  `error[E0599]: no method named parent found for TreeCursor`（遍历实现红）。
- workspace 级首轮红：`left: 0, right: 2`（collect_text_files 用 read_dir("") 失败，
  cap-std 需显式 "."）——修复后绿。
- 断言口径两处按 design D1 同名口径修正（D5-3 跨文件 candidates 全列含定义文件）。
- 纪律备注：D5-5 首版断言曾按当时实现弱化为 skipped ∈ {0,1}（实现反推测试，
  违反测试先行）；评审 P1-1 返工后 parse 增 has_error 检查，断言恢复 spec 字面
  口径（skipped == 1），实现先行、测试随之强化。

## 绿（终态）

- `cargo test -p dilu-core -p dilu --locked`：213 passed / 0 failed。
- `cargo clippy -p dilu-core -p dilu --all-targets --locked -- -D warnings`：0 error。
- `cargo fmt --all -- --check`：绿。
