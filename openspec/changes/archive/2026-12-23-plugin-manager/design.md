# plugin-manager 设计

## D1 遮蔽状态放注册表内部（Arc<Mutex<BTreeSet<String>>>）

被否决备选：注册表外挂 `HashSet` 由宿主维护——宿主每次分发工具前都要带状态，容易漂移；
且 `AgentLoop` 只持 `&PluginRegistry`，外挂状态要穿透两层借用。停用集是注册表的内在状态，
`Arc` 内部可变让 `set_enabled(&self)` 在共享引用上生效。锁中毒 fail closed：
`is_enabled` 中毒一律视为停用（`unwrap_or(false)`），停用集合自身操作报 `StatePoisoned`。

## D2 停用 = 遮蔽而非删（ADR-0016 决策 7）

`plugins` BTreeMap 条目永不删除；停用只影响读取路径（capability 获取与定义列举）。
`descriptor()` 保留——plugin_manager 的 list 动作要能列出停用插件。
重新启用即恢复，无需重建注册表。

## D3 授权：单一动作面 ToolAction::ManagePlugins，执行类审批

被否决备选：list 归 Read、enable/disable 归 Execute——同一工具两个动作类会让
「能看不能动」的中间档出现策略双轨，且 list 返回的插件清单本身不含敏感数据。
统一 Execute：只读档 / 写档整工具拒绝，执行档放行，与 McpCall / Delegate 同型。

## D4 plugin_manager 是 AgentLoop 层虚拟工具

不进注册表：它操作注册表自身，注册表实体工具会造成自引用。
与 tool_catalog/tool_search 同型特判，定义注入 provider 工具面；
目录收窄模式（CatalogWithSearch）保留其完整定义——管理面工具不能被目录模式吞掉。

## D5 授权缓存随停用失效

当前 `ApplicationAuthorizer` 无授权缓存（每次 authorize 直判），停用即生效，无放大窗口。
条款为 M2 授权缓存落地时的验收约束：缓存键必须含工具面版本（启停计数），届时补测试。
