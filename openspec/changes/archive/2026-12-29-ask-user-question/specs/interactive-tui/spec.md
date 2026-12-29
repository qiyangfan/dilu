# Spec Delta

## ADDED Requirements

### Requirement: TUI question panel displays prompt, choices, and controls

TUI SHALL 在输入区上方决策区域展示待答问题：当前题号与总题数、题目文本、选项、当前选择、`Other` 输入、推荐标记、等待策略、答案会写入本地会话并发送给当前模型的提示，以及动态文案的 `Confirm`（非最后一题）或 `Submit`（最后一题）和 `Cancel` 控件；文案使用英文。初始焦点 SHALL 在第一项选项，无选项时在 `Other`；单选和多选 SHALL NOT 预选任何选项。

#### Scenario: Show question panel with initial focus
- **GIVEN** 一个问题首次到达并展示
- **WHEN** 用户阅读问题面板
- **THEN** 面板显示题号/总题数、题目、选项、`Other`、推荐标记、等待策略、答案去向提示和确认/取消控件，焦点位于第一项选项或 `Other`，且没有任何选项被预选

#### Scenario: Show dynamic confirm label
- **GIVEN** 问题组包含多道题
- **WHEN** 用户位于非最后一题或最后一题
- **THEN** 确认控件分别显示 `Confirm` 或 `Submit`

### Requirement: TUI supports keyboard navigation and selection

TUI SHALL 让 `Up`/`Down` 在选项与 `Other` 之间移动焦点，`Tab`/`Shift+Tab` 在选项区与 `Confirm`/`Submit`、`Cancel` 控件之间移动焦点，`Space` 切换多选项，`Enter` 激活当前控件。单选在某选项上按 `Enter` SHALL 确认该选项并前进或提交整份答卷；多选在选项区或确认控件按 `Enter` SHALL 确认当前题，题目有选项时允许确认空集合。

#### Scenario: Select an option with the keyboard
- **GIVEN** 一个带可选项的单选问题已打开
- **WHEN** 用户用方向键移动到选项并按 `Enter`
- **THEN** 高亮选项被确认，界面前进到下一题；若是最后一题则提交整份答卷

#### Scenario: Select multiple options with the keyboard
- **GIVEN** 一个多选问题已打开
- **WHEN** 用户在若干选项上按 `Space` 后按 `Enter`
- **THEN** 所选集合被确认，题目有选项时即使集合为空也可确认

#### Scenario: Activate controls via keyboard focus
- **GIVEN** 问题面板已打开
- **WHEN** 用户用 `Tab`/`Shift+Tab` 聚焦 `Cancel` 或确认控件并按 `Enter`
- **THEN** 对应控件被激活，并执行取消或确认当前题的动作

### Requirement: TUI validates Other input and advances forward only

`Other` 文本 SHALL 原样保存，最多 4000 个 Unicode 标量；TUI SHALL NOT 接收超过上限的输入字符。聚焦 `Other` 时按 `Enter` 或激活确认控件 SHALL 尝试确认当前题：单选没有有效选项或非空白文本时 SHALL NOT 确认；多选空白 `Other` SHALL 视为未选择自定义项且在有选项时不妨碍确认。用户 SHALL 按题目顺序前进，已确认的前题 SHALL NOT 返回修改。

#### Scenario: Enter a custom answer
- **GIVEN** 用户聚焦 `Other` 文本输入
- **WHEN** 用户输入文本并提交该题
- **THEN** 提交的答案保留用户输入的原文而非裁剪后的文本

#### Scenario: Reject an empty single-select Other answer
- **GIVEN** 单选题的 `Other` 聚焦且只含空白文本
- **WHEN** 用户尝试确认当前题
- **THEN** 当前题不提交，界面保持在该题等待有效答案

#### Scenario: Reject typed input beyond the limit
- **GIVEN** 用户已在 `Other` 中输入 4000 个 Unicode 标量字符
- **WHEN** 用户继续输入字符
- **THEN** 界面不接收超限字符，已有文本保持不变

#### Scenario: Do not edit already confirmed questions
- **GIVEN** 用户已确认第一题并前进到第二题
- **WHEN** 用户尝试返回修改第一题
- **THEN** 界面保持当前题和目标状态，不重新打开已确认题目

### Requirement: TUI cancel control preserves drafts and blocks usage panel

`Cancel` 控件 SHALL 只取消问题并向模型返回 `cancelled`，回合继续，不触发硬打断。普通输入草稿在问题打开、取消、回答、超时和打断后 SHALL 保持不变。问题待答或其下被审批冻结期间，`Ctrl+O` SHALL 被忽略且用量面板不得打开；问题首次到达时若用量面板已打开，SHALL 关闭它。

#### Scenario: Cancel a question without interrupting the turn
- **GIVEN** 一个问题已打开
- **WHEN** 用户激活可见的 `Cancel` 控件
- **THEN** 工具返回 `cancelled` 结果，界面恢复普通回合处理且普通输入草稿保持不变

#### Scenario: Ignore the usage panel shortcut while a question is open
- **GIVEN** 问题已打开，或问题在审批下方冻结
- **WHEN** 用户按用量面板快捷键 `Ctrl+O`
- **THEN** 用量面板不打开，问题状态或审批状态保持不变

#### Scenario: Close an already-open usage panel when a question arrives
- **GIVEN** 用量面板当前打开
- **WHEN** 一个问题请求首次到达并展示
- **THEN** 用量面板关闭且不遮挡问题模态，问题状态在答题过程中保持

### Requirement: TUI supports direct mouse question controls

TUI SHALL 在问题当前可见且未被审批冻结时按渲染坐标路由左键单击：单击单选题选项 SHALL 立即确认并前进或提交；单击多选题选项 SHALL 切换选择；单击 `Other` 输入区 SHALL 聚焦文本输入；单击 `Confirm`/`Submit` 或 `Cancel` 控件 SHALL 分别确认当前题或取消问题。鼠标坐标 SHALL 只对当前渲染的可见表面生效，问题在审批下方冻结时不接收点击。

#### Scenario: Select an option with the mouse
- **GIVEN** 问题模态可见且没有更高优先级审批
- **WHEN** 用户左键单击一个单选选项
- **THEN** 被点击选项立即确认，界面前进到下一题或提交整份答卷

#### Scenario: Select multiple options with the mouse
- **GIVEN** 多选问题模态可见
- **WHEN** 用户单击若干选项并激活可见的提交控件
- **THEN** 点击的选项反映在答案中，界面前进或提交整份答卷

#### Scenario: Focus Other and submit with the mouse
- **GIVEN** 问题模态可见
- **WHEN** 用户单击 `Other` 输入区输入文本并单击 `Submit` 或 `Confirm`
- **THEN** 焦点进入自定义文本输入，确认操作按键盘确认相同的校验规则尝试提交当前题

### Requirement: TUI shows the active wait policy and pauses it for approvals

TUI SHALL 在两种等待模式下都标记请求中的推荐选项，且 SHALL NOT 预选任何推荐项。在 `recommended_after_timeout` 模式下 TUI SHALL 额外显示整组答卷的剩余时间；在 `wait_forever` 模式下 SHALL 显示没有超时生效的标识。计时 SHALL 使用单调时钟，从整组问题首次显示时开始并按整批共用，不因切到下一题重置；审批冻结问题时暂停，审批结算并恢复问题后从暂停的剩余时间继续。到期时界面 SHALL 丢弃包括前面已确认题在内的全部未提交答案，按每题显式推荐项结算整组并清除面板；提交、取消、到期和硬打断只有第一个结算生效。

#### Scenario: Show the active wait policy
- **GIVEN** 问题已打开
- **WHEN** 配置的等待策略是定时模式或无限模式
- **THEN** 两种模式都标记推荐选项但不预选它们，定时模式显示剩余时间，无限模式明确显示没有超时生效

#### Scenario: Keep one timer across questions
- **GIVEN** 定时模式下有多道问题
- **WHEN** 用户确认第一题并进入第二题
- **THEN** 剩余时间从整组首次显示时连续计算，不因换题重置

#### Scenario: Timeout discards confirmed answers in the open batch
- **GIVEN** 定时模式下用户已确认前一道题但尚未提交最后一题
- **WHEN** 整组剩余时间到期
- **THEN** 界面丢弃整份未提交答卷并以每题显式推荐项返回 `recommended_timeout`，随后关闭面板

### Requirement: TUI prioritizes approvals over a frozen question

问题与审批 SHALL 共用输入区上方的同一决策区域且互斥展示：审批待答时显示审批，否则显示问题。问题待答期间审批到达时，问题模态 SHALL 冻结隐藏并保留当前题号、选择、`Other` 文本、已确认的临时答案和剩余时间；审批期间键盘、鼠标和计时 SHALL 只服务审批，问题不接收输入、不超时、不丢状态。审批被批准或拒绝而结算后 SHALL 恢复冻结问题并继续剩余计时；期间若发生硬打断，审批 SHALL 先按既有规则被拒绝、冻结问题同时以 `cancelled` 结算，再触发回合打断。同一轮事件轮询中审批到达 SHALL 先冻结问题，避免在审批界面出现时结算问题。终端鼠标报告在审批或问题任一表面可见时 SHALL 保持开启，事件只路由给当前优先表面（审批待答时只有审批可接收鼠标点击，冻结问题不接收）；两种表面都不可见时关闭。

#### Scenario: Freeze a question when approval arrives
- **GIVEN** 问题模态正在待答
- **WHEN** 后台审批请求到达
- **THEN** 审批在决策区优先展示，问题状态保存、计时暂停，键盘和鼠标路由给审批，冻结问题不接收输入或点击

#### Scenario: Resume a stored question after approval settles
- **GIVEN** 问题模态因审批到达而冻结且还有剩余时间
- **WHEN** 审批被批准或拒绝而结算
- **THEN** 问题恢复显示，原选择、当前题号、`Other` 文本和剩余时间保留并继续计时，输入路由切回问题

#### Scenario: Hard interrupt while approval freezes a question
- **GIVEN** 审批提示显示且其下冻结着一个待答问题
- **WHEN** 用户发出硬打断
- **THEN** 审批先被拒绝，冻结问题同时以 `cancelled` 结算，随后回合停止

#### Scenario: Route mouse input only to the visible priority surface
- **GIVEN** 问题因审批到达而冻结
- **WHEN** 用户在问题原区域点击或点击审批控件
- **THEN** 冻结问题不改变选择或提交，只有审批控件接收点击；审批结算后鼠标才重新路由给恢复的问题

### Requirement: TUI restores terminal state after a question prompt

问题或审批表面任一可见时，TUI SHALL 启用终端鼠标报告和相应输入处理；回答、取消、超时、错误、回答通道断开、硬打断或退出后 SHALL 关闭不再需要的捕获并恢复终端状态，继续由 `TerminalSession::restore` 兜底。硬打断键（`Esc`、`Ctrl+I` 或忙碌时第一次 `Ctrl+C`）在问题可见时 SHALL 先向工具发送 `cancelled` 再执行既有硬打断语义，`Ctrl+C` 的两段式退出规则不变；审批可见且问题冻结时硬打断按审批优先规则先拒绝审批再取消问题。取消后回合继续且普通输入草稿保留。

#### Scenario: Restore terminal after answering
- **GIVEN** 问题已启用鼠标交互
- **WHEN** 用户提交完整答案
- **THEN** 问题面板关闭，不再存在可见问题或审批表面时终端鼠标报告关闭，正常 TUI 输入恢复

#### Scenario: Restore terminal after interruption
- **GIVEN** 问题正在等待答案
- **WHEN** 用户硬打断当前回合
- **THEN** 待答问题先以 `cancelled` 结算，问题面板关闭，鼠标报告和终端状态恢复，然后回合按既有规则停止

#### Scenario: Restore terminal when the answer channel disappears
- **GIVEN** 问题正在展示而回答通道断开或界面退出
- **WHEN** TUI 退出循环
- **THEN** 问题面板关闭，鼠标捕获恢复，终端状态恢复，且工具等待不会悬挂
