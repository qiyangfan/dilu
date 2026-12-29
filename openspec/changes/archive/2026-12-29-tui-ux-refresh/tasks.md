# Tasks

## 1. Message and state styling

- [x] 1.1 Apply consistent, restrained styling to user, assistant, system, approval, and error messages; verify each state remains identifiable from text and spacing in renderer tests.（渲染器新增 Approval 角色与五类文字标签；`cargo test -p dilu renderer_labels_message_roles_and_approval_state --locked` 通过。）
- [x] 1.2 Preserve terminal-default foreground and background for ordinary content, using semantic colors only for emphasis; verify labels and state markers remain understandable without color cues.（普通消息正文使用默认 Style，仅审批/错误正文保留语义强调；`cargo test -p dilu tui::tests --locked` 41 项通过。）

## 2. Layout and space priorities

- [x] 2.1 Reduce persistent framing and reshape the transcript and composer around readable content; verify region distinction and prompt visibility at a standard terminal size.（对话区移除外框，输入区只留顶部分隔线；`cargo test -p dilu tui::tests --locked` 41 项通过。）
- [x] 2.2 Make footer and transcript layout respond to narrow and short terminals, preserving current input, actionable status, and latest conversation before optional hints; verify narrow, short, long-prompt, and long-transcript render cases.（底栏按空间隐藏用量摘要/提示，18×6 保留状态、最新回复和输入；24×8 保留操作提示；长输入与长对话回归均通过。`cargo test -p dilu tui::tests --locked` 43 项通过。）
- [x] 2.3 Show pending approvals in a distinct area above the composer, including the actual request text and existing decision keys; verify standard and compact terminal rendering without changing approval behavior.（审批区在输入上方显示待批文案及批准/拒绝键；`cargo test -p dilu tui::tests --locked` 44 项通过，TestBackend 60×12 与 24×8 画面复核通过。）

## 3. Integration verification

- [x] 3.1 Run `make check` and manually review the TUI at standard and compact terminal sizes; verify the new visual hierarchy and confirm existing shortcut, approval, interruption, and usage behavior remains intact.（`make check` 全绿；真实 PTY 80×24 与 24×8 复核通过，空白态、输入分隔、紧凑底栏和最新消息可见；快捷键、审批、打断、用量行为由 workspace 回归测试覆盖。）
- [x] 3.2 Run `make check` and manually review the pending approval area at standard and compact sizes; confirm the request text and decision keys remain visible and existing `y` / `n` / `Esc` behavior is unchanged.（`make check` 全绿；TestBackend 60×12 与 24×8 复核显示请求文本和决策键，审批键处理未改；TUI 测试 44 项通过。）
