## 评审
（目标：openspec change `conversation-rewind`，只读评审；证据全部来自当前源码逐行核验）

### 逐条核验

**1. 回溯 = 切分支，字节原样 — 通过**
- `rewind_drops_last_exchange_from_view_but_not_file`（crates/dilu/src/runtime.rs:2579-2600）：回溯前先存 `bytes_before`（2588），回溯后断言 `std::fs::read(&path)?.starts_with(&bytes_before)`（2592）——文件前缀不变，原分支字节原样（宪法 Article 4 满足）；视图断言只剩 `[system, u1]` 两条（2586-2589）。
- `rewind_to` 实现只做 `activate_branch`（内存视图重建，runtime.rs:637-684，注释明确「存储不动，只裁剪内存视图」）+ 追加 `agent.branch` 标记（runtime.rs:696-710），无任何删除/改写路径。
- 注意点：测试没有对被回退记录直接调 `read_path` 断言可读，靠「前缀字节 + 重开排除」间接覆盖（见 P3-1）。

**2. 标记一次落盘、重开还原 — 通过**
- `rewind_to`（runtime.rs:783-806）末尾 `self.mark_branch()` 恰好一次（805）；RuntimeBackend 包装处有注释「rewind_to 内部已落 branch 标记（D3 步骤 3），无需重复」（runtime.rs:387），`rewind_conversation` 全函数无第二次 `mark_branch`。
- `rewind_marks_branch_and_reopen_lands_on_it`（runtime.rs:2601-2630）：回溯 → 续写 "retry question" → 重开，断言视图 3 条（system/u1/retry，2616-2621）且不含 "second question"（2622-2628）——重开按末记录祖先链落回溯分支，符合 spec Req 2。

**3. 单步回退语义一致性 — 通过（附一条文案问题，见 P2-1）**
- `rewind_to` 语义：`record_id` 定位为「要回退掉的最近 user 消息」，`position` 定位后取 `points[position - 1]` 为切换点（runtime.rs:794-804）；`position == 0` 拒绝（800-802）。
- 包装组合：`rewind_conversation` 取 `user_branch_points().last()`（runtime.rs:382-386，即活跃分支最后一条 user）传给 `rewind_to` → 切到倒数第二条 user 处，u_latest 及其后全部移出视图。组合语义 = 「回退最近一条交换」，与 D1/design 一致。红记录（red-record.md 修正段）说明首版 `activate_branch(record_id)` 含目标自身，已修正为取前一条，D5-1 断言 view.len()==2 印证。

**4. 规格勾稽 — 通过（口径已确认）**
- Req 1「switches the active branch without deleting history」：场景 1 ↔ D5-1（前缀断言 + 视图断言）；场景 2「fewer than two user messages → fails without appending」——实现面是 `position == 0`（runtime.rs:800-802）：对包装传入的「最后一条点」而言 position==0 等价于活跃分支 user 点 < 2，口径一致；测试 `rewind_without_earlier_user_message_fails_without_appending`（runtime.rs:2632-2655）断言报错且 `std::fs::read(&path)? == bytes_before`（2653）不落盘。
- Req 2「marks for reopen」↔ D5-2（2601-2630）。
- Req 3「targets must be user messages」：`rewind_to` 校验 `kind != MESSAGE_KIND || role != "user"` → `InvalidRecord`（runtime.rs:787-791）；`rewind_to_non_user_record_is_rejected`（runtime.rs:2657-2668）断言 `rewind_to(&ids[2])`（assistant）报错、文件字节不变（2665）、视图仍 5 条（2667）——「不改视图、不追加」全覆盖。
- spec 三 Requirement 与实现/测试一一对应，无缺口。

**5. busy 拦截与 worker 语义 — 通过**
- 键位闸：`KeyCode::Char('r') if !app.busy => Some(BackendCommand::Rewind)`（crates/dilu/src/tui.rs:367），外层先要求 `session_actions.is_some()`（365）；busy 时 `command = None`，且该分支末尾无条件 `return`（377）——busy 按下既不发命令也不会把 'r' 落进输入框，与 Ctrl+F/E 同闸同构。
- worker 分支（tui.rs:192-206）：`rewind_conversation()` Ok/Err 文本都进 `notice`，`turn: false`；`drain_one_response`（tui.rs:261-285）对 `!response.turn` 只推 notice 即 return（273-281），不进 `finish`。
- 测试：`ctrl_r_dispatches_rewind_only_when_idle_and_capable`（tui.rs:1272-1307）三段断言（不支持→无命令 / 空闲→Rewind / busy→无命令）；`rewind_response_is_notice_only_and_keeps_state`（tui.rs:1310-1335）断言 notice 上屏为 System 行。

**6. trait 默认兼容 — 通过**
- `ConversationBackend::rewind_conversation` 默认 `Err("Rewind is not supported by this backend.")`（tui.rs:76-79）；不支持的后端由 `supports_session_actions` 闸先拦（键位静默，tui.rs:365），mock 直调时 worker 也只推 Err 文本 notice（tui.rs:193-197），无 panic、不禁用后端（`session_error` 为 false）。测试第一段（tui.rs:1278-1286）验证不支持时不发命令。

**7. session_error 面 — 通过**
- `Err(SessionError::StorePoisoned) => { self.session_error = true; Err("Session error; conversation may be incomplete.") }`（runtime.rs:395-399），成功路径 `self.session_error = self.journal_poisoned()`（391）——与 `fork_last_user_message`（runtime.rs:350-373，探针在 360）逐行同口径；`journal_poisoned` = `store_poisoned()` 读探测（runtime.rs:496-498）。

**8. proposal Non-goals 与实现边界 — 一致**
- 文件成对回滚：无任何工作区文件触碰路径；列表选择 UI：无（wrapper 固定取 last，runtime.rs:382-386）；撤回编辑：无；跨分支跳转：`rewind_to` 对不在活跃分支点列表里的记录 `position` 查不到直接 `RecordNotFound`（runtime.rs:797-799）。四处边界均成立。

### 问题列表

**P2-1：design D4 承诺的报错文案未实现，单 user 消息时用户会看到误导性文案**
- 位置：design.md D4（「分支点 < 2 → Err("No earlier user message to rewind to.")」）vs crates/dilu/src/runtime.rs:380-402。
- 证据：全码检索无 `"No earlier user message"` 字样；包装层只在 points 为空时报 `"No user message to rewind."`（386）。活跃分支恰好 1 条 user 时：`points.last()` 成功 → `rewind_to` 命中 `position == 0` → `RecordNotFound`（800-802）→ 用户看到 `"Rewind failed: session record does not exist: rec_xxx"`——记录明明存在却说 not exist。功能行为正确（报错且不落盘，spec 场景仍满足），属文案与设计文档漂移，TUI 可触发。
- 最小修复：包装层在调 `rewind_to` 前加 `points.len() < 2` 判断返回 D4 文案（一行），或改 design.md 与实现对齐。倾向前者（design 已定稿且文案更友好）。

**P3-1：缺对被回退记录 `read_path` 仍可读的直接断言**
- 位置：crates/dilu/src/runtime.rs:2579-2600。
- 证据：D5-1 只有前缀字节断言；「旧记录经 `read_path` 自身路径仍可读」目前靠字节前缀间接成立。可在 D5-1 里补一行 `journal.store.read_path(&ids[4])?` 断言。不阻塞。

**P3-2：非 user 记录校验用 `InvalidRecord { line: 0 }` 哨兵值**
- 位置：crates/dilu/src/runtime.rs:790。
- 证据：Display 输出 "invalid session record at line 0"，line 0 非真实行号。此路径 TUI 不可达（points 只含 user 记录），仅 journal 层直调可见，报错文本略怪。可不改。

### 结论
**通过（有备注）** — 8 项核验全部通过；核心语义（切分支不删史、标记一次、单步回退、busy 拦截、trait 兼容、session_error 口径、Non-goals 边界）实现正确且测试对应齐整。P2-1 是文案级漂移，建议归档前顺手修（一行判断 + 设计文档已承诺的文案），不构成合并阻塞。

已跳过：未重跑测试/门禁（采信任务给出的 62 passed / clippy / validate --strict 证据）；仅评审了 change 指定文件，未审计 runtime.rs/tui.rs 其余无关区域。风险：P2-1 的文案修复若选择改代码需补一条包装层断言（现有测试不覆盖该文案路径）。