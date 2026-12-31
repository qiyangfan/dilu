# interactive-tui Specification

## Purpose

为开发者提供可操作的终端对话界面，能输入请求、查看按顺序返回的内容和运行状态，并在退出时恢复终端原状。

## Requirements

### Requirement: The TUI SHALL accept one prompt at a time

When the interface is ready, a non-empty submitted prompt SHALL be passed unchanged to the conversation backend and shown in the transcript. While a response is pending, the interface SHALL keep receiving terminal events and SHALL NOT queue another submitted prompt.

#### Scenario: Submit a prompt while ready
- **GIVEN** the interface is ready and the input contains non-whitespace text
- **WHEN** the user presses Enter
- **THEN** the original input is shown in the transcript and sent once to the backend

#### Scenario: Insert a newline without submitting
- **GIVEN** the interface is ready and the input contains text
- **WHEN** the user presses Shift+Enter
- **THEN** a newline is inserted into the input and no request is sent

#### Scenario: Reject a prompt while a response is pending
- **GIVEN** the backend is processing a prompt
- **WHEN** the user presses Enter again
- **THEN** no second request is sent or queued, and the interface remains responsive

### Requirement: TUI SHALL offer a keyboard-accessible slash command menu

When the user types `/` at the beginning of the composer, the TUI SHALL show a localized list of currently available slash commands and filter it by the typed command-name prefix. The menu SHALL support arrow-key selection, Tab completion, and Escape dismissal without losing the draft.

#### Scenario: Open and filter the command menu
- **WHEN** the user types `/` and then more command-name characters
- **THEN** the TUI shows matching commands with a short description and hides nonmatching commands

#### Scenario: Select or dismiss a suggestion
- **GIVEN** the command menu is open
- **WHEN** the user moves with Up/Down, presses Tab, or presses Esc
- **THEN** Up/Down changes the selected suggestion, Tab completes it in the composer, and Esc closes the menu while preserving the draft

#### Scenario: Do not open the menu from pasted text
- **WHEN** text beginning with `/` is inserted by paste
- **THEN** the paste does not open or navigate the command menu and does not execute a command

#### Scenario: Preserve an unrecognized slash input
- **WHEN** the user types a slash command prefix with no matching suggestion and submits it
- **THEN** the original text is submitted as an ordinary user message

### Requirement: TUI SHALL expose session, MCP, and skill actions as slash commands

The TUI SHALL expose `/usage`, `/btw <question>`, `/btw back`, `/fork`, `/export`, `/rewind`, `/mcp list`, `/mcp install <name> <json>`, `/mcp start <name>`, `/mcp stop <name>`, `/mcp reconnect <name>`, `/skills list`, `/skills install <local-path>`, and `/skill <name> [request]`. Existing session commands SHALL preserve their established behavior. MCP and skill management SHALL use the backend approval and failure behavior defined by their capabilities.

#### Scenario: Open usage details
- **WHEN** the user submits `/usage`
- **THEN** the TUI opens the existing usage panel without sending a message to the model

#### Scenario: Ask or bring back a btw exchange
- **WHEN** the user submits `/btw <question>` or `/btw back`
- **THEN** the TUI performs the same side-question or explicit bring-back action as the existing keyboard shortcut, including its busy-session behavior

#### Scenario: Use session history actions
- **GIVEN** session actions are supported and the main turn is idle
- **WHEN** the user submits `/fork`, `/export`, or `/rewind`
- **THEN** the TUI performs the matching existing session action without changing its established history semantics

#### Scenario: Respect busy and unavailable session-action gates
- **GIVEN** the main turn is busy or the backend does not support session actions
- **WHEN** the user uses `/fork`, `/export`, or `/rewind`
- **THEN** the TUI does not run an unavailable action, and the menu omits commands that the backend does not support

#### Scenario: Reject a btw question with pending images
- **GIVEN** the composer contains one or more pending image attachments
- **WHEN** the user submits `/btw <question>`
- **THEN** the side question is not sent and the question text and attachments remain in the composer

#### Scenario: List configured MCP servers
- **WHEN** the user submits `/mcp list`
- **THEN** the TUI lists each configured server as connected, stopped, or unavailable without displaying its command arguments

#### Scenario: Install and start an MCP server
- **GIVEN** the user is allowed to manage plugins and submits a valid stdio server definition
- **WHEN** the user submits `/mcp install <name> <json>` and then `/mcp start <name>`
- **THEN** the definition is persisted disabled first, then only that server is started and listed as connected

#### Scenario: Stop or reconnect one MCP server
- **GIVEN** multiple MCP servers are configured
- **WHEN** the user stops or reconnects one named server
- **THEN** only the named server changes process state and all other server processes remain connected

#### Scenario: List and install a local skill
- **WHEN** the user submits `/skills list` or `/skills install <local-path>`
- **THEN** the TUI lists current skill names or installs a validated local skill into the workspace after management approval

#### Scenario: Invoke one skill for one request
- **WHEN** the user submits `/skill <name> [request]`
- **THEN** the skill body is applied only to that model request, normal tool approvals remain active, and the body is not persisted into session history

#### Scenario: Skill invocation carries pending images
- **GIVEN** the composer contains pending image attachments and the selected model supports image input
- **WHEN** the user submits `/skill <name> [request]`
- **THEN** the request includes the text and pending images in attachment order, the draft clears only after the request is accepted, and an unsupported model or invalid attachment leaves the text and attachments in the composer

#### Scenario: Slash actions preserve pending images
- **GIVEN** the composer contains pending image attachments
- **WHEN** the user submits a slash action other than `/btw <question>` or a skill invocation
- **THEN** the action runs without sending or clearing the attachments, and the attachments stay in the composer

#### Scenario: Reject management when approval is denied
- **GIVEN** the active permission tier or user decision denies plugin management
- **WHEN** the user attempts MCP configuration/process changes or skill installation
- **THEN** no configuration, process, or skill files are changed and the TUI reports the denial

### Requirement: The TUI SHALL display responses and failures

The interface SHALL display backend responses in transcript order and return to the ready state after each response or failure.

#### Scenario: Display a successful response
- **GIVEN** a submitted prompt is being processed
- **WHEN** the backend returns a response
- **THEN** the response appears after its prompt and the ready status is shown

#### Scenario: Display a backend failure
- **GIVEN** a submitted prompt is being processed
- **WHEN** the backend returns a failure
- **THEN** an error status is shown, the ready state is restored, and another prompt can be submitted

### Requirement: The TUI SHALL show the conversation and input state

The interface SHALL show the ordered transcript, the current input, and whether it is ready, processing a response, or reporting a failure.

#### Scenario: Render the current conversation state
- **GIVEN** the transcript or input changes
- **WHEN** the interface redraws
- **THEN** the latest conversation and status are visible within the current terminal size

#### Scenario: Show the end of a long prompt
- **GIVEN** the prompt is wider than the input area
- **WHEN** the interface redraws
- **THEN** the prompt ending and insertion marker are visible

### Requirement: The TUI SHALL restore terminal state on exit

The interface SHALL restore the terminal modes and screen it changed before returning normally or reporting a runtime error.

#### Scenario: Exit normally
- **GIVEN** the interface is active
- **WHEN** the user requests exit
- **THEN** the terminal is restored before control returns to the caller

#### Scenario: Exit after a terminal error
- **GIVEN** the interface has changed terminal modes
- **WHEN** a terminal operation fails
- **THEN** the interface attempts to restore the terminal before returning the error

#### Scenario: Exit while a backend call is pending
- **GIVEN** the backend is processing a prompt
- **WHEN** the user requests exit
- **THEN** the interface restores the terminal and returns without waiting for or cancelling the backend call

### Requirement: TUI shows a compact latest-request summary
TUI SHALL show a compact summary for the latest completed provider request, including its model and available input/output values. Unavailable values SHALL be shown as unavailable, not zero; the summary SHALL NOT replace the prompt input or status text.

#### Scenario: Latest request has provider usage
- **GIVEN** a provider request completed with input and output usage
- **WHEN** the TUI redraws
- **THEN** the footer shows the model and input/output counts

#### Scenario: Latest request has no provider usage
- **GIVEN** a provider request completed without input or output usage
- **WHEN** the TUI redraws
- **THEN** the footer shows unavailable usage rather than local estimates or zero counts

#### Scenario: No provider request has completed
- **GIVEN** the TUI has no completed provider request in this process
- **WHEN** the TUI redraws
- **THEN** it shows an unavailable usage state rather than zero counts

### Requirement: TUI provides a detailed current-run usage view
TUI SHALL provide a usage detail view reachable with `Ctrl+O`. The view SHALL show completed request rows and current-run totals, including available cache values, model context limit, its vendor source and scope, input window ratio only when input-comparable, request duration, and correctly labelled request-average output rate. It SHALL label unknown values, never mix in local estimates, and not show a cost estimate.

#### Scenario: Open usage details
- **GIVEN** the TUI is active
- **WHEN** the user presses `Ctrl+O`
- **THEN** a usage view opens without submitting or changing the current prompt

#### Scenario: Display request and aggregate details
- **GIVEN** one or more provider requests completed during this process
- **WHEN** the usage view is rendered
- **THEN** it shows per-request values and current-run totals, and identifies provider/model

#### Scenario: Show missing provider metrics
- **GIVEN** a request has no provider cache counts or no reliable model context limit
- **WHEN** the usage view is rendered
- **THEN** the missing values are shown as unknown and are not inferred from local token counts or the compression guard

#### Scenario: Browse a long request list
- **GIVEN** completed requests exceed the visible terminal area
- **WHEN** the user views usage details
- **THEN** the request list can be navigated without changing the conversation transcript

#### Scenario: Close usage details
- **GIVEN** the usage view is open
- **WHEN** the user closes it
- **THEN** the TUI returns to the same conversation and prompt state

### Requirement: TUI usage details show cost with provenance
TUI `Ctrl+O` 用量明细 SHALL 在费用可用时显示金额、币种、provider 实际费用或本地估算标签、价格来源、核验日期及关键计费条件；费用未知时 SHALL 显示未知。费用 SHALL NOT 加入常驻底栏，且打开或关闭费用显示不得改变 prompt 或会话记录。

#### Scenario: Show local cost estimate
- **WHEN** 明细面板渲染一条有完整本地费用估算的请求
- **THEN** 显示估算标签、金额与币种、价格来源与匹配条件，不显示成 provider 实际账单

#### Scenario: Show unknown cost
- **WHEN** 请求缺少价格、计费条件、必要 token 或缓存拆分
- **THEN** 明细面板将费用显示为未知，不显示零金额或套用默认档位的结果

#### Scenario: Usage view preserves input state
- **WHEN** 用户打开或关闭含费用明细的用量面板
- **THEN** 当前 prompt、会话记录和底栏状态保持不变

### Requirement: TUI SHALL use shell-conventional exit and interrupt keys
The interface SHALL exit on `Ctrl+C` when idle. While busy, the first `Ctrl+C` SHALL interrupt the current turn and the next SHALL exit; `Esc` or `Ctrl+I` SHALL also interrupt a busy turn. `Ctrl+D` SHALL exit only when idle with an empty input.

#### Scenario: Exit when idle with Ctrl+C
- **GIVEN** the TUI is idle with no pending turn
- **WHEN** the user presses `Ctrl+C`
- **THEN** the TUI exits immediately and restores the terminal

#### Scenario: Interrupt then exit when busy with Ctrl+C
- **GIVEN** a turn is in progress
- **WHEN** the user presses `Ctrl+C` once
- **THEN** the current turn is interrupted and queued messages are preserved
- **WHEN** the user presses `Ctrl+C` again
- **THEN** the TUI exits immediately and restores the terminal

#### Scenario: Exit with Ctrl+D when idle and input is empty
- **GIVEN** the TUI is idle with an empty input
- **WHEN** the user presses `Ctrl+D`
- **THEN** the TUI exits immediately

#### Scenario: Keep draft when pressing Ctrl+D
- **GIVEN** the input contains a draft
- **WHEN** the user presses `Ctrl+D`
- **THEN** the draft is preserved and the TUI does not exit

#### Scenario: Interrupt a busy turn with Esc or Ctrl+I
- **GIVEN** a turn is in progress
- **WHEN** the user presses `Esc` or `Ctrl+I`
- **THEN** the current turn is interrupted without exiting the process

### Requirement: TUI SHALL close approval and usage prompts with consistent keys
While approval is pending, `y` SHALL approve and `n` or `Esc` SHALL decline. An interrupt key SHALL decline the request before interrupting the turn. When no approval is pending, `Esc` SHALL close the usage panel only while no turn is busy; `Esc` or `Ctrl+I` SHALL interrupt a busy turn even while the usage panel is open.

#### Scenario: Approve a pending request
- **GIVEN** an approval request is pending
- **WHEN** the user presses `y`
- **THEN** the request is approved and the pending prompt is cleared

#### Scenario: Decline a pending request
- **GIVEN** an approval request is pending
- **WHEN** the user presses `n` or `Esc`
- **THEN** the request is declined and the pending prompt is cleared

#### Scenario: Interrupt while approval is pending
- **GIVEN** an approval request is pending and a turn is busy
- **WHEN** the user presses `Esc`, `Ctrl+I`, or `Ctrl+C`
- **THEN** the request is declined before the turn is interrupted, so the waiting approval does not remain blocked

#### Scenario: Close usage details with Esc
- **GIVEN** the usage detail panel is open, no approval is pending, and no turn is busy
- **WHEN** the user presses `Esc`
- **THEN** the panel closes and the prompt and transcript remain unchanged

#### Scenario: Interrupt while usage details are open
- **GIVEN** the usage detail panel is open, no approval is pending, and a turn is busy
- **WHEN** the user presses `Esc` or `Ctrl+I`
- **THEN** the turn is interrupted and the usage detail panel remains open

#### Scenario: Show the interrupt action while usage details are open
- **GIVEN** the usage detail panel is open and a turn is busy
- **WHEN** the TUI renders its panel and footer hints
- **THEN** it identifies `Esc` as interrupt and `Ctrl+O` as the way to close the panel

### Requirement: TUI SHALL attach clipboard images on paste shortcut
The TUI SHALL read an image from the system clipboard when the user presses `Ctrl+V` (and `Alt+V` on Windows/WSL) while the main composer is editable. The read SHALL run without blocking the interface, SHALL NOT send a message, and SHALL show a localized status while reading and a localized error when the clipboard has no supported image or cannot be read. The shortcut SHALL be ignored while an approval is pending, the usage panel is open, or the question panel is not focused on `Other`.

#### Scenario: Paste a clipboard image into the composer
- **GIVEN** the TUI is idle with the main composer focused and the system clipboard contains a supported image
- **WHEN** the user presses `Ctrl+V`
- **THEN** the image is added to the pending attachments in order, the composer text is unchanged, and no message is sent

#### Scenario: Clipboard contains no image
- **GIVEN** the main composer is editable and the system clipboard contains only text or no image data
- **WHEN** the user presses `Ctrl+V`
- **THEN** the TUI shows a localized error suggesting an image file path, and the composer text and existing attachments remain unchanged

#### Scenario: Clipboard paste is ignored while a modal surface is active
- **GIVEN** an approval is pending, the usage panel is open, or the question panel is not focused on `Other`
- **WHEN** the user presses `Ctrl+V`
- **THEN** the clipboard is not read and the composer remains unchanged

#### Scenario: Late clipboard result is discarded when the composer is unavailable
- **GIVEN** a clipboard read is in progress and an approval or usage panel becomes active before it finishes
- **WHEN** the read result arrives
- **THEN** the result is discarded without changing the composer and a localized notice is shown

### Requirement: TUI SHALL display and remove pending image attachments
The composer SHALL show pending image attachments above the input as numbered entries with media type and size, without exposing base64 data. Pressing `Backspace` in an empty composer SHALL remove the last pending attachment. Submitted or queued messages SHALL clear pending attachments, and the transcript SHALL render each user message's attachment count and summary.

#### Scenario: Render pending attachments above the composer
- **GIVEN** the composer has two pending images
- **WHEN** the TUI renders
- **THEN** both images appear as numbered entries with media type and size, and no base64 text is rendered

#### Scenario: Remove the last pending attachment with Backspace
- **GIVEN** the composer text is empty and at least one image is pending
- **WHEN** the user presses `Backspace`
- **THEN** the last pending attachment is removed and earlier attachments and transcript are unchanged

#### Scenario: Clear pending attachments after submission
- **GIVEN** the composer contains text and pending images
- **WHEN** the user submits the message
- **THEN** the message is sent or queued with all pending images and the composer's pending attachments are cleared

### Requirement: TUI SHALL show localized image input messages
All image input status and error messages in the TUI SHALL be available in both Chinese and English and follow the active interface language, including clipboard failures, limit violations, unsupported model capability, and pending attachment summaries.

#### Scenario: Image error messages follow the active language
- **GIVEN** the interface language is Chinese or English
- **WHEN** an image paste, limit check, or capability check fails
- **THEN** the displayed message is non-empty in the active language and does not contain raw base64 or clipboard command output

### Requirement: TUI SHALL support bracketed paste
The TUI SHALL enable bracketed paste and restore it on exit. Pasted text SHALL normalize line endings to `\n`, strip terminal control characters, and insert into the focused input without sending or executing slash commands. If the whole paste is one or more existing supported image paths, it SHALL attach those images instead. Paste SHALL be ignored while an approval is pending, the usage panel is open, or the question panel is not focused on `Other`.

#### Scenario: Paste multiline text into the composer
- **GIVEN** the TUI is idle with no modal panel open and the composer contains a draft
- **WHEN** the terminal delivers a bracketed paste containing `\r\n` line endings
- **THEN** the normalized text is appended to the composer, line endings become `\n`, no message is sent, and slash commands inside the pasted text are not executed

#### Scenario: Ignore paste while a modal surface is active
- **GIVEN** an approval is pending or the usage panel is open
- **WHEN** the terminal delivers a paste event
- **THEN** the composer remains unchanged

#### Scenario: Paste into the question Other field
- **GIVEN** the question panel is visible and focus is on the `Other` field
- **WHEN** the user pastes text longer than the remaining 4000-character allowance
- **THEN** only the characters within the limit are inserted and single-select options are cleared

#### Scenario: Paste existing image file paths as attachments
- **GIVEN** the main composer is editable and the whole pasted text is one or more existing supported image file paths
- **WHEN** the terminal delivers a bracketed paste containing those paths
- **THEN** the images are added as pending attachments in order, no path text is inserted into the composer, and no message is sent

### Requirement: TUI SHALL copy the last assistant reply through terminal OSC 52

The TUI SHALL copy the last non-empty assistant reply through the terminal OSC 52 sequence without invoking external commands or persisting copied text. Copy actions SHALL leave the transcript unchanged and report a localized status message on success, missing content, or write failure.

#### Scenario: Copy the last assistant reply with Ctrl+Y
- **GIVEN** the transcript contains at least one non-empty assistant reply
- **WHEN** the user presses `Ctrl+Y`
- **THEN** the last assistant reply is queued for OSC 52 clipboard output, the status confirms the copy, and no backend command is dispatched

#### Scenario: Report copy failure or missing content
- **GIVEN** there is no assistant reply to copy or the terminal rejects the OSC 52 write
- **WHEN** the user triggers a copy action
- **THEN** the TUI leaves the transcript unchanged and reports a localized status message without exiting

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

### Requirement: TUI SHALL present pending approval as a focused decision area
While an approval is pending, the TUI SHALL display the request text and the existing approval and denial actions in a distinct area directly above the composer. The user SHALL be able to identify what is being approved without relying on color. Any reviewer rationale is advisory and SHALL NOT be presented as the decision.

#### Scenario: Show the pending approval request
- **GIVEN** an approval request is pending
- **WHEN** the TUI redraws
- **THEN** the approval area shows the request text and `y` approve / `n` or `Esc` deny actions before the user responds

#### Scenario: Preserve the approval decision on a compact terminal
- **GIVEN** an approval request is pending and terminal space is limited
- **WHEN** the TUI redraws
- **THEN** it keeps the request, decision actions, and input visible before older transcript content, usage details, or secondary hints

### Requirement: TUI supports keyboard approval selection
While approval is pending, the TUI SHALL show deny and approve actions, focus deny by default, and support Up/Down navigation with Enter to execute the focused action.

#### Scenario: Default focus is deny
- **GIVEN** an approval request becomes pending
- **WHEN** the TUI displays the approval actions
- **THEN** deny is focused and Enter declines unless the user moves focus

#### Scenario: Move focus with the arrow keys
- **GIVEN** an approval request is pending
- **WHEN** the user presses Up or Down
- **THEN** focus moves between deny and approve without resolving the request

#### Scenario: Execute the focused action
- **GIVEN** an approval request is pending
- **WHEN** the user presses Enter
- **THEN** the focused action resolves the request

### Requirement: TUI supports mouse approval selection
While approval is pending, left-clicking an approval action SHALL execute it, and clicking outside the actions SHALL leave the request pending. Mouse capture SHALL be enabled only while approval is pending.

#### Scenario: Click an approval action
- **GIVEN** an approval request is pending
- **WHEN** the user left-clicks approve or deny
- **THEN** the matching action resolves the request

#### Scenario: Ignore clicks outside approval actions
- **GIVEN** an approval request is pending
- **WHEN** the user left-clicks outside the deny and approve actions
- **THEN** the request remains pending and neither action is executed

### Requirement: TUI prioritizes pending approval over usage closure
If approval and usage are both open, `Esc` or `Ctrl+I` SHALL decline approval before other usage-view handling, interrupt a busy turn, and leave the usage panel open.

#### Scenario: Decline approval before closing usage details
- **GIVEN** an approval request and the usage detail panel are both open while a turn is busy
- **WHEN** the user presses `Esc` or `Ctrl+I`
- **THEN** the approval is declined, the turn is interrupted, and the usage detail panel remains open

### Requirement: TUI question panel displays prompt, choices, and controls

TUI SHALL 在输入区上方决策区域展示待答问题：当前题号与总题数、题目文本、选项、当前选择、`Other` 输入、推荐标记、等待策略、答案会写入本地会话并发送给当前模型的提示，以及动态文案的确认（非最后一题 `Confirm` / `提交`，最后一题 `Submit` / `提交`）和 `Cancel` / `取消` 控件；文案使用当前界面语言。初始焦点 SHALL 在第一项选项，无选项时在 `Other`；单选和多选 SHALL NOT 预选任何选项。

#### Scenario: Show question panel with initial focus
- **GIVEN** 一个问题首次到达并展示
- **WHEN** 用户阅读问题面板
- **THEN** 面板显示题号/总题数、题目、选项、`Other`、推荐标记、等待策略、答案去向提示和确认/取消控件，焦点位于第一项选项或 `Other`，且没有任何选项被预选

#### Scenario: Show dynamic confirm label
- **GIVEN** 问题组包含多道题
- **WHEN** 用户位于非最后一题或最后一题
- **THEN** 确认控件按当前界面语言分别显示 `Confirm`/`提交` 或 `Submit`/`提交`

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

### Requirement: TUI SHALL select the localized interface language at startup

The TUI SHALL support Chinese and English interface text. It SHALL follow the system language by default and prefer a valid configured `tui.language` or command-line `--lang` value. An invalid explicit value SHALL reject startup. Unknown system languages SHALL use English. Interface-owned text SHALL use the selected language while raw backend text remains unchanged. Language SHALL NOT be changed by slash command during a running session.

#### Scenario: Follow system language by default
- **GIVEN** no explicit `tui.language` or `--lang` value is provided
- **WHEN** the TUI starts with a Chinese or non-Chinese system language
- **THEN** interface text uses Chinese or English respectively, with unknown system languages using English

#### Scenario: Explicit language preference overrides system language
- **GIVEN** the system language is not Chinese and `tui.language` or `--lang` is set to Chinese
- **WHEN** the TUI starts
- **THEN** interface text uses Chinese; an explicit English value overrides a Chinese system language

#### Scenario: Reject unknown language option
- **GIVEN** the command line contains `--lang xx`
- **WHEN** the TUI starts
- **THEN** startup is rejected with a localized usage error and no prompt is submitted

### Requirement: TUI SHALL configure status bar density at startup

The TUI SHALL support status bar density modes `full`, `compact`, and `minimal`, selected by `tui.status_mode` or command-line `--status`, defaulting to `full` when unset. An invalid explicit value SHALL reject startup. `minimal` SHALL show only the current model and context usage; `compact` SHALL hide thinking token counts and exact context usage; `full` SHALL show all status information.

#### Scenario: Default density is full
- **GIVEN** neither `tui.status_mode` nor `--status` is provided
- **WHEN** the TUI starts
- **THEN** the status bar renders in `full` density

#### Scenario: Explicit density overrides the default
- **GIVEN** `tui.status_mode` or `--status` is set to `compact` or `minimal`
- **WHEN** the TUI starts
- **THEN** the status bar renders in the selected density without changing the configured interface language

#### Scenario: Reject unknown density option
- **GIVEN** `tui.status_mode` or `--status` contains an unknown value
- **WHEN** the TUI starts
- **THEN** startup is rejected with a localized usage error and no prompt is submitted
