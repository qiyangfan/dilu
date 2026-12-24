# 红记录（先红后绿）：recycle-bin-delete

## 红（2026-12-24，实现前）

测试先落：`crates/dilu-core/src/tools/file.rs` 内 `mod tests::recycle_bin` 5 个测试：

1. `delete_moves_file_into_recycle_bin_with_manifest`
2. `delete_refuses_protected_targets_and_changes_nothing`
3. `restore_returns_entry_to_original_path`
4. `restore_refuses_when_original_path_taken`
5. `execution_tier_required_for_delete_and_restore`

红证据（实现前编译失败 = 红）：

```
error[E0425]: cannot find value `DeleteFileTool` in this scope
error[E0425]: cannot find value `RestoreFileTool` in this scope
error: could not compile `dilu-core` (lib test) due to 9 previous errors
```

（`DeleteFile` / `RestoreFile` 工具与 `ToolAction` 变体尚不存在，测试无法编译——
测试先行域「安全边界」以编译失败为红。）

## 绿（实现后回填，同日）

- [x] 全部 5 个测试通过：`cargo test -p dilu-core --lib --locked recycle_bin`
      → `test result: ok. 5 passed; 0 failed`
- [x] dilu-core 全套：`cargo test -p dilu-core --lib --locked`
      → `189 passed; 0 failed`
- [x] `cargo clippy -p dilu-core --all-targets --locked -- -D warnings` 干净

实现要点：删除 = `Dir::rename` 原子移动进 `.dilu/trash/<id>/payload/<原相对路径>`
+ `manifest.json`；根级文件 parent 为空时不引入 `.` 路径段（cap-std 拒绝
CurDir 组件，实测踩坑）。守卫链顺序：凭据（发 credential denial 审计）→
保留记忆路径 → `.dilu/` 自身 → 仅普通文件（拒目录/符号链接）。
恢复拒绝覆盖已存在文件；manifest version 必须为 1；原路径必须留在 workspace
围栏内。档位：两个动作归 Execute，只读/写档 `AuthorizationDenied`。
