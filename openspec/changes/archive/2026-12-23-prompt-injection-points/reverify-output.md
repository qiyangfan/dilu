## Review — openspec change `prompt-injection-points` 返工复验（只读，未改任何文件）

**Verdict：MERGE（可归档）** — F1–F5 六项返工全部核实落实，无阻塞遗留；两条 P3 报告性备注，不构成返工理由。

---

### 逐项复核结论

**1. F1（P1 主项）— finish 去重改判对账循环：通过**
- `crates/dilu/src/tui.rs:532-543`：`if self.injection_queue.is_some()` 内 `while let Some(front) = self.queued.front().cloned()` 逐条对账——镜像仍在注入队列（`tui.rs:534` `injection_queue_contains`）→ 弹出 UI 镜像、`remove_from_injection_queue`（`:536`，防同回合边界再注入）、`busy=true` 转正投递并 `return Some(front)`（`:537-539`）；镜像不在注入队列 → 仅弹出丢弃（`:541`），循环取空后 `return None`（`:543`）。句柄 None 走既有 `pop_front` 接续投递（`:546-550`），与改动前一致。
- 与规格 delta 场景 "The mirror prompt is not re-sent after injection"（`specs/prompt-injection/spec.md`）逐句对得上：内核已在工具边界消费 → 注入队列已空 → 镜像按「不在队列」分支丢弃，不再作为新回合投递。上一轮评审指出的「消费后队列空 → 误判可投递」路径已消除。
- 测试 `finish_skips_injected_mirror_and_keeps_queue_hint`（`tui.rs:1068-1104`）两段断言均改判到位：未消费段断言 `next == Some("mid-turn nudge")` + `busy` + 注入队列清空 + UI queued 清空（`:1083-1087`）；已消费段断言 `next == None`、`!busy`、队列清空（`:1090-1094`）。
- **对账语义漏洞核查（任务点名项）**：drain-all FIFO 下两条队列同序同压入，内容比对对**不同内容**严格正确（推演：`[A,B]` 全消费→全丢；`[A,B]` 只消费 A→丢 A 转 B；无边界→逐条转正，注入队列逐条清空，无残留）。**唯一漏洞是重复内容**：同内容消息跨边界提交时（如 UI `[A1,A2]`、A1 被边界消费、注入队列剩 `[A2]`），`injection_queue_contains`（`:554-560`，`.any(|queued| queued == prompt)`）按内容匹配会把已消费的 A1 误判为未消费而转正、把未消费的 A2 误判为已消费——两条消息内容相同时，模型可见序列（边界注入一条 + 新回合一条）与预期**观察等价**；但 3 条以上重复且后续回合再有边界时，会静默少投递一条（推演见复验记录）。边界条件：精确同内容 + 恰好跨边界 + 多条并存，实际触发面极窄，且 `tui.rs:553` 注释「FIFO 同序，内容比对足够」对该情形声明过强。见遗留 P3-1。
- 其余路径核对：`exit_requested` 分支（`tui.rs:522-526`）先于对账返回，退出时不投递不丢弃，属既有退出语义；session_error 清 UI 队列（`:495`）不清注入队列，后端已死无后续消费面，与改动前失败路径同风格；`drain_results` 各 `finish` 调用点（`:215-222`、`:274-277`、`:283-287`、`:299-302`）统一走同一对账，无旁路。

**2. F2 — 红记录/tasks 勾稽：通过**
- `red-record.md` 测试列表五条与全仓实存一一对应：`agent.rs:896`（边界注入）、`:950`（FIFO 合一）、`:1102`（无注入 + None 短路兼盖）、`:997`（回合前打断）、`:1034`（轮内打断，返工补）。勘误段如实写明初稿 `loop_without_injection_handle_behaves_unchanged` 未单独成测、None 短路并入第 3 条，符合宪法 Article 8。
- `tasks.md:1.1` 同步为「测试五条……工具轮内打断不消费（评审 F4 补）」，与 D5 五项、red-record 一致。
- 小 nit：red-record 标题行写「共四条」但列表实际五项（第 5 条标注返工补）——「共四条」指红阶段批量，可读懂但字面自相矛盾，见遗留 P3-2。

**3. F3 — D5 措辞降格：通过**
- `design.md` D5 第 3 条现为「无注入时请求不含注入前缀（回归保护靠既有回合测试兜底）」，与实际断言强度一致（`agent.rs:1102-1131` 仅断言所有请求不含 `[queued] ` 子串），基线回归确由 `executes_registered_tool_and_returns_final_answer`（`agent.rs:1134`）兜底。声明与证据对齐。

**4. F4 — 工具轮内打断补测：通过**
- `interrupt_during_tool_round_leaves_queued_prompts_queued`（`agent.rs:1034-1100`）：`InterruptingTool`（夹具 `agent.rs:1613-1649`，`execute` 内 `fetch_add` 计数后 `trigger()`）在工具执行中触发打断 → 工具消息落盘 → `agent.rs:431-434` `if interrupted` 直接 `finish_interrupted`（`:463`），循环顶注入检查（`:305`）不可达。
- 断言强度足够：注入仍剩 1 条且内容正确（`:1069-1074`）、`captured.len() == 1` 仅一次模型请求（`:1077-1078`）、journal 无 `[queued] `（`:1079-1084`）、工具恰好执行一次（`:1068`）。四项联合证明「轮内打断不消费注入、无第二轮」。
- 机制 nit：red-record/tasks 描述「工具错误落盘后直接收尾」，本夹具中工具实际返回成功值（打断在执行内触发），收尾走的是轮后 `interrupted` 判定而非工具错误消息路径；被测行为本身覆盖到位，仅描述与夹具机制略有出入。并入 P3-2 一并记为措辞问题。

**5. F5 — 边界检查单次 load：通过**
- `agent.rs:305-311`：注入条件现为单次 `journal.load_messages()?.last().is_some_and(|message| message.role == Role::Tool)`（`:306-308`），原来一轮两次全量克隆已消除。功能语义不变（末条为 Tool 才注入，首轮请求前末条是 user 不注入）。

**6. design.md D6/D7 改判：通过**
- D6 现为对账裁决定稿：不在注入队列 = 已消费丢弃不重发（规格硬语义）；仍在 = 转正投递并从注入队列移除；None 走既有接续——与 `tui.rs:532-543` 实现逐条对应；被否决备选含「仅队首比对」（即上轮 F1 的错误方案），留档正确。
- D7 与转正路径的 UI 语义一致（转正投递 + 从注入队列移除，仅已消费才丢弃），与测试第一段断言吻合。

---

### 遗留问题

**P3-1 — 重复内容消息跨边界的对账误归属（报告性）**
- 位置：`crates/dilu/src/tui.rs:554-560`（内容比对 `.any`）、`:553`（注释「内容比对足够」）、`:562-570`（按内容删首个匹配）。
- 证据：同内容消息跨内核 drain 边界并存时，已消费镜像被转正、未消费镜像被丢弃；2 条重复时模型可见序列观察等价，3 条以上且后续回合再有边界时静默少投递一条（推演：UI `[A1,A2,A3]`、T1 边界消费 A1、T2 边界消费 A3 副本 → 模型可见 2 条而用户提交 3 条）。
- 最小修复（可选，不阻塞）：注释降格为「内容比对在无重复内容时精确；重复内容跨边界为已知边界情形」，或在 `injection_queue_contains` 改为「队首起按序比对 + 计数对账」。实际触发需精确同内容 + 恰跨边界，影响限于重复消息计数。

**P3-2 — 文档措辞两处与事实有微小出入（报告性）**
- `red-record.md` 标题行「共四条」与列表五项字面矛盾（实为红阶段四条 + 返工补一条）；red-record 第 5 条与 tasks 1.1 的「工具错误落盘」描述与夹具实际机制（工具成功值落盘后轮后打断判定收尾，`agent.rs:431-434`）不符。两处均不影响被测行为与勾稽结论，最小修复为各改一词。

---

### 结论

F1 主项的改判正确且与规格 delta 一致，重复内容边界情形不构成阻塞；F2–F5 全部落实且证据充分。给定验证证据（dilu-core 139 passed / dilu 50 passed / clippy -D warnings 0 error / fmt 绿 / `openspec validate --strict` 通过）按任务约定采信。

**Merge verdict：MERGE（可归档）** — 两条 P3 可在归档时顺手改措辞或记为已知事项，均不要求返工。tasks.md 4.4 复验通过，可执行归档与 ROADMAP M1「合适时机插入」勾稽回写。

（未核验项：未实际运行 `cargo test` / `clippy` / `openspec validate`，采信任务给定全绿证据；未审查本 change 范围外的既有代码质量；未重跑上一轮已核对通过的 runtime 接线与集成测试。）

---
Ponytail 备注：跳过了实际跑测试（只读约束，采信给定全绿证据）与 change 范围外代码审查；风险仅两条 P3 边界情形，均不阻塞归档。