## Review — openspec change `session-fork-export`（独立只读评审）

### 确认正确的要点

**1. append-only 红线成立（宪法 Article 4）**
- `fork_from`（runtime.rs:566-571）只做 `store.read_path(record_id)?` 校验 + `activate_branch` 内存切换，不 append、不改任何字节；纯内存裁剪。
- `mark_branch`（runtime.rs:573-588）只 append 一条 `agent.branch` 记录（runtime.rs:28 定义 kind），不改历史。
- `export_transcript` 唯一写的是旁文件 `<session>.export.txt`（runtime.rs:375 `std::fs::write`，覆盖写），不触碰会话文件；全仓 grep 确认 dilu-session 无 truncate/set_len/rename，`OpenOptions` 仅 create+append+read（dilu-session/src/lib.rs:95-116），append 走 `sync_data`（lib.rs:128-142）。
- 测试实证：fork 后会话文件 `starts_with(bytes_before_fork)`（runtime.rs:1509）；导出前后字节完全相等（runtime.rs:1531-1534）。

**2. 旧会话兼容成立**
- dilu-session `load` 对 kind 无白名单（lib.rs:181-193），旧读取方遇到未知 `agent.branch` 走 if/else 链静默跳过（runtime.rs:460-501 无 else 报错），不会拒读；首记录 SESSION_KIND 校验不受影响（runtime.rs:455-457）。
- 无标记旧线性文件重开视图不变，有测试 `reopen_without_branch_marker_falls_back_to_trunk`（runtime.rs:1369-1385）。

**3. 环不可能、fail closed**
- append-only DAG：`validate_new_record` 的 MissingParent/DuplicateId/MultipleRoots（lib.rs:194-210），新记录 parent 必须已存在；`read_path` 带 visited 环检测（lib.rs:149-179）。`fork_from` 先 `read_path` 校验再切内存，分叉点不存在不落盘。
- 存储毒化后读写全拒（lib.rs poisoned 检查）；fork 的 `Err(StorePoisoned)` 与毒化探测都置 `session_error`（runtime.rs:343-356），TUI 侧禁用后端，写路径 fail closed 与既有语义一致。

**4. 导出无凭据**
- 头部仅 provider id / model / unix 时间戳（runtime.rs:366-373），会话记录 payload 只有 role/content/tool_calls/tool_call_id；测试断言不含密钥串（runtime.rs:1477）。无标记文件重开不报错。

**5. TUI 交互主体正确**
- busy 时 Ctrl+F/Ctrl+E 被忽略（tui.rs:230-231 `if !app.busy` 守卫），硬打断 Ctrl+I 先于分叉处理（tui.rs:220-227）；能力探测启动一次（tui.rs:82,86），后端不支持时 trait 默认 Err/false（tui.rs:44-56）。错误以 System 消息进 transcript，不中断 TUI（tui.rs:180-185）；正常（非 busy）路径 `finish` 直接 no-op（tui.rs:442-444），动作响应不会伪装成回合结果。
- Ctrl+F/Ctrl+E 分支的 `return` 吞掉其余 Ctrl 组合键与改动前行为等价（原 Char 分支本就排除 CONTROL），无回归。

**6. spec 场景逐条对应**
- 「Fork keeps prior bytes intact」→ runtime.rs:1509 断言 + append_message 以 `last_record_id`（=分叉点）为 parent（runtime.rs:633-648）。
- 「Forked conversation excludes the abandoned tail」→ 内存视图断言 `[first question, second take]`（runtime.rs:1513-1515）、导出不含被弃回复（runtime.rs:1529）。
- 「Reopen lands on the marked branch」→ mark_branch 后重开视图相等（runtime.rs:1520-1526）。
- 「Export does not change the session」→ runtime.rs:1531-1534 字节相等。
- ROADMAP.md:74 条目未勾与 tasks 2.5 待办一致，勾稽如实。

### 问题清单

**P1-1｜spec 生产路径不成立：TUI 分叉后重开回到含被弃尾部的视图**
- 位置：runtime.rs:505-512（open 无标记回退）+ runtime.rs:335-341（fork_last_user_message 不调 mark_branch）。
- 证据：spec.md:19 要求「SHALL record an explicit branch marker **when the active branch changes**」；fork_from 改变活跃分支却不写标记，而生产唯一分叉入口就是 Ctrl+F（grep 全仓：`mark_branch` 仅 runtime.rs:573 定义 + runtime.rs:1520 测试调用，生产零调用）。无标记时 open 保留**全文件线性重放**（runtime.rs:511 注释自认），文件顺序为 `[u1, a1(被弃), u2', a2']`，重开视图含被弃的 a1——违反 spec.md:27「follows the last record's ancestry」（末记录 a2' 的祖先链不含 a1），也违反 proposal.md 自己的承诺「分叉后该消息之后的记录不再出现在活跃分支」。e2e 测试用弱断言 `any(=="second take")`（runtime.rs:1474-1477）恰好掩住此问题。
- 最小修复方向：① fork_last_user_message 在 fork_from 成功后调 `mark_branch()`；② open 无标记路径改为 `activate_branch(last_record_id)`（严格按 spec「末记录祖先链」）；③ 重开取最近 branch 标记**记录自身的 id** 作 tip（`activate_branch(marker.id)`），使标记后的继续对话不被裁掉（同时化解 P2-1）。测试侧把 runtime.rs:1474-1477 改为全视图精确断言。

**P2-1｜mark_branch 冻结 tip：标记后继续的消息在重开时从视图消失**
- 位置：runtime.rs:573-588 + 505-512。标记记录 parent=tip 且 payload tip=tip，标记后 append 挂在标记记录下；重开却 `activate_branch(payload.tip)`，标记及其后消息全被裁掉。design.md D2「以其 tip 为活跃分支」与「分支继续生长」（D3「此后自然 append 逐条接在新分支上」）互相矛盾。生产暂不可达（mark_branch 无生产调用），但 btw/消息编辑复用即触发。修法并入 P1-1③。

**P2-2｜drain/finish 窄窗竞态：fork/export 响应可能吞掉真实 prompt 回复**
- 位置：tui.rs:186-192（无条件 `app.finish`）+ tui.rs:442-444（`!busy` 直接 return）。时序：空闲按 Ctrl+F → 同窗口内 Enter 提交（submit 置 busy，tui.rs:433-436）→ fork 响应先到，`finish` 把 fork 文本当回合结果收尾并置 busy=false → 真正的 prompt 响应到达时 `!busy` no-op，**模型回复从 UI 丢失**；且此时 fork 文本会 System+Assistant 双显。会话数据无损，纯 UI 层。最小修复：`BackendResponse` 加来源标记（如 `turn: bool`），非回合响应只推 notice、跳过 `finish`（仍更新 interrupt_handle）。

**P2-3｜activate_branch 不处理 `agent.summary_overlay_remove`：被移除的 overlay 在分支视图复活**
- 位置：runtime.rs:528-563 只处理 MESSAGE_KIND 与 SUMMARY_OVERLAY_KIND；open 全量重放则处理 remove（runtime.rs:489-501），两者不一致。可达路径：压缩产出 overlay → `remove_summary_overlay` 落盘（runtime.rs:677-694）→ 之后 Ctrl+F 分叉 → 分支视图含已删除的 overlay，`load_context`（runtime.rs:616-623）把过期摘要送进模型上下文。修法：activate_branch 循环补上 remove 分支（与 open 同逻辑）。

**P3-1｜notice 注释与实现不符**
- tui.rs:68 注释「Err 时为 None」，实际 Err 也 `Some(text)`（tui.rs:135,149）。改注释即可。

**P3-2｜tasks.md 勾稽瑕疵**
- tasks.md:7/10/13 编号笔误 `[x] .2/.3/.4`（缺 `1`）；tasks.md:5 的 1.1 未勾但 red-record.md 已完整记录红（2026-12-23 编译失败三连），应补 `[x]`。

**P3-3｜design D4 / tasks 1.4「overlay 应用后视图一致」与实现不符**
- `export_text`（runtime.rs:607-625）与 `load_messages`（runtime.rs:628-631）返回原始消息；overlay 只在 agent.rs:296 应用于模型上下文。导出视图实际与 TUI transcript 一致（原始面），spec.md 本身未要求 overlay（不升 P2），但 design.md D4 与 tasks.md:15 的表述应改为「原始消息视图」。

**P3-4｜Ctrl+F/Ctrl+E 键位无测试**
- tui.rs 测试清单（tui.rs:569-943）无任何 fork/export 键位用例；busy 忽略、无用户消息忽略（runtime.rs:337-340 的 "No user message to fork from."）均未覆盖。建议补两条 handle_key 级测试。

### Merge verdict

**BLOCK**

P1-1 为 spec SHALL 在生产路径不成立（Ctrl+F 分叉 → 重开丢分叉、被弃回复复活），且现有 e2e 弱断言掩盖之；须按最小修复方向返工后重评。P2-1/2/3 建议随本次一并处理（P2-1 可被 P1-1 修法顺带化解），P3 项可归档前清理。

---

*说明：本评审只读，未跑 make check、未改任何文件；runtime.rs 行号基于当前工作区版本。*
*省略未查：未实际运行测试套件（信任 tasks 2.3 记录的 232 passed，但 P1-1 表明弱断言下「通过」不等于「正确」）；未审 dilu-core 压缩控制器内部与 overlay 生成质量。风险：若 P1-1 修法采用「标记记录自身 id 作 tip」，需同步修订 design.md D2 文字与 red-record 补充红绿记录。*