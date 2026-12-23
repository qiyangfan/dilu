# message-retract-edit 红绿记录

## 红（测试先行，tasks 1.1）

`cargo test -p dilu --locked retract`（实现写入前）：

```
error[E0599]: no method named `retract_last_user` found for struct `SessionJournal`
error[E0599]: no method named `edit_last_user` found for struct `SessionJournal`
error[E0599]: no method named `retract_last_message` found for struct `RuntimeBackend`
（D5-1/2/3/4 runtime 测试；tui 测试见下）
```

## 绿（实现后）

```
cargo test -p dilu --locked
test result: ok. 68 passed; 0 failed （+6：retract/edit 4 runtime + 2 tui）
cargo clippy -p dilu --all-targets --locked -- -D warnings → 0 error
cargo fmt --all -- --check → 绿
openspec validate message-retract-edit --strict → 通过
```

## 实现说明（design 偏差记录）

- Ctrl+W 语义定稿：输入框文本作为编辑后内容（空输入不发，D5-5 断言覆盖）；
  被撤原文经撤回 notice（`Retracted: <text>`）展示，无自动回填
  （TUI 无富交互，design「回填输入框」简化为此口径，评审勾稽点）。
- busy 打断路径测试：respond 结束清标志槽（回合间防泄漏既有设计），
  测试在 respond 后重放同一 handle 模拟回合进行中状态。
- edit_last_user 内部复用 append_message（AgentError→StorePoisoned 映射）。
