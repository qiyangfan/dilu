# session-fork-export 红绿记录

## 1.1 红（2026-12-23）

先写测试 `fork_creates_sibling_branch_and_export_is_readonly`（#[ignore] 标注红因），
引用尚不存在的 `SessionJournal::fork_from` / `mark_branch` / `export_text`：

```
error[E0599]: no method named `fork_from` found for struct `SessionJournal` in the current scope
error[E0599]: no method named `mark_branch` found for struct `SessionJournal` in the current scope
error[E0599]: no method named `export_text` found for struct `SessionJournal` in the current scope
```

## 1.2–1.4 绿

实现后（fork_from + mark_branch + export_text + open 活跃分支还原），
去掉 #[ignore] 后 `cargo test -p dilu --locked fork_creates` 通过；
旧会话兼容测试（无 branch 标记回退主干）随 1.3 落地。
