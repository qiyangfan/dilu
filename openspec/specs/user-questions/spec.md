# user-questions Specification

## Purpose

让交互式 Agent 能用结构化选项向用户收集偏好和缺失信息，并能清楚表达用户回答、超时采用推荐项或取消的区别。此能力只提供信息，不授予执行权限。

## Requirements

### Requirement: Agent can ask structured user questions

交互式根 Agent SHALL 向模型提供 `ask_user_question` 工具。每次调用 SHALL 包含 1 至 4 个问题；每题含题目文本、选项列表（零个或多个）、是否多选和可选推荐选项 ID，界面始终允许填写 `Other` 自定义文本。选项标识 SHALL 同题唯一且不得使用保留的 `Other` 标识（不区分大小写）。单选题的 `Other` 与列出的选项互斥；多选题可同时提交选项与 `Other`，有选项时也可提交空集合。零选项题仅在 `wait_forever` 下允许为纯自由文本题。

#### Scenario: Submit an intentionally empty multi-select answer
- **GIVEN** 一个有多选选项的问题
- **WHEN** 用户不选择任何选项也不填写 `Other` 并确认
- **THEN** 工具结果包含该题 `selected` 为空数组且 `other` 为 `null`，状态为 `answered`

#### Scenario: Answer with both options and Other
- **GIVEN** 一个多选问题同时包含选项和 `Other`
- **WHEN** 用户选择至少一个选项并提交非空 `Other` 文本
- **THEN** 工具结果为该题同时保留已选选项 ID 列表和原样自定义文本

#### Scenario: Keep single-select Other exclusive
- **GIVEN** 一个单选题同时有选项和 `Other`
- **WHEN** 用户填写非空 `Other` 文本并提交
- **THEN** 该题 `selected` 为空数组、`other` 为原样文本，不会同时返回已选选项

#### Scenario: Answer a free-text-only question
- **GIVEN** 无限等待模式下某题没有选项
- **WHEN** 用户输入非空 `Other` 文本并确认
- **THEN** 该题 `selected` 为空数组、`other` 为原样文本，且不能以空文本确认

### Requirement: Question results use JSON with explicit settlement source

工具结果 SHALL 使用结构化 JSON。`answered` 与 `recommended_timeout` 结果 SHALL 为 `{"status":"...","answers":[{"selected":["id"],"other":null}]}`：`answers` 与题目等长且按题目顺序排列，`selected` 按请求选项原顺序列出稳定 ID，`other` 为 `null` 或用户原样非空文本；超时结果的 `other` 恒为 `null` 且 `selected` 是请求中显式推荐子集。取消结果 SHALL 为 `{"status":"cancelled","message":"..."}`，不含 `answers`，并带英文提示引导模型声明合理假设后继续；取消不得解释为选项答案或授权决定。

#### Scenario: Return selected options in order
- **GIVEN** 模型提交了有效的结构化问题
- **WHEN** 用户提交选项答案
- **THEN** 工具结果按题目和选项原顺序返回所选选项标识、`other` 为 `null` 和 `answered` 结算状态

#### Scenario: Return cancellation without answers
- **GIVEN** 用户取消待答问题
- **WHEN** 工具调用结束
- **THEN** 工具结果只有 `cancelled` 状态和声明假设的英文提示，不包含 `answers`

### Requirement: Other custom text is preserved and blank text rejected

`Other` 自定义文本 SHALL 原样保留（不裁剪），最多 4000 个 Unicode 标量；只含空白的文本 SHALL 视为空，不得作为自定义答案提交。单选题 SHALL NOT 仅以空 `Other` 完成作答；多选题空白 `Other` SHALL 等同未选择自定义项，且有选项时仍可按当前选项集合确认。

#### Scenario: Preserve Other text verbatim
- **GIVEN** 用户输入首尾带空格的 `Other` 文本
- **WHEN** 用户确认该题且文本并非只含空白
- **THEN** 工具结果保留包括首尾空格在内的原始文本

#### Scenario: Submit an empty custom answer
- **GIVEN** 用户聚焦 `Other` 文本输入但未输入任何非空白文本
- **WHEN** 用户尝试提交该题答案
- **THEN** 单选且没有有效选项时不能确认；多选题空 `Other` 等同于 `other` 为 `null`，且仅在题目有选项时才可提交空选项集合

### Requirement: Question request structure is validated before display

工具 SHALL 在展示任何问题前完整校验请求，拒绝任一对象层的未知字段；无效请求 SHALL 返回带 `code` 为 `invalid_input` 的类型化错误，不进入等待、不猜测或截断输入。`questions` 必填且长度为 `1..=4`；每题必填去除空白后非空且最多 1000 个 Unicode 标量的 `question`、必填的 `options` 数组（最多 8 项）和可省略、默认 `false` 的 `multi_select`。

#### Scenario: Reject unknown or oversized fields
- **GIVEN** 请求在顶层、问题或选项对象包含未知字段，或题目文本超过 1000 个 Unicode 标量
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误，不静默忽略或截断

#### Scenario: Reject invalid option cardinality
- **GIVEN** 请求的问题数量不在 `1..=4`，或某题选项数量超过 8
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误，不展示任何问题

### Requirement: Question option identifiers and labels are validated

每个选项 SHALL 必填 `id` 与 `label`。`id` 长度 SHALL 为 1–64 个 Unicode 标量，去除首尾后非空且本身首尾无空白，同一题内区分大小写唯一，且不得为不区分大小写的 `Other`。`label` 去除空白后 SHALL 非空且最多 200 个 Unicode 标量；原题面与标签 SHALL 保留用于显示。

#### Scenario: Reject duplicate or reserved option identifiers
- **GIVEN** 某题的选项标识重复，或使用大小写不同的 `other` 等保留标识
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误

#### Scenario: Reject blank or oversized labels
- **GIVEN** 某选项标识为空或首尾带空白，或标签只含空白或超过 200 个 Unicode 标量
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误

### Requirement: Question recommendations are validated in every wait mode

若提供 `recommended`，其中每个 ID SHALL 精确存在于该题选项、不得重复、不得通过 `Other` 表示。单选题出现 `recommended` 时 SHALL 恰好包含 1 个 ID；多选题可为任意不重复子集（允许空数组）。`recommended_after_timeout` 模式 SHALL 额外要求每题提供 `recommended` 且至少有一个选项，因此单选题恰好一个推荐、多选题可为空集且零选项题无效；`wait_forever` 模式允许省略 `recommended`。

#### Scenario: Reject invalid recommendation identifiers in any wait mode
- **GIVEN** 任一等待模式下，某题的推荐选项标识列表包含不存在于该题选项或保留 `Other` 标识的引用
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误，不等待也不猜测答案

#### Scenario: Reject a timed request without recommendations
- **GIVEN** 用户启用了 `recommended_after_timeout`，但至少一题的推荐选项标识列表缺失
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误，不等待也不猜测答案

#### Scenario: Reject zero-option timed questions
- **GIVEN** 用户启用了 `recommended_after_timeout` 且某题没有选项
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误

#### Scenario: Reject a single-select recommendation with too many IDs
- **GIVEN** 任一等待模式下某单选题的 `recommended` 给出超过一个选项标识
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具在展示问题前返回 `invalid_input` 类型化错误

### Requirement: Question wait policy is configured globally

交互式运行 SHALL 支持配置 `user_question.wait_mode` 为 `wait_forever` 或 `recommended_after_timeout`，默认值 SHALL 为 `wait_forever`。配置 `user_question.timeout_secs` SHALL 默认 `300`，只控制 `recommended_after_timeout` 的计时，且仅接受 `1..=3600` 的整数；该字段出现时即使模式为 `wait_forever` 也 SHALL 做语法校验，非法模式或越界值 SHALL 在启动时失败而不是静默回落。模型 SHALL NOT 通过单次工具请求切换等待策略。

#### Scenario: Wait indefinitely by default
- **GIVEN** 用户没有设置等待模式
- **WHEN** Agent 展示问题且用户尚未提交答案
- **THEN** 系统持续等待用户，不自动选择答案

#### Scenario: Reject invalid wait configuration
- **GIVEN** 配置了未知的等待模式，或超时时长不在 `1..=3600`
- **WHEN** 程序读取运行配置
- **THEN** 启动失败并报告配置错误，不进入交互式提问

### Requirement: Question timeout settles the whole batch with recommendations

计时 SHALL 仅在交互 TUI 中从整组问题首次显示时开始，为整批答卷共用，不因切到下一题重置；审批冻结问题期间计时 SHALL 暂停，审批结算并恢复问题后 SHALL 从剩余时长继续。截止时若整份答卷尚未提交，系统 SHALL 丢弃临时选择及之前题目已确认但尚未随整份提交的答案，并以每题显式推荐项结算整份答卷，标记为 `recommended_timeout`；不得保留或生成自由文本答案。提交、取消、超时和硬打断 SHALL 共用单一结算点，只有第一个生效的事件决定结果。

#### Scenario: Adopt declared recommendations at timeout
- **GIVEN** 用户启用了 `recommended_after_timeout` 且每题都有有效推荐答案
- **WHEN** 配置的等待时长结束前用户没有提交完整答卷
- **THEN** 工具返回请求中明确给出的推荐项，并标记 `recommended_timeout`

#### Scenario: Timeout discards partially confirmed answers
- **GIVEN** 定时模式的问题组有多题，用户已确认前面题目但尚未提交最后一题
- **WHEN** 剩余时间到期
- **THEN** 整组答卷以每题的显式推荐项结算，之前确认的临时答案被丢弃，结果标记 `recommended_timeout`

#### Scenario: Timer pauses while approval freezes the question
- **GIVEN** 问题处于定时等待且已显示部分剩余时间，此时后台审批请求到达
- **WHEN** 审批界面保持待答超过原始剩余时长
- **THEN** 问题不会在冻结期间超时；审批结算并恢复问题后才从暂停的剩余时长继续倒计时

### Requirement: Question cancellation is distinct from an answer

系统 SHALL 将取消作为独立结算结果返回，不得把取消解释为选项答案或授权决定。硬打断 SHALL 能结束待答问题，不得被问题等待拦截。问题网关不存在时（例如 headless、子代理或旧上下文直接调用），工具 SHALL 立即返回带 `code` 为 `interactive_input_unavailable` 的类型化错误。请求已交给界面后，回答通道断开或界面退出 SHALL 立即以 `cancelled` 结算，不得无限期悬挂等待。

#### Scenario: Interrupt a waiting question
- **GIVEN** Agent 正在等待问题答案
- **WHEN** 用户发出硬打断
- **THEN** 问题等待先结束并返回取消结果，随后当前回合按硬打断规则停止

#### Scenario: Settle a question whose answer channel is gone
- **GIVEN** 问题待答且回答通道已断开（例如界面已退出）
- **WHEN** 工具仍在等待答案
- **THEN** 等待立即以 `cancelled` 结算，工具线程不悬挂

#### Scenario: Reject a call without an interactive gateway
- **GIVEN** 工具被执行时没有交互式问题网关
- **WHEN** 模型调用 `ask_user_question`
- **THEN** 工具立即返回 `interactive_input_unavailable` 类型化错误，不等待也不采用推荐答案

### Requirement: Question prompts and approval prompts are mutually exclusive

系统 SHALL NOT 以叠层或队列方式同时展示用户问题与审批提示；二者共用输入区上方的同一决策区域。审批正在等待用户时收到问题调用，问题工具 SHALL 通过自己的应答端返回类型化 `interaction_busy` 错误且不得改变审批状态。问题正在待答或被审批冻结时收到另一个问题调用，后到请求 SHALL 返回 `interaction_busy` 且不得覆盖或取消现有问题。问题待答期间经继承审批网关到达的审批请求（后台子代理或后台任务）SHALL 优先展示：问题模态 SHALL 冻结暂存并保留所有已输入状态和剩余时间，审批结算后恢复问题作答。同一轮事件轮询中审批到达优先于问题超时结算。

同一时刻 SHALL 只有一套输入路由和终端鼠标报告：审批待答时只有审批接收键盘和鼠标事件，冻结的问题不接收；审批结算后再路由给问题。终端鼠标报告在审批或问题任一表面可见时保持开启，全部不可见时关闭。

#### Scenario: Reject a question while approval is pending
- **GIVEN** TUI 正在等待一个工具动作审批
- **WHEN** Agent 同时调用 `ask_user_question`
- **THEN** 问题工具返回 `interaction_busy`，原审批提示继续等待且不被覆盖

#### Scenario: Reject a second question while one is pending
- **GIVEN** 一个问题正在待答或因审批而冻结
- **WHEN** Agent 发起另一个问题调用
- **THEN** 后到调用立即返回 `interaction_busy`，现有问题的选择、文本和计时保持不变

#### Scenario: Approval arrives while a question is open
- **GIVEN** 问题模态待答，后台子代理或后台任务经继承审批网关发起审批
- **WHEN** 审批请求到达
- **THEN** 审批区优先展示，问题模态冻结暂存、已做选择和剩余时间保留，输入路由切换到审批且冻结的问题不接收鼠标点击

#### Scenario: Resume a stored question after approval settles
- **GIVEN** 问题模态因审批到达而暂存
- **WHEN** 审批被批准或拒绝而结算
- **THEN** 问题模态恢复作答，暂存的选择、当前题号和 `Other` 文本保留，计时从剩余时间继续，输入路由切回问题模态

#### Scenario: Hard interrupt while approval freezes a question
- **GIVEN** 审批提示正在显示且其下冻结着一个待答问题
- **WHEN** 用户发出硬打断
- **THEN** 审批先按既有规则被拒绝，冻结问题同时以 `cancelled` 结算，随后回合停止

### Requirement: Question exchanges preserve existing session compatibility

问题调用和结算结果 SHALL 以现有消息记录格式追加保存，并明确区分用户回答、超时采用和取消。此行为 SHALL NOT 改变会话记录格式版本；既有会话无需迁移且必须继续可读。问题调用仍属于普通工具调用，既有 hook/trace/审计生命周期可观察其事件且 `pre_tool_use` veto 可按既有规则阻止调用；问题答案 SHALL NOT 生成授权事件或写入审批缓存。

#### Scenario: Replay a settled question
- **GIVEN** 会话记录中包含问题工具调用和结算结果
- **WHEN** 现有会话重放流程读取该记录
- **THEN** 原问题与带结算来源的结果保持可读，且不需要格式迁移

#### Scenario: Hook veto can stop a question call
- **GIVEN** 一个已启用的 `pre_tool_use` hook 否决 `ask_user_question` 调用
- **WHEN** 模型发起问题调用
- **THEN** 调用按既有 hook 拒绝路径结束，不展示问题、不生成审批决定，也不改变授权状态

### Requirement: Question UI explains where answers go

问题界面 SHALL 告知用户回答会写入本地会话并发送给当前配置的模型；工具定义 SHALL 指示模型不得索取密码、API key、token 或其他凭据。

#### Scenario: Show answer handling notice
- **GIVEN** TUI 展示待答问题
- **WHEN** 用户阅读问题界面
- **THEN** 界面能看到答案会写入本地会话并发送给当前模型的提示
