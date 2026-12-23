# message-retract-edit Tasks

## 1. 测试先行（红）

- [x] 1.1 按 design D5 六条测试写红（runtime 4 条 + tui 2 条），红记录见 red-record.md
      （E0599 retract_last_user/edit_last_user/retract_last_message 缺失）。

## 2. 实现（绿）

- [x] 2.1 SessionJournal：`retract_last_user()`（回溯 + 返回被撤文本；<2 点拒绝）+
      `edit_last_user(new_content)`（撤回 + 新 user 记录 + mark_branch；空白拒绝）。
- [x] 2.2 RuntimeBackend：`retract_last_message()` / `edit_last_message(content)` 包装
      （打断前置、毒化面、清 unpersisted_response）+ trait 默认方法。

## 3. TUI 键位

- [x] 3.1 Ctrl+U / Ctrl+W 键位（busy 可用，worker 先打断）、BackendCommand 两变体、
      worker 分支（turn:false notice；撤回 notice 携带被撤文本 Retracted: <text>）。
      （Ctrl+W 定稿：输入框文本 = 编辑后内容；空输入不发——red-record 实现说明。）

## 4. 验证与收尾

- [x] 4.1 `openspec validate message-retract-edit --strict` 通过。
- [x] 4.2 独立评审（fresh reviewer）：R1/R2/R4 与边界核验成立，verdict OK with notes
      （review-output.md）；P1 busy 打断死路径、P2×2 文案与文档回写、P3×3。
- [x] 4.3 评审返工：P1 取方案 A（UI 线程 busy 先 trigger + status 提示，Ctrl+I 同款），
      design D3 / proposal 回写兑现机制；P2 Finding 2 空白编辑改 EmptyField("content")、
      Finding 3 proposal/design 定稿口径回写；P3 Finding 4 双标记注释、Finding 5/6 记录不改；
      复验 68 passed / clippy 0 error / fmt 绿 / strict 通过；归档本 change，
      ROADMAP M1「消息撤回与编辑」勾稽回写。
