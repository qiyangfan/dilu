# btw-side-channel 设计

## D1 执行形态：受限 AgentLoop + MemoryJournal，零工具

复用 subagent-delegate D0 的成熟模式：`AgentLoop::new(...)` + `MemoryJournal` 即弃，
差异点：**不注册任何工具面**——btw 是问答不是任务执行，`tools: Vec::new()`，
模型只见问答上下文。上限用默认 16 但零工具下模型无法发 tool_calls，
预算熔断天然不触发（省一个参数；若模型幻觉发 tool_calls，工具查找失败按既有
safe-tool-error 路径返回错误文本，不计危险）。

上下文 = 主对话活跃分支 `load_messages()` 快照（system/user/assistant/tool 全量）
+ 一条追加的 user 消息（问题）。快照含 overlay 视图后的消息（`load_context` +
`apply_summary_overlays` 同口径）——btw 看到的就是主对话模型当前看到的视图。

**实现修订**（评审 P2-2 勾稽）：零工具下一问一答无工具轮，受限 AgentLoop 相对
单次 `provider.complete(tools: Vec::new())` 只多出「幻觉 tool_calls 错误恢复轮」
（M1 收益趋零），实现取后者；影响：幻觉 tool_calls 时空文本会落盘展示
（外观问题，P3-3 记录）。

**被否决的备选**：
- 用 `fork_from` 开真分支跑 btw——btw 问答会变成活跃分支消息，主对话被切换，
  违反「不进主对话」；且 fork 是破坏活跃路径的操作，插问不该有这种副作用。否决。
- 只带 system + 最近 N 条——截断策略引入「btw 看到多少」的第二个口径；
  M1 全量快照最简单且与主对话视图一致。上下文过长随 M2 压缩管道自然解决。否决。

## D2 存储面：agent.btw kind 两条记录（问/答）

`{"question": ...}` / `{"answer": ...}`，parent 接记录时的活跃 tip（btw 处理时点），
append-only，**不产生 agent.message** → `load_messages` / `activate_branch` /
`export_text` 天然不含（三者都只消费 MESSAGE_KIND / overlay kind）。
Article 4 合规：落盘即原始记录，永不删，树内可审计（跟着分支走）。

reopen 语义：未知 kind 跳过（既有行为），btw 记录不影响活跃分支还原。

**被否决的备选**：btw 不落盘（纯内存）——违反 Article 4 精神（会话原始记录应完整），
且「带回主对话」跨回合后需要答案文本还在；落盘零成本。否决。
（注：answer 记录在 btw 动作完成时落盘；若 btw 执行中进程崩溃，question 记录已落、
answer 缺失——树内可见「问了没答」，属诚实记录，不补写。）

## D3 「带回主对话」：显式动作 + 既有注入通道

`bring_back_btw()`：取**最近一条** btw 问/答对，格式化
`[btw] {question}\n[btw answer] {answer}`，经 `pending_injections` 队尾 push
（复用 prompt-injection-points 全部语义：工具边界注入、打断不消费、TUI 对账去重——
TUI 侧不需要新去重，因为 bring-back 不走 UI queued 镜像，只进注入队列）。
不维护「已带回」标记：重复带回同一条是用户显式重复动作，幂等无害
（同文本再注入一次）；重开后 bring-back 面从文件重建，最近一条口径不变。
（评审 P2-1 定稿：初稿写「未带回标记」未实现且 spec 未要求，按实际语义回写；
「逐条标记回带」属功能增强，需要时另立 change。）

**被否决的备选**：直接 append 到主 journal（绕过注入）——主回合运行中写主 journal
会与 AgentLoop 的 append 并发竞争（journal 非并发安全）；注入通道是唯一线程安全的
主对话入口。否决。

## D4 TUI 键位与状态面

- `Ctrl+B`：把输入框当前内容作为 btw 问题发出（输入框清空）；**busy 时也可用**
  （这是 btw 与普通消息的核心差异）；输入为空则状态栏提示。transcript 显示
  `[btw]` 行（User/Btw 角色）与答案行。
- `Ctrl+G`：带回最近一条 btw 问答（busy 时也可用——注入通道天然支持）；
  无 btw 问答时状态栏提示。
- BtwRole 显示：问题行复用 Queued 黄色（同为「用户输入的旁路形态」），答案行
  用 Assistant 青色 + `[btw]` 前缀区分。
- worker 排队：`BackendCommand::AskBtw(String)` / `BackendCommand::BringBackBtw`
  与既有命令同通道串行处理；busy 主回合期间 btw 命令在通道里等待，
  主回合结束后处理（响应 turn:false 只推 notice，不影响 finish 状态机）。

**被否决的备选**：独立第二 worker 线程跑 btw——provider HTTP 客户端与 registry
按 `&self` 共享虽可行，但 RuntimeBackend 的 `&mut journal` 面无法共享，
双 worker 需要拆后端锁，M1 不值得。否决。

## D5 测试先行面

红先绿后（dilu 集成测试 + tui 单元测试）：
1. `btw_answer_does_not_enter_main_conversation`：mock 主回合 + btw 问答后，
   主对话下一轮请求消息不含 btw 内容；journal 无 btw 的 agent.message 记录。
2. `btw_exchange_persists_as_btw_records`：问/答两条 agent.btw 记录落盘，
   reopen 后文件仍含（Article 4），活跃分支消息不含。
3. `bring_back_btw_injects_into_main_conversation`：bring-back 后注入队列含
   格式化文本，主回合工具边界注入（复用 prompt-injection 既有集成测试模式）。
4. `btw_reuse_after_reopen_allows_repeat`：重开后 bring-back 面重建、
   全部视为未带回、可再次注入（D3 显式动作语义）。
5. `tui_ctrl_b_submits_btw_while_busy`：busy 状态下 Ctrl+B 发出 AskBtw 命令、
   输入框清空、空输入被拒。
6. `tui_ctrl_g_brings_back_latest_btw`：Ctrl+G 发出 BringBackBtw 命令；
   后端动作响应只推 notice 不进 finish（复用 fork/export 断言模式）。

已知覆盖缺口（评审 P3-4 记录，低风险不拦）：overlay 快照视图一致性由
`apply_summary_overlays` 既有测试兜底，btw 端到端未单独断言；busy 下命令
等主回合结束由单 worker 通道结构保证，无端到端断言。
