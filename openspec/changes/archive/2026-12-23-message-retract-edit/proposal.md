# message-retract-edit 提案：消息撤回与编辑

## Why

ROADMAP M1 条目（ROADMAP.md:85-86）：消息撤回与编辑——新分支语义（原文永存、
活跃 turn 先打断、编辑权在用户、文件副作用不自动回滚）（ADR-0017）。
对话级回溯（conversation-rewind）已交付「回退最近一条交换」的单步入口；但用户
改正自己刚发的消息仍要两步（回退 + 重问），且没有改写原文的入口——
「编辑权在用户」语义停留在存储层（原文永存已由 Article 4 保证），用户不可达。

## What Changes

- `SessionJournal::retract_last_user()`：撤回最近一条 user 消息——语义 = 回溯到
  它的前一条 user 处（rewind_to 复用），原消息与其后记录字节永存（Article 4）。
  返回被撤回消息文本，供编辑场景预填输入框。
- `SessionJournal::edit_last_user(new_content)`：编辑最近一条 user 消息——
  1) `retract_last_user()`（切分支，原文永存）；
  2) 追加一条**新 user 记录**（content = new_content，接在切换点之下）；
  3) 落 branch 标记。旧消息原样，编辑 = 新分支上的新消息。
- `RuntimeBackend`：`retract_last_message()` / `edit_last_message(new_content)`
  包装——动作严格在回合之间执行（worker 串行处理命令）；「活跃 turn 先打断」
  由 UI 线程兑现：busy 时键位直接触发硬打断标志（与 Ctrl+I 同款）再排队动作命令；
  编辑权校验（编辑的必须是 user 消息——journal 面天然保证，最近一条 user 才是
  编辑对象）；文件副作用不自动回滚（不触碰任何工具写过的文件，Non-goal）。
- `ConversationBackend` trait 默认方法（默认 Err 不支持）+ TUI 键位：
  `Ctrl+U` 撤回（busy 先打断，命令排队等回合结束执行）、
  `Ctrl+W` 编辑（输入框当前文本 = 编辑后内容，空输入不发；busy 先打断）。
  被撤原文经撤回 notice（`Retracted: <text>`）展示，无自动回填。

## Non-goals / Out of Scope

- 文件副作用自动回滚——ROADMAP 明文「文件副作用不自动回滚」，本 change 不触碰
  工具写过的任何文件。
- 编辑 assistant / tool 消息——编辑权在用户且只针对用户自己发的消息。
- 撤回/编辑的撤销（redo）——会话树里旧分支永存，`conversation-rewind` 的
  切分支面已可回到任何历史点；无独立 redo。
- 跨多条消息的批量撤回——单步语义（重复按键即多步），与回溯一致。

## Impact

- 规格：`openspec/specs/message-retract-edit/spec.md`（新能力域，4 Requirements）。
- 代码：`crates/dilu/src/runtime.rs`（SessionJournal 2 方法 + RuntimeBackend 2 方法）、
  `crates/dilu/src/tui.rs`（BackendCommand 2 变体 + worker 分支 + Ctrl+U/W 键位）。
- 兼容：trait 默认方法，既有后端零改动；会话文件只追加记录。
- 测试：测试先行（红→绿），runtime 集成 + tui 单元。
