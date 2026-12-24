# Design

## Context

`crates/dilu/src/main.rs` 目前只在处理 helper、`tool-docs`、版本和升级命令后构造 `RuntimeBackend`，随后无条件调用 `run_tui(backend)`. `RuntimeBackend::respond` 已经调用 `AgentLoop::respond`，并通过既有配置装配 registry、provider、权限、sandbox、hooks、trust 和 `SessionJournal`。因此 CLI 只需显式选择运行形态，核心 agent 循环仍只有一份。

`LifecycleEvent::to_json` 已提供不含原始工具 payload 的事件视图；`EventBus` 支持同步订阅。事件可以用于机器进度流，最终回答由 `respond` 返回。会话存储仍以现有 append-only、版本化 JSONL 为准。

## Goals / Non-goals

- 目标：脚本能提交一条提示词、得到最终输出、收集安全的运行事件，并在进程退出后找到可复用的会话记录。
- 目标：无 TUI 时，执行路径与交互模式使用相同配置和权限规则；没有审批消费者时不会等待。
- 非目标：常驻服务、并行共用会话、通用 RPC、评测数据集适配、单独的 headless 权限策略。

## Key Decisions

### D0：采用 `dilu run` 子命令，而不是隐式非 TTY 自动切换

`dilu run [--format text|jsonl] [--session-file PATH] [PROMPT]` 明确表达调用方选择。无子命令时继续启动 TUI，降低管道、重定向和已有脚本环境对交互行为的意外影响。参数解析使用标准库，不增加依赖。

被否决备选：仅用 `-p/--print` 改变现有启动形态。它在 Pi、Claude Code 等产品中成立，但 Dilu 已有多个顶层子命令；明确的 `run` 更容易从脚本识别，也不会把新模式塞进默认交互入口。

### D1：复用 `RuntimeBackend` 和 `AgentLoop`

CLI 继续通过 `RuntimeConfig` 与 `RuntimeBackend::new_with_mcp` 装配运行时，然后调用现有 `respond`。同一套 provider、模型、工具注册表、trust、hooks、sandbox、权限档和 tool-call 预算生效。禁止复制一套只供评测使用的简化 agent loop。

### D2：单次运行按一个 user prompt 定义

位置参数存在时将其作为提示词；没有位置参数时读取标准输入直到 EOF。提示词为空时失败；无参数且标准输入是终端时直接报告用法错误，避免意外等待。一个 prompt 可包含 AgentLoop 现有的多个 provider/tool 往返；响应结束或失败后进程退出。

`--session-file PATH` 覆盖 `DILU_SESSION_FILE`，并沿用 `SessionJournal` 对新建或已存在文件的处理。用户应为每个并行 worker 指定独立路径；本 change 不声称支持同一会话文件的多进程互斥。

### D3：文本输出保持简单，JSONL 用于机器观察

默认 `text` 将最终回答写到 stdout；启动警告和诊断写到 stderr，避免污染答案。`jsonl` 每行是一个 UTF-8 JSON 对象，包含 `schema_version: 1` 和 `type`：

- `run.started`：运行开始；
- `lifecycle`：包装现有 `LifecycleEvent::to_json` 的摘要事件；
- `run.completed`：含最终回答；
- `run.failed`：只标记运行失败；详细错误仍走标准错误，事件不复制 provider 或工具错误原文。

生命周期事件不带原始工具输入或输出，只有现有事件允许的工具名、输入摘要、决策、耗时和 provider 摘要。最终回答按用户所选输出格式返回。参数解析或 runtime 装配在事件流开始前失败时，错误写 stderr 并以非零状态退出；运行已经开始后，JSONL 发 `run.failed` 再以非零状态退出。

被否决备选：只输出最终 JSON 文档。它无法让 benchmark driver 区分“启动失败、正在运行、工具完成和最终完成”，而现有事件总线已经提供低敏摘要事件。

### D4：headless 保留审批拦截器，不连接交互审批网关

当前 `RuntimeBackend` 把 `ApprovalGate` 同时作为 `ApprovalInterceptor` 和 `ApprovalGateway` 交给 AgentLoop。TUI 会接收网关请求；headless 没有这个消费者，若保留网关则请求会排队并等默认 120 秒超时。

非交互运行保留同一审批拦截器，使权限档、已存在的批准缓存与收紧规则继续生效；不提供交互 gateway。按 `application-permissions` 现有契约，必须由人批准且没有可用批准依据的动作立即拒绝并写审计。不得自动批准，也不新增 `--yolo` 一类绕过开关。

### D5：机器输出不是 session journal

JSONL stdout 是本次进程的短期运行状态接口，不取代 Dilu 会话文件，也不作为会话迁移格式。评测要审查完整对话或工具轨迹时，调用方用 `--session-file` 指定文件并读取现有 session schema；stdout 事件不复制完整 transcript。

## Risks and Mitigations

- JSONL 字段一旦被脚本依赖就成为接口：首版只定义 schema version、事件类型和必要载荷，并用契约测试固定；新增不兼容字段语义时升版本。
- TUI 与 headless 的审批接线若共用错误：分别测试 gateway 有消费者时仍能交互，以及 headless 无 gateway 时立即拒绝和审计。
- 多 worker 复用同一 session path 可能破坏记录：文档明确一 worker 一路径；本 change 不承诺跨进程锁。
- benchmark 要求更完整的轨迹或 token 计量时：用当前 session schema和事件字段能满足的部分先评估；不在本 change 中暴露工具原文或推断缺失的 token 用量。

## Test Strategy

- CLI 单元测试覆盖命令分派、位置参数、stdin、空提示词、格式错误和 session-file 参数优先级。
- runtime 测试使用 fake provider，证明单次成功响应后退出、不启动 TUI，且原会话记录仍可读。
- 安全测试证明只读允许的动作可按既有规则完成；需要人审批的动作无等待、无执行、写入拒绝审计；headless 不改变 TUI 审批行为。
- 输出测试验证 stdout/stderr 分离、JSONL 每行可解析、版本和事件类型稳定、事件不含原始工具输入/输出、失败状态非零。
- 完成实现后执行 `make check`；本 proposal 阶段只运行 OpenSpec strict validation，不运行代码测试。
