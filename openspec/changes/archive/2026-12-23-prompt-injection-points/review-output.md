## 评审报告：openspec change `prompt-injection-points`（只读评审，未改任何文件）

**Verdict：BLOCK（须返工后归档）** — 1 个 P1：TUI 双队列去重与规格 delta 自相矛盾，内核已消费注入后镜像仍会被当作新回合重复投递；归档会把代码做不到的行为写进权威契约。

---

### 逐条核验

**1. 注入只发生在工具边界 — 通过**
- `crates/dilu-core/src/agent.rs:296` 主循环；`:298` 循环顶先判打断；`:305-311` 注入检查要求 `!journal.load_messages()?.is_empty()` 且末条 `message.role == Role::Tool` 才 drain。首轮请求前 journal 末条是刚追加的 user 消息（`:239-279` 段），role != Tool，不注入，与代码注释（`:301-303`）一致。
- 测试 `queued_prompt_is_injected_at_tool_boundary`（`agent.rs:897`）断言首轮请求无 `[queued] `、第二轮请求尾部是注入 user 消息、journal 为一条 user 记录。

**2. drain-all FIFO 合并为一条 `[queued] ` 前缀 user 记录 — 通过**
- `agent.rs:313-323`：`pending.drain(..)` → `format!("[queued] {prompt}")` → `join("\n")` → 追加一条普通 `Role::User` Message（`tool_calls: Vec::new(), tool_call_id: None`），无特殊 kind，append-only。
- 测试 `multiple_queued_prompts_inject_fifo_in_one_record`（`agent.rs:951`）断言合并文本与 journal user 记录数。

**3. 打断优先于注入 — 通过**
- 回合开始前打断：`agent.rs:291-293` 直接 `finish_interrupted`，到不了注入检查；循环顶打断：`:298-300` 先于 `:305`；工具轮内打断：工具错误消息落盘后 `:433-435` 直接返回，同样到不了下一轮的注入检查。三条路径注入均不消费。
- 测试 `interrupted_turn_leaves_queued_prompts_queued`（`agent.rs:998`）断言队列仍剩 1 条、无模型请求。但注意：该测试只覆盖「回合开始前打断」，「工具轮进行中打断」路径（`:433`）无测试，见 F4。

**4. 不挂队列（None）行为与现状一致 — 通过**
- `agent.rs:122` 字段、`:151` 默认 None、`:305` `if let Some(...)` 短路。运行时 trait 默认实现返回 None：`crates/dilu/src/tui.rs:60-65`；`AppState.injection_queue` 默认 None（`tui.rs:433`）→ busy 提交不 push、finish 正常投递，即既有排队语义。
- 测试 `turns_without_injections_keep_requests_unchanged`（`agent.rs:1035`，构造时不挂句柄）。

**5. TUI 双队列去重 — 不通过（P1，见 F1）**
- busy 提交双份镜像：`tui.rs:452-470`（注入队列 push `:454-458`，UI queued + Queued 行 `:460-470`）。
- finish 去重条件：`tui.rs:532-535` + `frontend_queued_in_injection_queue`（`:561-566`，只比对注入队列队首）。
- 问题：内核消费后注入队列变空 → `frontend_queued_in_injection_queue` 返回 false → finish 弹出镜像并作为新回合投递。测试 `finish_skips_injected_mirror_and_keeps_queue_hint`（`tui.rs` 约 1065 起）第二段明确断言 `next == Some("mid-turn nudge")`——即设计（design.md D6「内核消费后（队列空）镜像恢复正常接续投递」）与实现一致地**重复投递**，而本 change 自己的规格 delta（`specs/prompt-injection/spec.md` Scenario "The mirror prompt is not re-sent after injection"：内核已在工具边界消费 → 回合结束**不得**再次投递同一消息）和评审要求第 5 条都被违反。真实时序复现：T1 进行中提交 A → 工具边界 drain（journal 得 `[queued] A`）→ T1 结束 → finish 弹出镜像 A → 作为 T2 的 prompt 再发一次，模型处理同一条指令两遍。
- 未消费侧（跳过 + 排队提示 `tui.rs:542-557`）与测试第一段一致，且 D7 描述吻合。

**6. 子代理不挂注入队列 — 通过**
- `crates/dilu-core/src/tools/delegate.rs:111-113`：`AgentLoop::new(...).with_tool_call_limit(...).with_delegation_depth(...)`，未调 `with_pending_injection`。全仓 `with_pending_injection` 调用点仅 `agent.rs`（生产接线在 `runtime.rs:283`）与测试。proposal Non-goals 与之一致。

**7. 红记录 / tasks / design 勾稽 — 部分不通过（P2，见 F2）**
- red-record.md 声称五条测试，其中第 5 条 `loop_without_injection_handle_behaves_unchanged` 全仓 grep 无匹配，**不存在**；tasks.md 1.1 同样写「测试五条」。实际只有 4 条注入测试（`agent.rs:897/951/998/1035`）。
- design.md D6、D7 与实现行为一致（含 D6 的错误裁决，见 F1）；D5 第 3 条「逐字节一致」与实际断言强度不符（见 F3）。
- 集成测试 `backend_injects_queued_prompt_at_tool_boundary`（`crates/dilu/src/runtime.rs:2225`）覆盖请求面 + journal 持久化（重开会话仍在），runtime 接线（`:137` 字段 / `:252` 初始化 / `:257-259` getter / `:283` 每回合挂同一 Arc）核对无误；TUI 句柄在 backend 移入 worker 线程前探测一次（`tui.rs:93-99`），共享同一队列，时序正确。

---

### 问题列表

**F1（P1，阻塞归档）— 内核消费注入后，finish 重复投递同一消息**
- 位置：`crates/dilu/src/tui.rs:532-540`（投递条件）、`:561-566`（仅队首比对）、design.md D6、`tui.rs` 测试 `finish_skips_injected_mirror_and_keeps_queue_hint` 第二段。
- 证据：规格 delta Scenario "The mirror prompt is not re-sent after injection" 明文禁止；实现与测试断言相反行为；真实时序推演见核验 5。
- 最小修复：finish 时对 UI queued 做同步对账——内核 drain 是 FIFO 全量取空，凡不再存在于注入队列中的队首镜像（按序比对）应**弹出并丢弃**（同时清掉对应 Queued UI 行或转为提示），仅保留仍在对齐位置的镜像并显示排队提示；同步修改 D6 裁决与该测试断言（改为断言 `next == None` 且镜像被清）。规格 delta 不动。

**F2（P2）— 红记录与 tasks 虚报测试条数**
- 位置：`red-record.md` 测试清单第 5 条、`tasks.md` 1.1。
- 证据：`loop_without_injection_handle_behaves_unchanged` 全仓不存在（grep 零匹配）；None 短路实际由 `turns_without_injections_keep_requests_unchanged`（`agent.rs:1035`，不挂句柄构造）覆盖。违反宪法 Article 8（诚实：没做就写没做）。
- 最小修复：把 red-record 与 tasks 改为「四条测试，None 短路由第 3 条兼盖」，或补上独立的第五条（挂空队列句柄）。

**F3（P3）— 「无注入逐字节一致」断言弱于声明**
- 位置：`agent.rs:1035-1063` 只断言所有请求不含 `[queued] ` 子串，未与改动前基线逐字节比对；基线回归实际靠既有测试 `executes_registered_tool_and_returns_final_answer`（`agent.rs:1068`）间接兜底。tasks 1.1 / red-record 的「逐字节一致」措辞应降格或补强断言。

**F4（P3）— 工具轮进行中打断 + 已排队注入的路径无测试**
- 位置：`agent.rs:433-435`（轮内打断返回）逻辑上保证注入不消费，但测试只覆盖回合开始前打断（`agent.rs:998`）。规格 Scenario "Interrupted turn keeps queued prompts queued" 的主场景（边界前打断）缺直接测试。

**F5（P3）— 边界检查每次循环全量克隆消息列表两次**
- 位置：`agent.rs:306-311`：`journal.load_messages()?` 连调两次（`is_empty` + `last`），长会话多轮工具循环下是每轮 O(n) 克隆。功能正确，性能小额浪费；顺手改成 load 一次取末条即可，非本 change 阻塞项。

---

### 结论

**BLOCK**：修复 F1（finish 对账丢弃已消费镜像 + D6/测试同步改判）并处理 F2（红记录勾稽改四条）后可复验归档；F3-F5 可随返工顺带或记为已知事项。tasks.md 4.2（独立评审）对应本报告，4.3 返工后勾稽。

（未核验项：未实际运行 `cargo test` / `clippy` / `openspec validate`，采信任务给定的全绿证据；未审查本次 diff 之外的既有代码质量。）