## Review — openspec change `btw-side-channel`（只读评审）

**说明**：本会话无写入工具，评审产物如下全文，由运行时落盘到 `openspec/changes/btw-side-channel/review-output.md`。测试证据（dilu 56 passed / dilu-core 139 passed / clippy / fmt / openspec validate --strict）按任务声明采信，未复跑。

### 逐条核验

**1. btw 不进主对话 — 通过**
- `crates/dilu/src/runtime.rs:401-442`：`ask_btw` 只在本地 `view`（`load_context` 快照 + `apply_summary_overlays` + 追加 user 问题）上直接调 `provider.complete`，全程不触主 journal 消息面；唯一的落盘是 `append_btw_exchange`（`agent.btw` kind，runtime.rs:26）。
- 测试 `btw_answer_does_not_enter_main_conversation`（runtime.rs:2527-2600）：捕获序 [0][2] 两轮主回合请求均不含 "side question"/"btw side answer"；captured[2] 最后一条 user 仍是 "second main question"（消息序列不受影响）；重开 journal `load_messages` 无 btw 内容。
- btw 请求本身含问题属合法（captured[1]，测试注释已声明不在断言面）。

**2. Article 4 落盘 — 通过**
- `append_btw_exchange`（runtime.rs:692-709）：问/答两条 `SessionRecord`，kind=BTW_KIND，parent 接 `last_record_id`，经 `store.append` 追加，无删除路径。
- `open`（runtime.rs:548-576）与 `activate_branch`（runtime.rs:614-646）只消费 `MESSAGE_KIND` / `SUMMARY_OVERLAY_KIND` / `SUMMARY_OVERLAY_REMOVE_KIND`，`agent.btw` 天然跳过——重开后活跃分支还原不受影响；`btw_exchange_persists_as_btw_records`（runtime.rs:2602-2641）断言文件含 2 条 `"agent.btw"` 行、重开消息面无 btw。
- 附带确认：btw 记录插入父链后，后续主对话 append 接在 btw answer 记录之下，`read_path` 祖先链含非消息节点但视图过滤正确，无还原问题（测试已覆盖）。

**3. 带回经注入通道 — 通过**
- `bring_back_btw`（runtime.rs:445-462）：取 `btw_exchanges().last()` → `format!("[btw] {q}\n[btw answer] {a}")` → `pending_injections` 队尾 `push_back`，无任何直写主 journal 的路径。
- `bring_back_btw_injects_into_main_conversation`（runtime.rs:2644-2711）：队列文本含 `[btw]` 标记；下一主回合工具边界注入，且断言带注入通道统一前缀 `[queued] `（runtime.rs:2705-2709）——复用 prompt-injection 全部语义（打断不消费语义沿用既有实现，未改动）。

**4. busy 可用与 worker 排队 — 通过**
- Ctrl+B（tui.rs:313-328）只拦 `backend_available`/`exit_requested`/空输入，无 busy 拦截；Ctrl+G（tui.rs:330-339）同。busy 时命令进 mpsc 通道，单 worker 串行，主回合 `respond` 期间命令等待，回合结束才处理。
- worker 两分支（tui.rs:186-220）均 `turn: false`；`drain_one_response`（tui.rs:253-265）`!turn` 时只推 notice 提前返回，不进 `finish`、不动 busy——finish 状态机不受影响。测试 `ctrl_b_submits_btw_while_busy`（tui.rs:1211）、`ctrl_g_brings_back_latest_btw_as_notice`（tui.rs:1251，busy 保持 + 仅 System notice 行）。

**5. trait 默认方法向后兼容 — 通过**
- `ConversationBackend::ask_btw`/`bring_back_btw` 默认返回 `Err("btw is not supported by this backend.")`（tui.rs:66-74）；worker Err 路径构造 `(Err(BackendError::Failed), Some(text))` 且 `session_error: backend.is_session_error()`（默认 false，tui.rs:30-32），`drain_one_response` 中 `!turn && !session_error` 仅上屏 notice 后返回——不 panic、不禁用后端（tui.rs:258-263 的禁用分支仅在 session_error=true 时走）。

**6. ask_btw 的 session_error 面 — 通过（含一处 P3）**
- runtime.rs:433-442：`append_btw_exchange` 失败 → `session_error = StorePoisoned || journal_poisoned()`，毒化时返回 `SESSION_ERROR_TEXT`；成功路径不动 `session_error`。符合要求。
- P3 见下。

**7. design.md 与实现一致性 — 偏离成立，需回写（P2-2）**
- tasks.md 2.2 已记录简化理由：一问一答零工具轮，组装 AgentLoop 是多余机制。评估：**简化成立**——零工具下 AgentLoop 相对单次 `provider.complete` 只多出「模型幻觉发 tool_calls 时的错误恢复轮」，M1 场景收益趋零；代价是幻觉 tool_calls 时 `response.text` 可能为空并被落盘展示（P3-3，外观问题）。
- 但 proposal.md（「在独立内存 journal 中跑一轮受限 AgentLoop」「带回后该条标记已带回，不可重复带回」）与 design.md D1/D3/D4 仍描述旧行为，仅 tasks.md 记录了偏离——文档勾稽缺口，见 P2。

**8. red-record 与 tasks 勾稽 — 通过**
- red-record.md 错误（E0599 `ask_btw`/`bring_back_btw` + E0425 `drain_backend_results_test_hook`）与 tasks 1.1 描述一致；「runtime 4 条 + tui 2 条」与代码吻合（runtime.rs:2527/2602/2644/2713，tui.rs:1211/1251）；ScriptProvider 提升模块级供 `btw_fixture`（runtime.rs:2469-2524）复用，与 red-record 附注一致。tasks 4.2/4.3 未勾（本评审即 4.2），诚实。

### 问题列表

**P1**：无。

**P2-1｜带回标记未实现，proposal「不可重复带回」语义落空**
- 位置：`crates/dilu/src/runtime.rs:445-462` vs `openspec/changes/btw-side-channel/design.md` D3/D4、`proposal.md` What Changes。
- 证据：全仓 grep `brought_back|BtwExchange` 零命中；`bring_back_btw` 恒取 `last()`，无「已带回」标记。design D3 写明内存面加 `brought_back: bool`、D4 写明「带回最近一条**未标记**的问答；无未带回时状态栏提示」、proposal 写明「带回后标记已带回，不可重复带回」——实现是「永远最近一条，同会话可无限重复带回」，旧一条在有更新一条时永远无法经 Ctrl+G 带回。
- 最小修复（二选一）：① 后端加一个 `last_brought_back: Option<usize>` 内存索引，`btw_exchanges()` 结果里取「最后一个未带回下标」，约 5 行；② 不改代码，把 design.md D3/D4 与 proposal.md 对应句回写为实际语义（「恒取最近一条；重复带回=用户显式重复动作，幂等无害」，与 D3 重开段口径合并）。评审倾向 ②（改动最小，spec 文件未要求标记，不构成违约；① 属功能增强可另立）。

**P2-2｜proposal/design 的「AgentLoop」表述与实现偏离未回写**
- 位置：`proposal.md` What Changes、`design.md` D1 vs `crates/dilu/src/runtime.rs:424-431`（单次 `provider.complete(tools: Vec::new())`）。
- 证据：偏离理由目前只在 tasks.md 2.2 一行括注；proposal/design 正文仍写「跑一轮受限 AgentLoop」。按 openspec 纪律，design 是决策记录，应自洽。
- 最小修复：design.md D1 加一行「实现修订：零工具退化为单次 provider 调用，理由与影响见 tasks 2.2」；proposal 同步一词。偏离本身评估为成立（见核验 7），不需改代码。

**P3-1｜ask_btw 快照/overlay 失败返回 SESSION_ERROR_TEXT 但不置 session_error**
- 位置：`crates/dilu/src/runtime.rs:404-411`。`load_context` 实际不可失败（runtime.rs:786-798 纯 clone），`apply_summary_overlays` 失败属罕见脏数据；此时用户看到「Session error」措辞的 notice 但后端不禁用，措辞与状态面不一致。最小修复：该分支同样 `session_error = self.journal_poisoned()` 或改返回普通错误文本。

**P3-2｜btw_exchanges 不分分支**
- 位置：`crates/dilu/src/runtime.rs:712-728`。`read_all` 文件序跨分支：被 fork 弃用分支上的 btw 仍可带回。spec 写的是「最近一条 btw 问答」无分支限定，实现不违约；记录为已知语义边界（D3 重开段已默认跨重开全量可带回，同口径）。

**P3-3｜幻觉 tool_calls → 空答案落盘展示**
- D1 简化的直接后果：provider 返回 tool_calls 且 text 为空时，空字符串作为 answer 落盘并上屏 `[btw answer] `。外观问题，M2 压缩管道/后续 change 可加空答案提示。

**P3-4｜两处测试覆盖缺口**
- spec 场景「btw 看到主对话当前视图」（overlay 应用后快照）无测试，D5 六条清单也未含；busy 下「命令等主回合结束才处理」仅由单 worker 通道结构保证，无端到端断言。均为低风险（实现路径简单且复用既有机制），记录即可。

### Merge verdict

**MERGE**（OK with notes）：六项核心语义（旁路隔离、Article 4 落盘、注入通道带回、busy 排队、trait 默认兼容、session_error 面）全部有代码与测试实证，无阻塞项。建议归档前完成 P2-1/P2-2 的文档回写（若选 P2-1 方案 ② 则两处都是纯文档改动，不触代码），P3 项记录不拦。

---
Ponytail 附注：本次跳过——未复跑测试/clippy（采信任务给定的绿证据），未逐行审 runtime.rs 大 diff 中与 btw 无关的既有段落；风险：若测试证据与实际不符，结论需重验。