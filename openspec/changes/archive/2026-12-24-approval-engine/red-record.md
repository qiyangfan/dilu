# 红记录：approval-engine（测试先行，2026-12-24）

先红（实现前运行 `cargo test -p dilu-core --locked --test approval_engine`）：

```
error[E0432]: unresolved import `dilu_core::approval`
error[E0433]: cannot find `approval` in `dilu_core`
```

红档清单（测试名 → 证明的安全语义）：
1. `red_interceptor_denies_execution_action_the_tier_would_allow` — 拦截器只收紧
2. `red_ask_without_gateway_denies` — 无 gateway fail closed
3. `red_write_tier_cache_entry_does_not_satisfy_execution_request` — rank 单向覆盖
4. `red_corrupted_cache_file_disables_cache` — 缓存损坏 fail closed
5. `red_reviewer_deny_verdict_still_prompts` — 裁决建议不直接拦截，仍走用户
6. `red_reviewer_failure_and_allow_verdict_both_prompt` — 裁判失败/allow 都必须问用户
