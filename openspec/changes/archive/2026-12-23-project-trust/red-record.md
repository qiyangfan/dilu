# 红绿记录：project-trust

## 红（实现前）

1.1 trust 模块未建，测试引用失败：

```text
error[E0432]: unresolved imports super::{TrustRecord, establish_baseline, verify_trust}
 --> crates/dilu-core/src/trust.rs (tests)
```

2.1 runtime 未接线，篡改 AGENTS.md 后 `RuntimeBackend::new` 仍成功：

```text
---- runtime_trust_rejects_modified_agents_md stdout ----
assertion failed: err.is_some()   # new() returned Ok despite tampered AGENTS.md
```

## 绿（已有验证）

- `cargo test -p dilu-core --locked trust`：12 项通过。覆盖首用建基线、空项目摘要、指令篡改、新增技能、损坏 JSON、删除后重信任、跨仓记录重放、兼容指令摘要、记录文件与目录符号链接、私有权限和未知版本。
- `cargo test -p dilu --locked runtime_trust_check_uses_compatibility_instruction_mode`：1 项通过，证明 runtime 用相同兼容模式校验指令。
- runtime 在读取 AGENTS/技能前调用 `verify_trust_with_compat_env`；`compat_env` 由同一调用传给后续指令读取。

以上为聚焦测试结果；本 change 的独立安全评审、strict 校验和本轮最终复验仍未完成。
