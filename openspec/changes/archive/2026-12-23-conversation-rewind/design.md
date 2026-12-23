# conversation-rewind 设计

## D1 语义：回溯 = 切分支（ADR-0017 硬语义）

回溯不是删除：目标 user 消息之后的记录全部留在文件里（它们的记录 ID、parent
链、字节都不动），只是活跃视图切到目标消息所在分支。此后续写接在目标消息之下，
形成新的活跃分支；旧分支随时可再次 rewind 回去（read_path 永远可还原）。
「上一条 user 消息」= 活跃分支消息序列里，倒数第二条 user 消息（倒数第一条是
本轮刚问的）；单步回退，重复按即逐条回退——交互模型与「撤回刚发的一条」一致。

## D2 分支点列表从内存面来，不读全文件

`user_branch_points()` 用 `message_record_ids` + `messages`（活跃分支视图，
activate_branch 已裁剪）过滤 Role::User 生成；分支裁剪语义与 export_text 同源。
预览截断 60 字符（`char_indices` 边界截断，换行折叠为空格）——只做选择提示用，
不是导出（导出走 export_text）。

## D3 rewind_to：先切视图再落标记

1. 校验：`store.read_path(record_id)` 存在且末记录 payload role == "user"
   （目标必须是 user 消息记录；不存在/非 user 报 InvalidRecord 语义错误，
   不落盘）。
2. `activate_branch(record_id)`：内存三面（messages/message_record_ids/overlays）
   沿祖先链重建（既有方法，含 overlay remove 重放）。
3. `mark_branch()`：落 `agent.branch` 标记（session-fork-export D2 既有语义），
   重开按末记录祖先链落在新分支。

步骤 2/3 之间失败（StorePoisoned）会让「内存面已切、标记未落」——重开回落旧
分支，视图不一致属可接受降级（重开即修复，且毒化后所有写都失败，session_error
面已挡住继续使用）。

## D4 运行时包装与错误面

`RuntimeBackend::rewind_conversation()`：
- 分支点 < 2（没有可回退的上一条）→ Err("No earlier user message to rewind to.")
- rewind 成功 → Ok("Rewound to message {id}; later history kept in the session
  file.")；unpersisted_response 清空（待上屏响应属被回退的回合）。
- session_error 面：StorePoisoned → session_error = true + 统一文案
  （与 fork 同口径）；journal_poisoned() 探测同 fork_last_user_message。

## D5 键位与 worker

- `Ctrl+R`：`!busy && session_actions` 才发 `BackendCommand::Rewind`（与
  Ctrl+F/E 同闸：活跃 turn 不可改历史；busy 按下直接忽略）。
- worker 分支复用 btw/fork 的动作响应模式：turn:false，Ok/Err 文本都推 notice，
  不进 finish。
- 测试（红→绿）：
  1. runtime：rewind 后视图 = 截掉最后一条 user + 其后 assistant；原记录字节
     原样（文件前缀不变）；
  2. runtime：rewind 后 mark_branch 落盘，重开落在新分支；
  3. runtime：无上一条 user（< 2 个点）报错且不落盘；
  4. runtime：rewind_to 非 user 记录被拒；
  5. tui：Ctrl+R 空闲发命令、busy 不发；
  6. tui：Rewind 响应只推 notice 不进 finish。

## D6 被否决备选

- 交互式列表选择（TUI 弹层选分支点）：M1 过重，单步回退已覆盖主诉求；多步
  重复按键成本可接受。翻转条件：用户反馈单步回退不够用。
- 撤回时连带打断活跃 turn：键位已在 busy 拦截，无需打断路径；ADR-0017 的
  「活跃 turn 先打断」属消息撤回与编辑条目（编辑需要先打断再改写），本条
  回溯不做。
