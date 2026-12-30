# Spec Delta

## MODIFIED Requirements

### Requirement: TUI SHALL present conversation, input, status, and usage with distinct visual regions
The TUI SHALL present conversation, input, status, and usage with a restrained, content-first hierarchy that keeps current input, actionable status, and latest conversation visible in narrow terminals.

#### Scenario: Render distinct regions
- **GIVEN** the TUI has transcript messages and an input state
- **WHEN** the interface redraws
- **THEN** the transcript starts at the top without a persistent header, the input shows a rule above its current text or placeholder, and the footer shows status, workspace, branch, model, usage, and state-specific key hints

#### Scenario: Show loaded resources in the empty state
- **GIVEN** the conversation is empty and the session loaded project instructions, skills, memory, MCP servers, an LSP, hooks, or trace
- **WHEN** the interface redraws
- **THEN** the empty state lists only those loaded resources, and omits categories with nothing loaded

#### Scenario: Show state-specific footer hints
- **GIVEN** the TUI is idle, busy, or has the usage panel open
- **WHEN** the footer is drawn
- **THEN** idle hides secondary key hints, busy and decision states show matching actionable hints, and narrower terminals prioritize the current status and actionable hints over workspace, branch, model, and usage details

#### Scenario: Keep latest transcript visible in a narrow terminal
- **GIVEN** a transcript contains long wrapped text that exceeds the visible conversation area or the terminal height is small
- **WHEN** the interface redraws
- **THEN** the latest transcript line, current input, and actionable status remain visible without text being hidden behind fixed regions

#### Scenario: Keep role and status styling readable in a narrow terminal
- **GIVEN** the terminal is too narrow to display all optional labels or hints
- **WHEN** the interface redraws
- **THEN** it keeps message content and the current actionable state readable before secondary decoration or hints

### Requirement: TUI SHALL use consistent terminal-native visual styling
The TUI SHALL distinguish conversation roles and interaction states through consistent text emphasis, spacing, and restrained semantic color while preserving terminal defaults for ordinary text and empty space.

#### Scenario: Distinguish message roles and states
- **GIVEN** the transcript contains user, assistant, system, approval, or error messages
- **WHEN** the TUI renders the transcript
- **THEN** user and assistant messages are separated by spacing and styling without role labels, while system, approval, and error states keep their labels even when colors are unavailable

#### Scenario: Respect terminal colors
- **GIVEN** the terminal provides its own foreground and background colors
- **WHEN** the TUI renders assistant text and empty space
- **THEN** it preserves those defaults and uses tinted backgrounds or color only for limited semantic emphasis

### Requirement: TUI question panel displays prompt, choices, and controls

TUI SHALL 在输入区上方决策区域展示待答问题：当前题号与总题数、题目文本、选项、当前选择、`Other` 输入、推荐标记、等待策略、答案会写入本地会话并发送给当前模型的提示，以及动态文案的确认（非最后一题 `Confirm` / `提交`，最后一题 `Submit` / `提交`）和 `Cancel` / `取消` 控件；文案使用当前界面语言。初始焦点 SHALL 在第一项选项，无选项时在 `Other`；单选和多选 SHALL NOT 预选任何选项。

#### Scenario: Show question panel with initial focus
- **GIVEN** 一个问题首次到达并展示
- **WHEN** TUI 渲染问题面板
- **THEN** 显示题号、题目、选项、推荐标记和等待策略，初始焦点在第一项选项（无选项时在 `Other`），且没有任何选项被预选

#### Scenario: Show dynamic confirm label
- **GIVEN** 问题组包含多道题
- **WHEN** 用户位于非最后一题或最后一题
- **THEN** 确认控件按当前界面语言分别显示 `Confirm`/`提交` 或 `Submit`/`提交`

## ADDED Requirements

### Requirement: TUI SHALL localize interface text and allow live language switching

TUI SHALL 支持中文和英文两种界面语言：默认跟随系统语言，`DILU_LANG` 显式指定 `zh`、`en`（含 `zh-CN` / `en-US` 等子区域写法）时优先使用指定值，未知或空值回落到系统语言，系统语言既不是中文也不是英文时默认英文。界面中的状态、错误、帮助提示、用量面板、审批面板、问题面板和角色标签 SHALL 使用当前界面语言；后端返回的原始文本保持原样。输入框整行提交 `/lang zh`、`/lang en` 或 `/lang`（也支持 `/language`）SHALL 立即切换后续渲染文案，不把命令作为对话消息发给后端，不中断当前回合或改变输入草稿之外的会话状态；切换后状态文案与按文案计算的点击区域 SHALL 使用新语言。

#### Scenario: Follow system language by default
- **GIVEN** 未设置或未显式指定 `DILU_LANG`
- **WHEN** TUI 启动时系统语言为中文或非中文
- **THEN** 界面文案分别以中文或英文渲染，未知系统语言默认英文

#### Scenario: Explicit language preference overrides system language
- **GIVEN** 系统语言为非中文且 `DILU_LANG=zh-CN`
- **WHEN** TUI 启动或渲染界面
- **THEN** 界面文案使用中文；反之系统语言为中文且 `DILU_LANG=en-US` 时使用英文

#### Scenario: Switch language without sending a prompt
- **GIVEN** TUI 当前为中文且输入框内容为 `/lang en`
- **WHEN** 用户按 Enter
- **THEN** 界面立即切换为英文并清空这条命令，后端收不到该文本，当前回合和普通输入草稿不受影响

#### Scenario: Render localized controls and hit regions
- **GIVEN** 当前界面语言为英文
- **WHEN** 审批或问题面板渲染并接收鼠标点击
- **THEN** 按钮文案及其点击区域按英文标签宽度计算，切换语言后重新按新语言渲染与命中

#### Scenario: Reject unknown language command argument
- **GIVEN** 输入框内容为 `/lang xx`
- **WHEN** 用户按 Enter
- **THEN** 界面保持当前语言，显示用法提示，不发送该命令且保留输入内容
