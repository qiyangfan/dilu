# 红绿实录（测试先行）

## 红 1：注册表停用 API 不存在

`cargo test -p dilu-core --locked plugins::` →
`error[E0599]: no method named 'set_enabled' found for struct 'PluginRegistry'`
`error[E0599]: no method named 'list_plugins' found for struct 'PluginRegistry'`

## 红 2：plugin_manager 工具未实现

`cargo test -p dilu-core --locked agent::tests::plugin_manager` →
`plugin_manager_is_denied_below_command_execution_tier ... FAILED`
（断言 denied 失败：实际回传 "Tool is not registered."）

## 绿

实现后 `cargo test --workspace --locked` → 295 passed / 0 failed；
负向验收（只读档拒绝）：`plugin_manager_is_denied_below_command_execution_tier` 绿，
断言工具消息含 "denied" 且 `registry.tool("probe_tool")` 保持 Some（停用未生效）。
clippy -D warnings / fmt 全绿（修一处多余 mut 后）。
