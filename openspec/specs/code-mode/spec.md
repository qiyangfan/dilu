# code-mode Specification

## Purpose

脚本模式能力域：把模型提交的 JavaScript 放进隔离沙箱执行，所有宿主能力只能经统一门面调用，并受授权引擎与资源上限约束（ADR-0015）。

## Requirements

### Requirement: JS 沙箱隔离

The code-mode sandbox SHALL execute model-submitted JavaScript inside QuickJS with no direct access to the file system, network, processes, or host state; every capability SHALL be reachable only through the injected facade function `call_tool(name, args_json)`.

- 场景：沙箱内 `eval` 尝试访问 `require` / `import` / `process` / `console` 外宿主标识符，
  结果为 ReferenceError 或未定义，不得触达宿主状态。
- 场景：`call_tool` 之外的任何全局注入（除纯 JS 标准内建如 JSON/Math/Array）不得存在。
- 负向验收（红一次）：逃逸用例测试先红后绿——实现完成后重跑证明宿主状态未被触达。

#### Scenario: 沙箱内无宿主直达

- **WHEN** JS 源码访问 require/import/process/文件 API
- **THEN** 执行失败或返回未定义，宿主文件系统与网络无任何变化

### Requirement: 门面同一审批引擎

Sandbox `call_tool` invocations SHALL go through the same authorization path as regular tool calls: registry lookup, `ToolAction` construction, and `ToolContext::run_authorized` evaluation. Permission SHALL only narrow, never widen: the code-mode context inherits the current turn's tier.

- 场景：只读档位下 call_tool("write_file", …) 被拒绝，拒绝结果以 JSON 回传沙箱，
  脚本可继续执行并自行处理失败。
- 场景：未知工具名 call_tool 返回明确错误 JSON，不 panic、不中断沙箱（除非熔断）。

#### Scenario: 只读档位拒绝写入

- **WHEN** 权限档为 ReadOnly 且沙箱调用 call_tool("write_file")
- **THEN** 门面返回授权拒绝 JSON，沙箱继续运行，宿主文件未被修改

#### Scenario: 已注册内置工具可经门面调用

- **WHEN** 权限档为 CommandExecution 且沙箱调用 call_tool("write_file")
- **THEN** 门面经授权引擎执行真实写入并返回结果，每个动作只审批一次

### Requirement: 资源熔断

Every code-mode task SHALL enforce four limits by default: memory cap, stack cap, wall-clock hard timeout, and a call_tool invocation cap. Any breach SHALL terminate execution with a readable error string; the process SHALL NOT panic or hang.

- 场景：JS 无限循环 → 硬超时（interrupt handler）中断，返回超时错误。
- 场景：JS 大对象撑内存 → memory limit 触发，返回内存超限错误。
- 场景：call_tool 次数超过上限 → 门面返回错误 JSON，超限后不再执行新调用。

#### Scenario: 死循环被硬超时中断

- **WHEN** JS 源码为 `while(true){}`
- **THEN** 到达超时上限后返回错误结果，进程存活，无悬挂

#### Scenario: 门面调用按剩余时间截断长命令

- **WHEN** 沙箱内 call_tool("bash") 的前台命令运行时间超过脚本模式剩余预算
- **THEN** 命令在剩余预算内被终止并返回超时错误 JSON，不阻塞整个回合

### Requirement: 默认开启、显式关闭

Code mode SHALL be enabled by default; config `code_mode: false` SHALL disable it. When disabled, the model tool surface SHALL revert to full per-tool definitions and the `code_mode` tool SHALL NOT be registered.

- 场景：默认配置下 build_registry 含 code_mode 工具。
- 场景：配置 `code_mode: false` 时 build_registry 不含 code_mode，
  且所有工具以完整定义直接暴露。

#### Scenario: off 关闭沙箱入口

- **WHEN** 配置 `code_mode: false`
- **THEN** 注册表无 code_mode 工具，模型工具面为逐条全量定义

### Requirement: tool_search 渐进披露

When the registry holds at least a threshold count of tools (default 12), the provider-visible tool surface SHALL narrow to: a tool catalog plus full definitions of `tool_search` and `code_mode`. Masking SHALL NOT delete: tools stay registered and authorization is unchanged.

- 场景：注册 13 个工具 → 默认工具面只含目录 + 两个入口的完整定义。

#### Scenario: 超阈值收窄为目录

- **WHEN** 注册表工具数 ≥ 阈值且 code mode 开启
- **THEN** 传给 provider 的 tools 数组只含 tool_catalog 与 tool_search、code_mode 的完整定义

#### Scenario: 低于阈值全量直出

- **WHEN** 注册表工具数 < 阈值
- **THEN** 传给 provider 的 tools 数组为全部工具完整定义

#### Scenario: tool_search 命中返回完整定义

- **WHEN** tool_search("write") 且注册表含 write_file
- **THEN** 返回 write_file 完整定义（含 input_schema）；子串匹配名称与描述
