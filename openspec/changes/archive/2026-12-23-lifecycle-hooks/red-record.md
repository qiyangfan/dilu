# 红阶段记录（lifecycle-hooks）

## 1.1 模块壳红

日期：2026-12-23
命令：引用 `dilu_core::events` / `dilu_core::hooks` 编译（模块未建时）
结果：`error[E0433]: could not find events/hooks in dilu_core`——模块不存在即红。

## 1.3 安全/权限双红（测试先行）

日期：2026-12-23
命令：`cargo test -p dilu-core --locked hooks::tests::changed_config_is_rejected_without_confirmation hooks::tests::read_only_tier_skips_hook_execution`
（实现前形态：load_hooks_config 无信任闸直接返回配置；HookSubscriber 无档位判定直接执行）

红 1 `changed_config_is_rejected_without_confirmation`：
断言失败——变更后的配置被正常加载（Expected TrustGate error, got Ok），lock 未被检查。
红 2 `read_only_tier_skips_hook_execution`：
断言失败——只读档下 hook 脚本照常执行，marker 文件被创建（hook must not run under read-only tier）。

## 绿记录

命令：`cargo test -p dilu-core --locked`
结果：126 unit + 4 integration 全绿（两红测试转绿 + 9 个新语义/守护测试）；
`cargo clippy -p dilu-core --all-targets --locked -- -D warnings` 绿；
`cargo fmt --all -- --check` 绿。

## P2-1 返工红绿（观测通道补挂）

日期：2026-12-23
评审发现：attach_hooks 只挂 veto 通道，session_start/post_tool_use hook 生产路径不执行（收下不跑）。
返工：attach_hooks 补挂观测通道（subscribe_veto + subscribe 双挂载；on_event 对 PreToolUse 早返回防重复执行）。
验证：hooks 12 测试全绿（含 session_start/post_tool_use 匹配、ReadOnly 跳过、deny 语义）；
`cargo test -p dilu-core --locked hooks::` 12 passed / 0 failed。
