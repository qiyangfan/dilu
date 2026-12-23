# message-retract-edit 设计

## D1 撤回 = 回溯 + 取回文本

`retract_last_user()`：取 `user_branch_points()` 最后一条（被撤回对象），
`rewind_to(它)`（切到前一条 user 处 + 落标记），返回被撤回消息的文本副本
（切换前从内存面取出）。分支点 < 1 无可撤回；单条 user 消息（position==0）
不可撤回（撤回后至少要剩回溯面可用——与 rewind <2 点口径一致：至少保留
一条更早 user）。

## D2 编辑 = 撤回 + 新 user 记录

`edit_last_user(new_content)`：`retract_last_user()` 后 `append_message(user)`
（parent 接当前活跃 tip，即切换点），再 `mark_branch()`。活跃分支视图 =
[...前文, 新 user]。原文记录永存于旧分支（Article 4）；「编辑权在用户」=
只有最近一条 user 可编辑（journal 面结构保证，无需额外校验）。
new_content 空白拒绝（InvalidRecord 语义错误，不落盘）。

## D3 活跃 turn 先打断（评审 Finding 1 定稿）

worker 单线程串行处理命令，动作（retract/edit）严格在回合之间执行；
respond 结束会清空标志槽，故 worker/wrapper 内的 trigger 是死路径。
「活跃 turn 先打断」由 UI 线程兑现：busy 时 Ctrl+U/W 在 handle_key 里直接
`app.interrupt_handle.trigger()`（与 Ctrl+I 同款）+ status 提示，再发动作命令
排队——先停当前回合，动作在回合结束后执行。不 busy 时 trigger 无副作用。

## D4 包装与错误面

- `retract_last_message()` → Ok(被撤回文本)；编辑场景 TUI 把文本放回输入框。
- `edit_last_message(content)` → Ok(确认文本)。
- 空白编辑拒绝用 `SessionError::EmptyField("content")`（评审 Finding 2：
  RecordNotFound 文案误导；EmptyField 现成变体语义贴切）。
- session_error 面：StorePoisoned → session_error=true + 统一文案
  （fork/rewind 同口径）；成功路径 journal_poisoned() 探测；
  unpersisted_response 清空（被打断回合的半成品不保留）。

## D5 测试（红→绿）

1. runtime：撤回后视图截到前一条 user；被撤消息文本返回正确；文件前缀不变；
   被撤记录 read_path 仍可读。
2. runtime：编辑后活跃视图 = [.., 新文本]；旧文本仍在文件里（read_path 链）；
   重开落编辑分支。
3. runtime：单条 user 不可撤回；空白编辑拒绝且不落盘。
4. runtime：busy 打断路径——trigger 后回合中断标志置位（单元级：直接测
   RuntimeBackend 包装 trigger 前置）。
5. tui：Ctrl+U 空闲发命令、busy 也发（先打断语义）；Ctrl+W 空闲发命令。
6. tui：Retract/Edit 响应 turn:false notice；撤回 notice 携带被撤文本
   （`Retracted: <text>`）。**实现定稿**（评审 Finding 3 勾稽）：Ctrl+W = 输入框
   当前文本作为编辑后内容（空输入不发）；无自动回填（TUI 无富交互，
   原「放回输入框」描述按实现口径回写）。

## D6 被否决备选

- 原地改写记录（update payload）：违反 Article 4 原文永存，直接否决。
- 编辑立即自动重发（edit = retract + respond）：编辑权在用户——改完要看一眼、
  可能还想再改；自动重发剥夺检查机会。TUI 把文本放回输入框由用户回车。
- Ctrl+Z 键位：与终端撤销惯例冲突且 TUI 无 undo 栈；取 Ctrl+U(撤回)/Ctrl+W
  (改写) 直观。
