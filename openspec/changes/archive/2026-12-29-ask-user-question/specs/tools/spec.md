# Spec Delta

## ADDED Requirements

### Requirement: User question interactions are not authorized tool actions

系统 SHALL 将 `ask_user_question` 视为纯信息交互，不为它创建文件、进程或网络动作审批。问题答案 SHALL NOT 改变权限档位、审批结果或审批缓存；后续动作仍 SHALL 经过既有授权判定。问题调用仍是普通工具调用，既有 `pre_tool_use`/`post_tool_use` 等 hook、trace 和审计生命周期 SHALL 按既有规则观察它；`pre_tool_use` veto SHALL 能按既有拒绝路径阻止问题调用，不展示问题、不生成授权事件。问题工具 SHALL NOT 新增审批事件类型或审计事件类型。

#### Scenario: Ask for information without action approval
- **GIVEN** 交互式会话中的模型需要用户提供偏好或缺失信息
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 系统呈现问题而不创建工具动作审批请求，不写审批缓存

#### Scenario: Hook veto stops a question call
- **GIVEN** 一个已启用的 `pre_tool_use` hook 否决 `ask_user_question` 调用
- **WHEN** 模型调用该工具
- **THEN** 调用按既有 hook 拒绝路径返回错误，不展示问题，也不改变授权状态

#### Scenario: Question answer does not authorize a later action
- **GIVEN** 用户已回答问题，模型随后请求一个未被现有授权策略允许的动作
- **WHEN** 系统检查该动作的授权
- **THEN** 系统拒绝该动作，且不把问题答案或审批缓存视为授权

### Requirement: Question tool visibility follows interactive capability

`ask_user_question` SHALL 只对拥有交互式问题网关的根交互 Agent 模型可见。模型可见工具定义、`tool_catalog`、`tool_search` 结果和直接执行 SHALL 使用同一交互能力过滤规则：无网关的 headless 运行、btw 旁路会话、通用子代理和角色子代理均不得看到或调用该工具；直接按名调用 SHALL 返回带 `code` 为 `interactive_input_unavailable` 的类型化错误，不等待也不采用推荐项。子代理 SHALL NOT 从父级 `ToolContext` 继承问题网关。根交互 Agent 即使使用 code mode 目录模式，其自身模型可见工具定义和目录/搜索仍 SHALL 包含该工具（根模型可以直接调用，脚本不能经门面调用）。

#### Scenario: Root interactive agent sees the question tool
- **GIVEN** 一个具备交互式问题网关的根 Agent 正在构造模型可见工具面
- **WHEN** 它生成直接工具定义、工具目录或搜索结果
- **THEN** `ask_user_question` 出现在这些模型可见结果中

#### Scenario: Subagents cannot see or directly call the question tool
- **GIVEN** 一个没有角色 allowlist 的通用子代理，或一个角色子代理
- **WHEN** 子代理构造工具定义、目录/搜索结果或直接调用 `ask_user_question`
- **THEN** 所有工具可见面都排除该工具，直接调用返回 `interactive_input_unavailable` 类型化错误且不等待

#### Scenario: Headless and btw surfaces exclude the question tool
- **GIVEN** 运行时没有交互式问题网关（例如 headless 运行或 btw 旁路会话）
- **WHEN** 模型查询工具定义、工具目录或搜索结果
- **THEN** 结果不包含 `ask_user_question`

### Requirement: User questions are unreachable from code mode

code mode 的 `call_tool` 门面 SHALL 在授权或执行前识别交互能力工具，并对 `ask_user_question` 立即返回带 `code` 为 `interactive_input_unavailable` 的类型化错误，脚本 SHALL NOT 在执行中途阻塞在用户输入上。`ask_user_question` 不提供动作授权面。脚本侧的拒绝对根交互模型仍可见目录中的工具名没有影响，但脚本绝不能经 `call_tool` 触发问题展示或等待。

#### Scenario: Reject ask_user_question from the code-mode facade
- **GIVEN** code mode 沙箱正在执行模型脚本
- **WHEN** 脚本经 `call_tool` 调用 `ask_user_question`
- **THEN** 门面立即返回 `interactive_input_unavailable` 类型化错误，不出现等待用户输入的阻塞，也不改变动作审批或审计

#### Scenario: Root catalog still exposes the tool while the code-mode facade rejects it
- **GIVEN** 根交互 Agent 启用了 code mode 并查询工具目录
- **WHEN** 根模型查看目录结果
- **THEN** 目录可以包含它可直接调用的 `ask_user_question`，但同一会话中的 code mode 脚本通过 `call_tool` 调用该名称仍立即得到 `interactive_input_unavailable` 错误
