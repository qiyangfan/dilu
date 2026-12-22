# Tasks

## 1. 测试先行（红）

- [x] 1.1 `crates/dilu-core/src/agent.rs` 测试：回合开始前打断（不发请求不执行工具、通知入会话）；工具执行间隙打断（第一个工具执行后触发，第二个补 `Interrupted` 错误结果、probe 不执行）。红证据：`error[E0433]: cannot find type InterruptFlag`、`error[E0599]: no method named with_interrupt_flag`。

## 2. core 实现

- [x] 2.1 `InterruptFlag`（`Arc<AtomicBool>` 包装，`new`/`trigger`/`is_triggered`）+ `AgentLoop::with_interrupt_flag`；`respond` 在回合开始、模型请求前与每工具执行前检查；打断时剩余调用补类型化错误结果 + 追加打断通知 assistant 消息，返回 `Ok`。
- [x] 2.2 `cargo test -p dilu-core --locked` 全绿（56 passed）+ clippy -D warnings + fmt。

## 3. app 接线

- [x] 3.1 RuntimeBackend：每回合新建中断标志，respond 结束清空，`interrupt_handle()` 经 ConversationBackend trait 默认方法暴露（返回 None 即不支持，mock 不破坏）。测试：回合开始前无句柄 + 标志触发语义。
- [x] 3.2 TUI：忙时提交入队（VecDeque，Queued 黄色标签，状态显示排队数），回合结束按序投递；Ctrl+I busy 时触发打断、不忙无操作；会话错误清空排队。测试先行红：`queues_prompt_while_busy_and_delivers_after_turn_finishes` 初版断言失败（busy 时仍拒绝、finish 无返回值），实现后转绿；另含顺序保持、打断按键、会话错误清队、delayed 续投四个测试。
- [x] 3.3 `cargo test -p dilu --locked`（34 passed）+ clippy -D warnings + fmt 全绿。

## 4. 验证与收尾

- [x] 4.1 `openspec validate steering-minimal --strict` 通过；workspace 全量测试 131 passed / 0 failed。
- [x] 4.2 归档 change、ROADMAP 勾稽「运行控制面最简形态」（归档随首个闭环提交一并处理）。
