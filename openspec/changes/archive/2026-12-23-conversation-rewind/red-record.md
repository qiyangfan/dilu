# conversation-rewind 红绿记录

## 红（测试先行，tasks 1.1）

`cargo test -p dilu --locked rewind`（实现写入前）：

```
error[E0599]: no method named `rewind_to` found for struct `SessionJournal` in the current scope
（×4：D5-1/2/3/4 runtime 测试）
```

TUI 侧（D5-5/6，trait 方法与命令变体写入前）：

```
error[E0599]: no method named `rewind_conversation` / no variant `BackendCommand::Rewind`
（Ctrl+R 键位测试编译失败）
```

## 绿（实现后）

```
cargo test -p dilu --locked rewind
test result: ok. 6 passed; 0 failed; 0 ignored  （4 runtime + 2 tui）

cargo test -p dilu --locked
test result: ok. 62 passed; 0 failed （全量）
cargo clippy -p dilu --all-targets --locked -- -D warnings → 0 error
cargo fmt --all -- --check → 绿
openspec validate conversation-rewind --strict → 通过
```

## 语义修正记录（一轮返工内）

首版 `rewind_to` 直接 `activate_branch(record_id)`：视图含目标消息自身及其后
祖先链（D5-1 得 4 条 ≠ 期望 2 条）。按 ADR-0017「回到发出该消息之前」语义修正：
`record_id` 定位为「要回退掉的最近 user 消息」，切换点取分支点上它的
**前一条 user 消息**（`user_branch_points()[position-1]`）。一轮修正后全绿。
