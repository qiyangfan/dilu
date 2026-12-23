## Review — session-fork-export 第二轮返工复评（只读，未改任何文件）

### 逐条核验（8 项声称）

**1. P1-1 ✓ 属实且正确。**
- `fork_last_user_message`（crates/dilu/src/runtime.rs:335-367）：`fork_from(&fork_point).and_then(|()| self.journal.mark_branch())`（runtime.rs:341-344），fork 成功即落 `agent.branch` 标记；`StorePoisoned` 置 `session_error` fail closed（runtime.rs:355-359）。
- `open` 重开不再找标记：runtime.rs:505-521 注释明写「一律按『末记录祖先链』重建」，取 `read_all().last()` 的 id 调 `activate_branch(&tip)`（runtime.rs:516-520）。
- e2e `backend_fork_and_export_round_trip_through_runtime`（runtime.rs:1406-1497）改为全视图精确断言：`view.len()==4`、`[system, u1("first question"), u2("second take"), a2("reply 1")]`（runtime.rs:1488-1496），被弃的 `reply 0` 不在断言中且被 len==4 排除。弱断言问题已消除。

**(c) parent 接线 ✓ 正确。** `fork_from` 内 `activate_branch` 把 `last_record_id` 置为分叉点（runtime.rs:566-567，经 read_path 重建后赋值）；`mark_branch`（runtime.rs:589-602）生成 `SessionRecord::new(id, parent=last_record_id=分叉点, BRANCH_KIND, {"tip": 分叉点})`，append 后 `last_record_id = marker id`；后续 `append_message` 以 `last_record_id`（= marker）为 parent（runtime.rs:651-659）。链为 `u1 → marker → u2 → a2`，`read_path(a2)` 全含，message 循环跳过 branch kind → 视图 [system,u1,u2,a2]。单测 `fork_creates_sibling_branch_and_export_is_readonly`（runtime.rs:1502-1561）fork→append→mark→重开断言 len==2、[1]=="second take"，与此一致。

**(b) 「分叉后未续写就退出」场景 ✓ 自洽，可接受。** 生产入口 `fork_last_user_message` 硬接线 `mark_branch`，标记记录本身成为末记录，其祖先链 = 分叉点链 → 重开落 [system, u1]，不含被弃 a1。「末记录 = 被弃 a1」仅两条路可达：①裸调 `fork_from` 不 mark——非生产用法，且违反 spec SHALL①「活跃分支变化须落标记」（fork_last_user_message 已示范正确用法）；②无标记的旧会话——本就是主干，重开沿末记录祖先链 = 旧行为无回归，恰是 spec「Reopen without markers uses the trunk」场景（spec.md:25-27）的既定语义。design D2 对「隐式推断」的否决理由（分叉不接消息则 tip 留旧分支）正是由 mark_branch 把末记录搬到新分支来解决的，叙事自洽。

**2. P2-1 ✓。** 标记 tip 方案废弃；design.md D2 已重写为末记录祖先链，并保留被否初版及否决理由（「以标记 tip 裁剪会把标记后的续对话全部裁掉」，design.md:21-23）。代码无任何按 marker tip 还原的路径（`BRANCH_KIND` 仅 runtime.rs:28 常量与 runtime.rs:598 append 两处）。

**3. P2-2 ✓。** `BackendResponse` 增 `turn: bool`（tui.rs:66-77）；Prompt arm `turn: true`（tui.rs:127-130），Fork/Export arms `turn: false`（tui.rs:138-143, 152-157）；drain 推 System notice 后 `if !response.turn { continue; }`（tui.rs:186-196），动作响应不进 `finish`。**(d) 构造点无漏改**：全仓 grep `BackendResponse` 仅 tui.rs:66/120/127/140/154/179 六处，三个字面构造点均已带 turn；tui 测试（含 tui.rs:672-718）只经命令通道与 worker 产出响应，无字面 `BackendResponse` 构造。命令按序处理、动作响应不置 busy，空闲窗吞回复的竞态已关。

**4. P2-3 ✓。** `activate_branch` 补 `SUMMARY_OVERLAY_REMOVE_KIND` 分支（runtime.rs:549-563），**(e) index 语义与 open 全量重放一致**：两侧均在各自重放序列上增量维护 `overlays` 并以 `index < overlays.len()` 过滤（open 侧 runtime.rs:489-494，activate 侧 runtime.rs:553-556），remove 前都有 `apply_summary_overlays` 校验。写入侧 `remove_summary_overlay` 落盘前有内存校验，分支祖先链上必含被引用 overlay；open 线性预扫对祖先链记录的 overlays 集合是分支视图的超集，不会误报 InvalidRecord，中间态错位由末尾 `activate_branch` 权威重建覆盖。与本轮改动一致，无新缺陷。

**5. P3-1 ✓。** tui.rs:68 注释已为「fork / export 动作的用户可读提示（成功与失败都给文本，System 行展示）」。

**6. P3-2 部分 ✓（见 P3 新发现）。** 编号已修（1.2/1.3/1.4/2.1），1.1、2.4 已勾，2.6 新增且已勾。但 tasks.md 1.3 措辞仍写「open 时最近标记优先、无标记回退主干」——与实现（open 一律末记录祖先链、不看标记）矛盾，未随 D2 修订同步；2.6 自身写「复评通过后勾掉本行」却在复评前已勾 [x]，自相矛盾。

**7. P3-3 ✓（代码注释残留见 P3 新发现）。** design.md D2 已重写（含否决记录），D4 改「原始消息视图；overlay 只影响模型上下文，不影响呈现」（design.md D4），tasks 1.4 同步为「原始消息视图（与 load_messages 一致）」。

**8. P3-4 ✓。** `fork_and_export_keys_dispatch_only_when_idle_and_capable`（tui.rs:672-718）：不支持 → 静默不发命令；支持 + 空闲 → Ctrl+F/Ctrl+E 分别发出 `ForkLastUser` / `ExportTranscript`；busy → 两键均忽略。覆盖完整。

### 新发现

- **P2 ｜ spec delta SHALL② 与实现机制不符（proposal / tasks 同病），须在 2.5 归档前修订。**
  位置：openspec/changes/session-fork-export/specs/session-fork/spec.md:19（「SHALL reopen on the most recent marker's branch」）；proposal.md「What Changes」第二条（「`SessionJournal::active_branch()`……重开会话默认落在最近一次标记的分支」——旧机制 + 该方法名在代码中不存在，全仓 grep 无 `active_branch`）；tasks.md 1.3（「最近标记优先」）。
  证据：实现是 open 一律按末记录祖先链重建、完全不读 marker（runtime.rs:505-521）；marker-wins 与末记录链在「fork→mark→续写→重开」下结果分歧——严格按 marker 记录的 tip 还原会丢掉标记后续写（正是 P2-1 证明有缺陷的方案），而现 spec 措辞恰恰许可它。生产流中两者碰巧重合，三条 SHALL 场景都能过，但归档后 spec 是行为唯一权威口径，不能留一个会诱导回归错误实现的契约句。最小修复：SHALL② 改为「按末记录祖先链重开（标记后即标记分支及其续写）、无记录回退主干」，并同步 proposal 第二条与 tasks 1.3 措辞。
- **P3 ｜ runtime.rs:621-622 `export_text` 注释残留旧口径**：「视图与 load_messages 一致（overlay 应用后）」——`load_messages` 返回原始消息、overlay 只进 `load_context`，「overlay 应用后」错误，与已修订的 design D4 矛盾。删括号即可。
- **P3 ｜ tasks.md 2.6 复评未过先勾 [x]**，与其文字「复评通过后勾掉本行」矛盾（本复评若通过则成立，但勾选动作发生在复评前）。
- **P3 ｜ drain 对 turn:false 响应忽略 `session_error`**（tui.rs:186-196 只消费 notice 与 interrupt_handle 即 continue）：fork/export 毒化会话后 TUI 不立即禁用后端，要到下一次 prompt 失败才经 finish 禁用；危害限于一次注定失败的多余尝试，无数据损失。design D5「TUI 按既有 session_error 路径禁用后端」的措辞与该行为有出入，可改 D5 措辞或在 drain 里对 `response.session_error` 提前置 `app.backend_available = false`。

### 验证声明

本子代理无 shell 工具，以下命令未执行，须由 supervisor 复跑确认：`cargo test -p dilu --locked`、`cargo clippy -p dilu --all-targets --locked -- -D warnings`。tasks 2.3 声称 workspace 232 passed / clippy 0 error，属作者自报，本轮仅静态核验。工作区含大量其他并行任务的未提交改动（runtime.rs +968 等），已按归属排除，不在本评审范围。

### Merge verdict

**MERGE（附 notes）** — 8 项声称全部真实落盘且逻辑正确，fork→续写→重开生产路径满足 spec 三 SHALL 的场景行为，遗留问题集中在契约文字（P2 的 spec/proposal/tasks 措辞与实现机制不一致，须在 2.5 归档前同步）与 3 个 P3 注释/勾选/禁用时机小项，均不阻塞代码合入；归档（2.5）前必须先修 P2 文字。