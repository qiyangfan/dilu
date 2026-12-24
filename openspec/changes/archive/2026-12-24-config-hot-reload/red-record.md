# 红绿记录：config-hot-reload（approval-cache 热加载）

日期：2026-12-24；crate：dilu-core；测试文件：crates/dilu-core/tests/approval_engine.rs

## 红（先红证据）

临时将 `CachingInterceptor::cache()` 共享代分支的
`if cache.refresh_from_disk(&self.dir)` 改为 `if false && …`（禁用热加载检查）后运行：

```
cargo test -p dilu-core --test approval_engine --locked red_
---- red_deleted_cache_file_clears_shared_cache stdout ----
assertion `left == right` failed
  left: 0
 right: 1
---- red_external_cache_clear_takes_effect_without_restart（同型失败）----
---- red_external_corruption_disables_cache（同型失败）----
---- red_external_change_emits_reloaded_audit_event（同型失败）----
test result: FAILED. 7 passed; 4 failed; 0 ignored; 0 measured
```

4 个新场景全部失败（缓存照旧命中、无 reloaded 审计）；
`red_recording_approval_does_not_spuriously_reload` 在红态也通过
（它验证的是「不发生误重读」，无实现时天然不误读，属防回归护栏）。

## 绿（恢复实现后）

```
cargo test -p dilu-core --test approval_engine --locked
test result: ok. 23 passed; 0 failed; 0 ignored
```

## 场景 ↔ 实现映射

| 场景 | 实现 |
|---|---|
| 外部清空 → 重新询问 | `ApprovalCacheState::refresh_from_disk`（mtime 不等 → 整份重读） |
| 外部损坏 → fail closed | 重读结果 corrupted=true 覆盖共享代，条目清空 |
| 记账不误重读 | `note_approval` 落盘成功后刷新共享代 loaded_mtime |
| 文件被删 → 清空 | 读不到 → from_text(None) 清空（不标损坏，语义为"空"）+ 审计 reloaded |
| reloaded 审计事件 | `cache()` 热重读发生时经 event_bus 发 `authorization_decision(reloaded, approval_cache)` |

## 评审返工后补充（同日）

- P1 修复：文件读不到（被删）→ refresh 时显式置 corrupted=true（与 spec「treated as
  corrupted」口径一致）。次生语义：删除→用户再批准→note_approval 落盘合法文件→
  corrupted 清除（文件已被记账修复）。
- P2 修复：load() 改为先 stat 后读（防删除竞态滞留旧批准）；note_approval 注释勘误
  （落盘失败内存命中保留）；events.rs 决策词汇表补 reloaded。
- P2 测试补强：corruption 场景补 approval_cache denied 审计断言（批准落盘会修复文件，
  corrupted 事后为 false 是设计行为，改为断言事件流留痕 + 事后 healed）。
