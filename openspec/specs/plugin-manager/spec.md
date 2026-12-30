# plugin-manager Specification

## Purpose

插件热启停：模型经 plugin_manager 工具列出/启用/停用本地注册插件；停用为遮蔽而非删除（注册表条目与列表保留）；按执行类审批，只读/写档拒绝；锁中毒 fail closed（ADR-0016 决策 3/7）。

## Requirements

### Requirement: 注册表支持插件停用与恢复

注册表 `SHALL` 提供按插件 ID 的停用（遮蔽）与恢复操作；未注册 ID 的启停操作 `SHALL` 报错。

#### Scenario: 停用后工具面遮蔽而注册保留

- **WHEN** 对已注册插件执行停用
- **THEN** 该插件不再出现在工具定义列举中，能力查询（tool/provider/web_search/summary_executor）返回空
- **AND** 注册表条目与描述符保留，列表面仍可见该插件且标记为停用

#### Scenario: 恢复后能力立即可见

- **WHEN** 对已停用插件执行恢复
- **THEN** 其工具定义重新出现在工具面，能力查询可取

#### Scenario: 未注册插件启停报错

- **WHEN** 对未注册 ID 执行启用或停用
- **THEN** 返回 UnknownPlugin 错误，注册表状态不变

### Requirement: 模型可经 plugin_manager 工具管理插件

`AgentLoop` `SHALL` 注入 `plugin_manager` 虚拟工具定义（动作 list / enable / disable），
使模型可以列出插件（含类别与启停状态）并启停单个插件。

#### Scenario: 停用动作收窄工具面

- **WHEN** 模型调用 plugin_manager disable 指定已注册工具插件
- **THEN** 工具消息返回确认对象（id + enabled=false）
- **AND** 后续轮次 provider 工具面不含该工具

#### Scenario: 未注册 ID 报错回传

- **WHEN** 模型对未注册 ID 执行 disable
- **THEN** 工具消息返回错误（含 not registered），会话继续

### Requirement: 插件启停按执行类审批

插件启停 `SHALL` 走 `ToolAction::ManagePlugins` 授权动作，按执行类（Execute）审批；
只读档与写档 `SHALL` 拒绝，执行档 `SHALL` 放行；list 与 enable/disable 同面审批。

#### Scenario: 只读档停用被拒且不生效

- **WHEN** 只读授权档下模型调用 plugin_manager disable
- **THEN** 工具消息返回拒绝，注册表停用状态不变，工具面不变

### Requirement: TUI resource management SHALL use plugin-management approval

TUI MCP configuration writes, MCP process changes, and local skill installation SHALL request execute-level plugin-management approval before side effects. Authorization decisions SHALL use the existing approval audit path. Successful MCP state changes SHALL emit a plugin state event containing the server ID and enabled state, without command arguments.

#### Scenario: Deny a TUI management action

- **GIVEN** the permission tier or approval gateway denies plugin management
- **WHEN** the user attempts an MCP configuration or process change, or local skill installation
- **THEN** no configuration, process, or skill files are changed and the denial is audited

#### Scenario: Audit a successful MCP state change

- **GIVEN** plugin management is approved
- **WHEN** the user starts or stops an MCP server
- **THEN** the existing audit stream records the server state change without recording command arguments
