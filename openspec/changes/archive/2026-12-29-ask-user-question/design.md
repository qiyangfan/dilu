# Design

## Context

见 proposal.md - Why。`ask_user_question` 通过 ADR-0016 的 native 插件注册表注册；`AgentLoop` 执行工具时构造 `ToolContext`，审批网关是可选依赖；工具调用和结果作为普通消息追加到会话记录。TUI 后台线程执行对话，主线程处理终端事件；当前主干已有审批面板（输入区上方同一决策区、键盘与鼠标操作、硬打断先拒绝审批）、`Ctrl+O` 用量面板和 `TerminalSession` 鼠标捕获恢复逻辑。本 change 以该 TUI 基线为准，实施前先把主干同步到工作分支，再在同一交互面上接入问题模态。

本能力只收集用户信息，不能创建或改变授权状态；普通工具权限和动作审批仍由内核当前路径判定。问题工具只对根交互会话的主对话可见：btw 旁路会话没有工具循环，子代理与 headless 没有交互回答通道，code mode 脚本不能阻塞等待用户；这些路径必须在工具定义、工具目录/搜索、直接执行与 code mode 门面都保持一致。

## Goals / Non-Goals

**Goals:**

- 通过一个原生工具支持 1–4 个结构化问题、选项、单选/多选和 `Other` 自定义文本。
- 提供全局配置的 `wait_forever` 与 `recommended_after_timeout` 两种等待策略；推荐内容只能来自模型明确给出的有效选项，超时结算有明确来源。
- 在 TUI 中提供键盘和鼠标操作，明确区分用户回答、超时采用推荐项和取消；问题与审批互斥，硬打断始终可用。
- 问题工具只暴露给交互式根 Agent；无人值守运行和子代理不会看到或使用它。
- 复用现有工具消息持久化和既有 hook/trace/审计生命周期，不升级会话记录格式、不新增审批事件。

**Non-Goals:**

- btw 旁路会话提问、远程答题页、后台问题、问题队列、MCP 转发、子代理提问路由和 code mode 内提问。
- 自动推断或生成推荐答案；对话本身不承担密钥输入或安全授权。
- 重新设计审批网关、审批超时、审计判定或终端整体布局；不新增审计事件类型或配置开关。

## Decisions

### 1. 使用独立的问题网关，不复用审批网关；错误与取消有明确契约

内置 `ask_user_question` 在 native 插件注册表注册为无动作工具（不提供 `Tool::action` 授权面）。在根交互 `AgentLoop` 上增加可选的问题网关；只有交互式根会话注入网关，headless、子代理和 btw 均没有网关。

- 每次问题请求带有独立的一次性应答端和调用 ID；网关等待该应答，自身不设超时，计时与结算由 TUI 负责。这样同一时刻出现第二个请求时可以只拒绝后到者，不覆盖当前请求。
- 网关缺失（headless、子代理、btw 或旧上下文直接调用）返回类型化 `interactive_input_unavailable` 错误，不等待、不采用推荐答案。
- 请求已交给界面后，界面退出或应答端断开按 `cancelled` 立即结算，不悬挂 worker；界面正常取消也返回 `cancelled`。
- 审批正在等待或另一个问题仍处于待答/冻结状态时，新问题请求通过自己的应答端立即返回类型化 `interaction_busy`，不影响现有等待者。
- 工具失败结果使用 JSON `{"error":"<English message>","code":"<code>"}`，`code` 取值固定为 `invalid_input`、`interaction_busy`、`interactive_input_unavailable`。问题工具需要把错误码保留到 AgentLoop 的工具结果和 code mode 门面结果中；其它既有工具的错误 JSON 形状不变。
- 问题工具不调用 `ToolAuthorizer`，不产生批准/拒绝事件，不读写审批缓存；用户回答不改变权限档位。它仍是普通工具调用，既有 `pre_tool_use` hook 可观察并按既有规则否决，`post_tool_use` 等普通工具生命周期事件照常产生；hook 否决不是新的授权语义。

**理由：**审批回答是授权事实，问题回答只是模型输入。独立通道避免把偏好确认误记为授权或污染审批缓存。工具在后台线程阻塞等待是安全的：TUI 主循环仍可处理事件与中断，应答端断开也会结束等待。

**考虑过的替代方案：**把问题伪装成审批请求。否决，因为来源和审计含义不同，还会让动作审批策略决定普通问答是否可用。让工具自己计时。否决，因为 TUI 需要暂停计时和统一结算，双计时会产生竞态。

### 2. 等待策略由运行配置全局控制，不在单次请求里切换

- `DILU_USER_QUESTION_WAIT_MODE=wait_forever|recommended_after_timeout`，缺省 `wait_forever`。
- `DILU_USER_QUESTION_TIMEOUT_SECS` 缺省 `300`，有效范围 `1..=3600`；只控制 `recommended_after_timeout` 的计时，不改变 `DILU_APPROVAL_TIMEOUT_SECS`。变量即使在该模式外出现也做语法校验，非法值拒绝启动（fail closed）。
- 非法模式或越界时长在启动时返回配置错误，不静默回落缺省值。模型不能逐题设置等待时间或在工具请求里切换全局模式。
- 运行时配置同时交给根交互 `AgentLoop`（工具在展示前按模式校验请求）和 TUI（展示策略与执行计时）；两者来自同一份 `RuntimeConfig`。
- 计时从整组问题首次显示时开始，是整份答卷共用的时长，不因切到下一题重置。TUI 以单调时钟计算剩余时间；审批冻结期间暂停计时，审批结算并恢复问题后从剩余时间继续。
- 截止时若整份答卷尚未提交，丢弃包括已确认前面题目在内的全部未提交答案，整组按每题显式推荐项结算并标记 `recommended_timeout`；绝不生成自由文本答案。
- `recommended_after_timeout` 下每题必须提供完整有效推荐；单选恰好一个，多选可为任意子集（允许空集，但题目必须至少有一个选项，零选项题无法满足推荐要求）。推荐标识合法性在两种模式下都校验，缺失或无效在展示前返回 `invalid_input`。
- 默认永久等待，避免未显式设置时替用户做决定。

**考虑过的替代方案：**默认 300 秒后自动采用推荐项。否决，因为会把未确认建议变成事实；`wait_forever` 仍可被用户取消或打断，headless 则完全隐藏工具。

### 3. 请求严格校验，结果携带唯一结算来源

请求 JSON 形状：

```json
{
  "questions": [
    {
      "question": "string",
      "options": [{"id": "string", "label": "string"}],
      "multi_select": false,
      "recommended": ["option-id"]
    }
  ]
}
```

字段与边界（超出或结构不符一律 `invalid_input`，不猜测、不改写、不截断）：

- 顶层 `questions` 必填，长度 `1..=4`；未知字段在顶层、问题、选项任一层都拒绝。
- 每题必填 `question` 与 `options`（数组可为空）；`multi_select` 可省略，默认 `false`；`recommended` 可省略。`question` 去除空白后非空，最多 1000 个 Unicode 标量；空问题无效。
- `options` 最多 8 项。每项必填 `id`、`label`；`id` 长度 1–64 个 Unicode 标量，不能为空或首尾带空白，同一题内区分大小写唯一，且不得与保留标识 `Other`（不区分大小写）相同；`label` 去除空白后非空，最多 200 个 Unicode 标量。原文本保留用于显示。
- `recommended` 中的 ID 必须精确匹配本题选项、不得重复、不得是 `Other`。单选有 `recommended` 时必须恰好 1 项；多选可为任意不重复子集（允许空数组）。`wait_forever` 可省略；`recommended_after_timeout` 必须存在且每题有至少一个选项。
- 零选项题允许在 `wait_forever` 下作为纯自由文本题，界面仍显示 `Other` 并要求非空文本；`recommended_after_timeout` 下零选项题无效。
- `Other` 自定义文本最多 4000 个 Unicode 标量；界面原样保留输入（不裁剪），只含空白视为空，不作为自定义答案提交。单选题的选项与自定义文本互斥；多选题可同时提交选项和自定义文本。

结果 JSON 形状：

```json
{"status":"answered","answers":[{"selected":["option-id"],"other":null}]}
{"status":"recommended_timeout","answers":[{"selected":["option-id"],"other":null}]}
{"status":"cancelled","message":"Question cancelled without an answer. Continue with reasonable assumptions and state them."}
```

- `answered` 与 `recommended_timeout` 的 `answers` 与题目等长且按题目顺序排列；`selected` 按请求选项原顺序列出稳定 ID；`other` 为 `null` 或原样非空文本。`recommended_timeout` 的 `other` 恒为 `null`，`selected` 就是显式推荐子集（单选一个、多选可为空）。
- 用户回答允许多选提交空集合（仅当该题有选项）或同时选选项与自定义文本；单选题不得同时有选中选项和非空 `other`。取消结果不包含 `answers`，只带说明让模型声明假设并继续。
- TUI 一次只提交整份答卷，按题目顺序前进；已确认的上一题不能在界面返回修改。取消、硬打断或超时丢弃整份未提交答卷（包括前面已确认的题），不会把部分输入当作用户回答。
- 上述边界在工具请求与界面输入两端一致；界面不接受超过上限的输入字符，工具仍对模型传入的整个请求做完整校验。

**理由：**严格边界避免超大内容、重复 ID、保留标识歧义和缺失推荐导致界面无法结算；先展示前校验保证无效请求不会进入等待。

### 4. TUI 模态复用审批决策区，冻结、计时和输入路由只有一套规则

问题面板渲染在输入区上方的同一决策区（当前 `areas[2]`），与审批面板互斥：审批待答时显示审批，否则显示问题。面板高度按内容自适应；空间不足和审批面板一样可隐藏页眉/页脚，但始终保留输入区。问题面板展示当前题号/总题数、题目文本、选项、当前选择、`Other` 输入、推荐标记（仅标记、永不预选）、等待策略（计时模式的剩余时间或永久等待标识）、答案会写入本地会话并发送到当前模型的提示，以及动态文案的 `Confirm`（非最后一题）/ `Submit`（最后一题）与 `Cancel` 控件；文案使用英文。

- 初始焦点在第一项选项；没有选项时聚焦 `Other`。单选/多选初始均不预选任何选项。
- 键盘：`Up`/`Down` 在选项与 `Other` 间移动；`Tab`/`Shift+Tab` 将焦点移到 `Confirm`/`Submit` 与 `Cancel`，`Enter` 激活当前控件；`Space` 切换多选项。单选在某选项上按 `Enter` 或点击立即确认并前进/提交；多选题按 `Space` 切换，按 `Enter`（选项区或确认控件）确认当前题，空集合在有选项时也允许确认。聚焦 `Other` 时输入文本被原样保存，`Enter`/确认控件提交当前题；单选空文本不能确认，多选题空文本等同未选自定义项（若选项非空可继续确认）。`Confirm`/`Submit` 控件使用当前高亮/选择/文本；`Cancel` 只取消问题，不打断回合。
- 鼠标：左键单击单选题选项立即确认；多选单击切换；点击 `Other` 输入区聚焦，点击 `Confirm`/`Submit`/`Cancel` 激活；坐标只对当前渲染的可见表面生效。
- 审批到达问题待答界面时：问题模态（题号、选择、`Other` 文本、已确认的临时答案和剩余时间）冻结并隐藏，审批在决策区展示；审批期间键盘、鼠标和计时都只服务审批，问题不超时、不丢状态。审批结算（批准/拒绝）后恢复问题模态并从剩余时间继续计时；若期间发生硬打断，则审批先拒绝、问题同时取消，再触发回合打断。
- 问题待答或冻结期间，`Ctrl+O` 被忽略且用量面板不得打开；问题首次到达时若用量面板开着则关闭它（不要求删除用量数据）。普通输入草稿在问题打开、取消、回答、超时和打断后保持不变。
- 硬打断键：`Esc`、`Ctrl+I` 及忙碌时第一次 `Ctrl+C` 在问题可见时先向工具发送 `cancelled` 再执行既有硬打断语义；`Ctrl+C` 的两段式退出规则不变。审批可见且问题冻结时，硬打断先按既有规则拒绝审批，再取消冻结问题并触发打断。`Cancel` 控件只发送 `cancelled`，回合继续。
- 单一结算：提交、取消、超时和硬打断只有第一个生效，之后清除计时器和应答端；晚到的按键或计时事件忽略。答完、取消、超时、错误或退出后关闭问题面板并恢复终端状态。
- 鼠标捕获：终端鼠标报告在审批或问题任一表面可见时开启，二者都不可见时关闭；事件只路由给当前优先表面（审批待答时只有审批能接收鼠标，冻结的问题不接收）。所有返回/错误/退出路径继续依赖 `TerminalSession::restore` 关闭捕获并恢复终端。
- 事件轮询顺序：先接收并处理审批到达，再判断问题超时；同一轮两者同时发生时审批先冻结问题，避免在审批界面出现时结算问题。若问题已在上一轮完成结算，则不受后续审批影响。

**理由：**问题与审批共用同一有限区域且审批代表安全决策，必须优先且独占输入；暂停计时避免用户处理审批时问题被偷偷结算。单一状态机和单一结算点比叠加层或两套捕获更易验证。

### 5. 问题工具的可见性由统一的交互能力过滤控制

`Tool`/native 插件增加交互能力标记（默认不需要交互，问题工具返回需要交互）；`AgentLoop` 是否拥有问题网关就是该能力的运行时事实。统一过滤 helper 同时用于模型可见工具定义、`tool_catalog`/`tool_search` 结果、直接工具执行和工具可用性判断：

- 根交互 Agent 有网关：模型定义、目录和搜索包含 `ask_user_question`（包括根模型启用 code mode 目录模式时，根模型仍需知道可以调用它）。
- headless、btw、通用子代理（无角色 allowlist）和角色子代理没有网关：定义、目录、搜索都排除该工具；直接按名调用返回 `interactive_input_unavailable`。不能只靠 `tool_allowlist` 或注册表存在性，因为通用子代理当前拿到 `None` allowlist。
- 子代理构造不会从父 `ToolContext` 继承问题网关；父级回答只存在于父会话。
- code mode 脚本的 `call_tool` 门面在授权/执行前识别交互能力工具并返回 `{"error":"...","code":"interactive_input_unavailable"}`，不等待用户、不改变动作审批或审计；`ask_user_question` 本身没有 `Tool::action`。
- 配置、网关和 `Other` 文本只属于交互式根会话。

**理由：**当前可见工具列表与 code mode 目录都从注册表或 allowlist 派生；分散判断会漏掉通用子代理和目录/搜索。按“是否有交互网关”单一事实过滤，新交互工具也能沿用同一规则。

**考虑过的替代方案：**只在 native 注册时按全局配置开关隐藏。否决，因为 headless 与交互 TUI 共用注册表且需要同一进程内一致语义；也不覆盖子代理。

### 6. headless 从模型可见面排除用户提问

`dilu run` 等无 TUI 路径不向 provider 提供 `ask_user_question` 定义，`tool_catalog`/`tool_search` 也不返回它。模型仍按旧上下文调用该名称时，AgentLoop 直接返回类型化 `interactive_input_unavailable` 错误，不执行工具、不等待、不应用 `DILU_USER_QUESTION_TIMEOUT_SECS`、不采用推荐答案。两种等待策略只在有 TUI 回答通道的交互式运行生效。

**考虑过的替代方案：**headless 开启有限等待后按推荐项继续。否决，因为无人值守时推荐项不是用户选择，还会拖延一次性命令；永久等待则可能永不结束。仅提示模型不要提问也不能替代执行层过滤。

### 7. 复用消息记录，明确隐私与 hook/审计边界

问题工具调用参数和结果沿用既有 assistant/tool 消息追加到会话日志，不增加 session record kind 或版本。回答、`Other` 文本和结算来源会进入会话记录并发送给当前模型；工具描述明确禁止索取密码、API key、token 等凭据，界面显示答案去向提示，不把它宣传为安全输入框。

现有 hook、trace 和审计订阅者仍按普通工具调用观察 `pre_tool_use`/`post_tool_use` 等生命周期事件；`pre_tool_use` veto 可阻止问题调用并走既有拒绝结果。问题回答不产生授权事件、不写审批缓存、不新增审计事件类型，也不改变动作审批判定。取消结果中的说明引导模型声明假设后继续，避免反复重问。

**考虑过的替代方案：**为问题单独建隐藏日志或审计事件。否决，因为模型需要答案才能继续，隐藏会破坏重放并增加双写和迁移面；回答不是授权事实，不应伪装成审批事件。

### 8. 主流 CLI 的交互与无人值守一手资料对照

| 产品 | 交互提问 | 无人值守或 headless 行为 |
|---|---|---|
| Codex CLI | [问题输入源码](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/async_questions/input.rs)支持上下键、Enter、自由文本/Other；[问题面板源码](https://github.com/openai/codex/blob/main/codex-rs/tui/src/bottom_pane/request_user_input/mod.rs)显示普通模式约 120 秒后提交空答案，Plan 模式等待。 | [exec 源码](https://github.com/openai/codex/blob/main/codex-rs/exec/src/lib.rs)明确拒绝 `request_user_input`：`request_user_input is not supported in exec mode`。它不会转为推荐答案。 |
| Claude Code | [Agent SDK 用户输入文档](https://code.claude.com/docs/en/agent-sdk/user-input)说明 `AskUserQuestion` 支持 Other，由宿主完成回答；CLI 的具体按键和鼠标未确认。 | 官方 [headless 文档](https://code.claude.com/docs/en/headless)说明 `--permission-prompts none` 会从可用工具中移除需要用户交互的工具，包括 `AskUserQuestion`。这是调用方显式设置的策略；官方资料没有统一的自动推荐答案超时。 |
| pi ask-user-question | [插件 README](https://github.com/ghoseb/pi-askuserquestion)和[组件源码](https://github.com/ghoseb/pi-askuserquestion/blob/main/src/component.ts)确认上下键、Enter、自定义回答与取消；问题组件的鼠标支持未确认。 | README 说明在 print mode 等非交互会话中，工具会从剩余会话中禁用，避免模型重复调用；没有自动代答或超时采用推荐项。 |
| OpenCode | [question 工具文档](https://opencode.ai/docs/tools)确认选项和自由文本；[TUI 表单源码](https://github.com/anomalyco/opencode/blob/dev/packages/tui/src/routes/session/form.tsx)确认键盘导航。问题选项的鼠标点击未确认。 | v2.3.0 的[非交互执行源码](https://github.com/anomalyco/opencode/blob/v2.3.0/packages/cli/src/run/noninteractive.ts)取消问题，并要求模型“Continue without an answer; make reasonable assumptions and state them.”；其他表单输入会让运行失败。 |
| Kimi Code | [工具文档](https://github.com/MoonshotAI/kimi-code/blob/main/docs/en/reference/tools.md)确认 1–4 题、2–4 个选项、自动附加 Other、多选和后台提问；宿主不支持交互提问时返回失败，并要求 Agent 改用文本向用户提问。[TUI 文档](https://github.com/moonshotai/kimi-code/blob/main/packages/pi-tui/README.md)中的通用列表支持键盘和鼠标，但不能据此确认问题界面也支持鼠标。 | [命令文档](https://github.com/MoonshotAI/kimi-code/blob/main/docs/en/reference/kimi-command.md)将 `kimi -p` 定义为不启动 TUI 的非交互运行；[对应实现变更](https://github.com/MoonshotAI/kimi-code/commit/0325b755db46f865f2dc0bca0d6c3d95ad817fcb)说明无人值守时问题工具立即返回“没人能回答”，不是采用推荐项；文本追问由模型后续处理。不要与已归档的旧 `kimi-cli` 仓库行为混为一谈。 |
| MiniMax Code | [TUI 能力说明](https://github.com/MiniMax-AI/minimax-code/blob/main/docs/tui-capabilities.md)确认问题有独立待答状态。共享 `ask_user` 工具允许设置推荐项。 | `mcode exec` 的[headless runner](https://raw.githubusercontent.com/MiniMax-AI/minimax-code/main/packages/tui/src/headless/runner.ts)把意外提问变成 `INTERACTION_NOT_AVAILABLE` 失败，并拒绝继续有待答问题的会话。另有一条不同路径：工具源码[定义](https://raw.githubusercontent.com/MiniMax-AI/minimax-code/main/packages/agent-tools/src/ask-user/defs.ts)只在 Goal + skip policy 下等待 60 秒后选推荐项（没有推荐项则选第一项），并标明这是自动选择；不能把它推广为 `mcode exec` 的行为。 |
| MiMo Code | [工具文档](https://mimo.xiaomi.com/mimocode/tools)和[问题工具源码](https://github.com/XiaomiMiMo/MiMo-Code/blob/main/packages/cli/src/tool/question.ts)确认选项与自定义回答；按键、鼠标和提问等待时长未确认。 | ACP [说明](https://github.com/XiaomiMiMo/MiMo-Code/blob/main/packages/cli/src/acp/README.md)说默认不暴露 QuestionTool，`MIMOCODE_ENABLE_QUESTION_TOOL=1` 只面向支持交互提示的客户端。Compose `compose:ask` 另有模型/工作流层的无人值守 fallback，会自己选较佳选项；这不等于运行时保证或用户回答。 |
| Step Code | 官方 [ask_user TUI 变更](https://github.com/stepfun-ai/Step-Code/commit/015b1026d38da83f2e4b29b96834e42b0c3e71dc)确认终端内提问和 Other；精确键位、鼠标、提问超时未确认。 | [官方变更记录](https://github.com/stepfun-ai/Step-Code/blob/main/CHANGELOG.md)说明 headless 时模型曾提问后没有工具调用、整轮结束；后来改为提示模型按合理假设继续。这是提示词行为，不是结构化工具的硬拦截或运行时 fallback。 |

**对本 change 的结论：**主流 CLI 的无人值守处理有三种不同保证：运行时拒绝（Codex exec、MiniMax `mcode exec`）、移除交互工具（Claude 显式 `--permission-prompts none`、MiMo ACP 默认配置）以及提示模型绕过提问并做假设（OpenCode、Kimi print、Step；MiMo Compose 也有工作流层 fallback）。后两类模型提示不能代替执行层约束。Dilu 因此在 `dilu run` 中不向模型公布问题工具，并在执行端对旧上下文中的意外调用立即返回类型化错误；不会等待超时或代替用户采用推荐项。

调研基线日期：2026-12-29。只把源码或官方文档能直接确认的行为写成事实；未确认不等于产品不支持。不同产品内部的 ACP、CLI、桌面和 Goal/Compose 模式不互相外推。

## Risks / Trade-offs

- [模型给出错误推荐项] → 两种模式都校验推荐 ID 与单选/多选基数，超时模式在展示前拒绝不完整请求；结果标记 `recommended_timeout`，默认无限等待。
- [用户把凭据填入自由文本] → 工具描述禁止索取凭据，界面提示答案会写入本地会话并发送到当前模型；不宣称这是安全输入框，hook/trace 仍可能观察到普通工具生命周期，日志与隐私边界需在文档说明。
- [鼠标捕获未关闭导致终端异常] → 鼠标报告只在审批或问题表面可见时开启，结算、取消、错误和退出路径关闭，并继续由 `TerminalSession::restore` 兜底。
- [审批与问题并发导致状态丢失或误超时] → 审批优先独占输入，问题状态冻结且计时暂停，审批结算后恢复；单一结算点忽略晚到事件。
- [永久等待使对话线程阻塞] → TUI 主循环不阻塞，可用 Cancel、硬打断或退出结束；headless/子代理从可见面隐藏并在执行点返回类型化错误。
- [更新到主干时 TUI 接线冲突] → 实施前先同步主干并复用当前审批路由、布局和鼠标捕获逻辑，避免按旧 TUI 假设实现。

## Migration Plan

- 默认配置为 `wait_forever`，既有运行不会自动采用模型建议；新工具只在新版本注册，无需数据迁移。
- 问题和答案作为既有消息记录写入，不改变会话记录结构；旧会话无需迁移，新增记录由现有重放路径读取。
- 回退时可从工具注册表移除问题工具；已记录的普通工具调用/结果仍按既有消息格式可读。无需清理会话数据或回滚权限状态。
