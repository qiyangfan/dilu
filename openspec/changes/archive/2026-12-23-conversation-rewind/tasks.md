# conversation-rewind Tasks

## 1. 测试先行（红）

- [x] 1.1 按 design D5 六条测试写红（runtime 4 条 + tui 2 条），红记录见 red-record.md
      （E0599 rewind_to/rewind_conversation 缺失 + BackendCommand::Rewind 变体缺失）。

## 2. 实现（绿）

- [x] 2.1 SessionJournal：`user_branch_points()`（活跃分支 user 消息 (id, 预览) 列表）
      + `rewind_to(record_id)`（校验 user 记录 → 切到前一条 user 处 activate_branch →
      mark_branch；单步回退语义见 red-record 修正记录）。
- [x] 2.2 RuntimeBackend：`rewind_conversation()` 包装（无点报错、毒化 session_error 面、
      清 unpersisted_response；mark_branch 由 rewind_to 内部落，不重复）+
      ConversationBackend trait 默认方法。

## 3. TUI 键位

- [x] 3.1 Ctrl+R 键位（空闲 + session_actions 才发命令）、BackendCommand::Rewind、
      worker 动作响应分支（turn:false notice）。

## 4. 验证与收尾

- [x] 4.1 `openspec validate conversation-rewind --strict` 通过。
- [x] 4.2 独立评审（fresh reviewer）：8 项核验全过，verdict 通过有备注
      （review-output.md）。
- [x] 4.3 评审返工：P2-1 包装层补 <2 点判断返回 design 承诺文案（+1 行）、
      P3-1 D5-1 补 read_path 直接断言（含 branch 标记祖先链口径）；P3-2 记录不改
      （TUI 不可达）；复验 62 passed / clippy 0 error / fmt 绿；归档本 change，
      ROADMAP M1「对话级回溯」勾稽回写。
