# message-retract-edit 评审报告（fresh reviewer，只读）

评审件：openspec/changes/message-retract-edit/{proposal,design,tasks,red-record}.md + specs delta；实现 crates/dilu/src/runtime.rs、crates/dilu/src/tui.rs；佐证 crates/dilu-session/src/lib.rs、docs/ROADMAP.md。
证据基线：任务方提供的 dilu 68 passed（+6）/ dilu-core 139 passed / clippy -D warnings 0 error / fmt 绿 / openspec validate --strict 通过，本评审未重跑（见文末「未核验」）。

## 逐条核验

**1. 原文永存 — 成立。**
- `retract_last_user`（runtime.rs:826-844）只做内存取文本（833-841，先取后切，顺序正确）+ `rewind_to`；`rewind_to`（runtime.rs:867-891）= `activate_branch`（纯内存视图裁剪，约 runtime.rs:662-711，注释明言「存储不动」）+ `mark_branch`（runtime.rs:739-754，append-only branch 记录）。全链路无删除/改写。
- 测试断言文件前缀不变：`std::fs::read(&path)?.starts_with(&bytes_before)`（runtime.rs:2775、2799），且 `store.read_path(&ids[4])?.len() == 6`（runtime.rs:2777、2802）——旧记录祖先链仍可读。编辑场景旧文本仍在文件（runtime.rs:2801-2802）。SessionStore 本身 append-only（dilu-session/src/lib.rs:119-147 append/read_all），read_path 走祖先链（lib.rs:149-172）。

**2. 撤回 = 回溯复用；<2 口径一致；edit 双标记冗余但无害 — 成立。**
- `retract_last_user` 复用 `rewind_to`，`points.len() < 2` 拒绝（runtime.rs:827-832），与 `rewind_conversation` 的 `points.len() < 2`（runtime.rs:426-428）及 `rewind_to` 的 `position == 0` 拒绝（runtime.rs:885-887）口径一致。
- 双标记：`rewind_to` 内部落一次 mark_branch（runtime.rs:890），`edit_last_user` 末尾再落一次（runtime.rs:861）。第二次冗余——重开按「末记录祖先链」还原（runtime.rs:651-660），有无该标记重开都落在编辑分支；测试 `edit_appends_new_user_record_and_reopen_lands_on_it`（runtime.rs:2783-2816）已验证重开正确。代价是每次编辑多一行 JSONL。无害，可保留（与 fork 路径 fork_from+mark_branch 的 uniform 风格一致），P3 记录。

**3. 活跃 turn 先打断 — 实现机制与承诺不符（P1，见 Finding 1）。**
- 键位 busy 可用：Ctrl+U 无 busy 拦截（tui.rs:408-416），Ctrl+W busy 可用、空输入拒绝（tui.rs:419-431）；测试覆盖 busy 发命令（tui.rs:1389-1398）。
- worker 分支 trigger 前置于动作：tui.rs:220-222（Retract）、237-239（Edit）；wrapper 内也有 trigger：runtime.rs:382-384、404-406。
- **但 trigger 在真实 TUI 流程中不可能命中进行中的回合**：worker 单线程串行处理命令（tui.rs:148 `for command in commands`），respond 在 worker 内同步执行（runtime.rs:265-323）；命令只在回合结束后才被处理，而 respond 返回前已清空标志槽（runtime.rs:319-321）。即 worker 处理 Retract/Edit 时槽必为 None → trigger 永不触发 → busy Ctrl+U/W 实际语义是「等回合自然跑完再撤回」，不是提案承诺的「先打断再等回合结束」（proposal.md:25、design.md D3「活跃回合被打断后回合尽快结束」）。对比 Ctrl+I 在 UI 线程直接 trigger（tui.rs:370-378）才是真打断；UI 侧 `app.interrupt_handle` 在 busy 期间持有当前回合标志（tui.rs:313），Ctrl+U/W 却未使用。
- 测试口径（respond 后重放 handle，runtime.rs:2844-2869）**只证明「有 handle 时 wrapper 会 trigger」，而「动作执行时槽内有 handle」这一前提在生产流程中不可达**——测试口径不成立为 busy 路径的行为证据，red-record.md:29-30 自己也承认是模拟。行为本身安全（命令串行化保证撤回从不在回合中途执行，比 spec 字面要求更强的隔离），但 spec Requirement「Retract or edit interrupts an active turn first」的 THEN（"the interrupt flag is triggered before the action executes"）在真实流程中根本不发生（handle 为 None），属空转合规。

**4. 编辑权边界 — 成立。**
- 编辑对象 = `user_branch_points()` 末条，该列表从活跃分支内存视图过滤 `role == Role::User`（runtime.rs:803-820，视图由 activate_branch 裁剪）——结构上只可能撤/编活跃分支最近一条 user。
- 无 user / 单条 user：`points.len() < 2` → `RecordNotFound("no earlier user message")`（runtime.rs:827-832），测试 runtime.rs:2818-2836 断言报错且文件字节不变（2834-2835）。非 user 目标在 `rewind_to` 再拦一道（runtime.rs:873-877，kind/role 校验），有既有测试 rewind_to_non_user_record_is_rejected 覆盖。

**5. 文件副作用不回滚 — 成立（无直接测试，P3）。**
- 撤回/编辑全路径（runtime.rs:826-861、867-891、381-421）只有 journal append 与内存操作，无任何 `std::fs::write/remove` 触碰工作区；唯一的文件写是无关的 export_transcript（runtime.rs:468-489，写 `<session>.export.txt` 派生文件）。
- spec 第 4 条 Requirement 的场景「Workspace files survive retraction」没有对应测试；因实现无触碰路径，直测将是同义反复，可接受但记录。

**6. spec 4 Requirements 勾稽 — R1/R2/R4 成立，R3 见 Finding 1；blank edit 错误变体偏离 design（P2，见 Finding 2）。**
- R1 两场景：runtime.rs:2762-2781（返回文本+视图截断+字节前缀）、2818-2836（<2 拒绝不落盘）。✓
- R2 两场景：runtime.rs:2783-2816（视图以新 user 收尾、旧记录可读、重开落编辑分支）、2818-2836（空白拒绝不落盘）。✓
- R3：字面机制死路径（核验 3）。R4：实现干净、无直测（核验 5）。
- blank edit 用 `SessionError::RecordNotFound("blank edit")`（runtime.rs:849-850），Display 文案为 "session record does not exist: blank edit"（dilu-session/src/lib.rs:60）——语义误导；且 design.md D2 明文写「InvalidRecord 语义错误」，实现与 design 也不一致。SessionError 现成有 `EmptyField(&'static str)`（lib.rs:40，文案 "session record field is empty: {field}"）更贴切。

**7. design 偏差勾稽 — 偏差已记录但主文档未回写（P2，见 Finding 3）。**
- proposal.md:26「撤回并把被撤回文本放回输入框，用户改完回车即编辑后重发」、design.md:29/52 同口径；实现定稿为「输入框当前文本 = 编辑后内容，Ctrl+W 直发 EditLastUser；被撤原文经 `Retracted: <text>` notice 展示，无回填」（tui.rs:419-431、224；red-record.md:26-28、tasks.md 3.1 已记录）。实现版其实比原 design 更自洽（原「回填+回车重发」流程会让 edit_last_message 在 TUI 无人调用，且 D5-6「返回给输入框」一句与实现不符——编辑确认文本实际走 notice，tui.rs:240-242）。proposal/design/D5-6 需在归档（task 4.3）前回写定稿口径。

**8. trait 默认兼容与 session_error 同口径 — 成立。**
- trait 默认 `Err("Retract/Edit is not supported…")`（tui.rs:82-89），与 fork/export/rewind 默认同款；既有 mock 后端零改动（68 passed 编译/运行佐证）。
- wrapper 错误面与 fork/rewind 完全同构：Ok 路径 `journal_poisoned()` 探测 + `unpersisted_response = None`（runtime.rs:386-392、408-414，对照 fork 359-366、rewind 432-438），StorePoisoned → `session_error = true` + 统一文案。worker 响应 turn:false、session_error/is_session_error 口径一致（tui.rs:227-235、244-252），drain_one_response 对 turn:false + session_error 禁用后端并清排队（tui.rs:325-331），与既有动作响应同闸。

## Review

- **Correct**：原文永存（append-only + 前缀断言 + read_path 链测试）；撤回完全复用 rewind_to、<2 口径三处一致；编辑权边界由活跃分支视图结构性保证；实现无任何工作区文件触碰路径；trait 默认与 session_error 面和 fork/rewind 逐行同构；6 条新测试与 design D5 一一对应。
- **Fixed**：无（只读评审，未改任何文件）。
- **Finding 1（P1）**：busy「先打断」承诺未由机制兑现——worker/wrapper 的 trigger（tui.rs:220-222、237-239；runtime.rs:382-384、404-406）在真实流程中是死路径（worker 串行处理 + respond 结束清槽 runtime.rs:319-321，动作执行时槽必为 None），busy Ctrl+U/W 实际是「等回合跑完再撤回」，与 proposal.md:25、design.md D3、spec R3 场景、ROADMAP.md:85-86「活跃 turn 先打断」均不符；测试 runtime.rs:2838-2869 的前提（动作时槽内有 handle）在生产不可达。**最小修复**：在 handle_key 的 Ctrl+U/W 分支里 busy 时直接 `app.interrupt_handle` trigger（与 Ctrl+I 同款，tui.rs:370-378 为模板）+ 一条 status 提示；或反向收口——把 spec/design/proposal 改写为「忙时排队、回合结束后执行（动作从不在回合中途执行）」并与 ROADMAP 措辞对齐。二者选一，必须在 task 4.3 归档前落定。行为本身安全（串行化保证无中途变更），故不 BLOCK。
- **Finding 2（P2）**：blank edit 错误变体 `RecordNotFound("blank edit")`（runtime.rs:849-850）偏离 design.md D2 明文的 InvalidRecord，用户可读文案 "session record does not exist: blank edit" 误导。最小修复：改用 `SessionError::EmptyField("content")`（现成变体，dilu-session/src/lib.rs:40），或按 design 用 InvalidRecord 并回写 design。
- **Finding 3（P2）**：Ctrl+W 定稿口径（输入框文本 = 编辑后内容、无自动回填、原文走 notice）与 proposal.md:26、design.md:29/51-52、D5-6 的「放回输入框」描述冲突；red-record.md:26-28 已记录但主文档未回写。归档前回写 proposal/design（按实现的更自洽版本改），保持规格驱动流程的文档-实现一致。
- **Finding 4（P3）**：`edit_last_user` 末尾 mark_branch（runtime.rs:861）与 rewind_to 内部标记重复，冗余无害（重开语义已测正确，runtime.rs:2811-2815）；可删或加一行注释说明双标记是有意为之。
- **Finding 5（P3）**：spec R4「Workspace files survive retraction」场景无直接测试；实现无触碰路径，可不补，若补则是 tmpdir 工作区文件 + 撤回后字节比对各一行。
- **Finding 6（P3）**：Ctrl+W 发命令前 `std::mem::take` 清空输入框（tui.rs:425），动作失败（如单条 user 会话、存储毒化）时已输入的更正文本不回填，用户需重打；与 btw 现状同款（一致性可接受），建议失败 notice 时回填。
- **Merge verdict: OK with notes** — P1 必须在 task 4.3 归档前解决（UI 触发修复或口径回写，二选一）；P2×2 建议随归档一并回写；P3×3 可选。P1 不构成 BLOCK 的理由：实际行为安全且更强（动作严格在回合之间执行），缺陷在「文档承诺的交互语义」而非数据正确性。

**未核验**：未重跑 cargo test/clippy/fmt/openspec validate（采信任务方提供的绿证据）；未逐一审计其他 ConversationBackend 实现者（默认方法兼容性以全量测试通过佐证）；未核对 ROADMAP 回写勾稽（task 4.3 未完成，属后续步骤）。

---
Ponytail 备注：跳过了重跑测试与 openspec validate（采信已有绿证据），以及全仓后端实现者清点；最大风险是 Finding 1 的口径二选一未落定前不要归档。