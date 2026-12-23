# plugin_manager：模型可用的本地插件列出 / 启用 / 停用

## Why

ADR-0016 决策 3/7 要求 plugin_manager 作为模型可用工具：列出 / 启用 / 停用本地插件，
热启停语义为「遮蔽而非删除」（注册表保留定义，不破坏可审计性）。当前注册表没有停用概念，
模型无法查看或变更自身工具面。

## What Changes

1. `PluginRegistry` 增加内部停用集合：`set_enabled(id, enabled)`、`list_plugins()`；
   停用后 `get`/`tool`/`provider`/`web_search_provider`/`summary_executor`/
   `tool_definitions`/`first_summary_executor` 一律遮蔽该插件（返回 None / 不含其定义），
   注册表条目与 `descriptor()` 保留。
2. `AgentLoop` 注入 `plugin_manager` 虚拟工具定义（与 tool_catalog/tool_search 同型，
   不进注册表），动作 `list` / `enable` / `disable`。
3. 新授权动作 `ToolAction::ManagePlugins`，按执行类审批（AccessClass::Execute）：
   只读档 / 写档拒绝，执行档放行；list 与 enable/disable 同面审批，不设双轨。

## Non-goals

- 不做外部插件安装 / 加载（延后 M3：公开 API 冻结 + 信任分级，ADR-0016 决策 3）。
- 不做哈希信任闸的运行时加载路径（无加载即无闸；hooks 的 .dilu/hooks.lock 闸不受影响）。
- 不做插件状态入会话持久化（M2 审计 / 会话扩展时统一落）。
- 不新增第三方依赖。

## Capabilities

### 新增能力

- `plugin-manager`：本地插件热启停（遮蔽语义）与执行类审批门槛。
