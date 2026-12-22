# Design: steering-minimal

## 决策

### 1. 打断信号怎么传：`Arc<AtomicBool>` 轮询，不搞通道

- 选择：AgentLoop 持有 `Option<Arc<AtomicBool>>`；`respond` 循环里在两个自然边界
  （发起模型请求前、执行每个工具调用前）检查 `load(Ordering::Relaxed)`。
- 备选（否决）：mpsc 通道 + select——模型请求是阻塞同步调用（ureq），没有事件循环
  可 select；引入 async 或 watchdog 线程只是为了「更优雅」，成本不成比例。
- 影响面：打断延迟上限 = 一次工具调用自身时长。bash 长命令已有超时转后台，所以
  最坏情况是短命令执行完 + 下一边界检查，秒级内。
- 纠正路径：若端到端实测打断延迟不可接受，升级为工具调用间 watchdog 强杀（记 ADR）。

### 2. 打断后的会话完整性：补齐工具错误结果 + 打断通知消息

- 已有 assistant 消息带 N 个 tool_call，只执行了 K < N 个：给剩余 N-K 个调用补
  `{"error": "Interrupted by user; this call was not run."}` 类型化工具结果入 journal
  （协议要求 tool_call 必须有配对 tool 结果，否则下次请求会被厂商拒绝）。
- 再追加一条 assistant 打断通知（"The turn was interrupted by the user."），回合以
  `Ok` 结束——打断不是错误，是正常收尾的一种，TUI 显示为普通消息。
- 打断事实通过这两类消息自然进入原始记录，journal 仍 append-only。

### 3. TUI 排队：AppState 里一个 VecDeque，不引入新线程

- 忙时 submit 不再拒绝，改为 push 到 `queued: VecDeque<String>` 并原样显示
  「(queued)」标记；`finish` 时取队首继续发。顺序天然保持。
- Ctrl+I：busy 时向中断句柄发信号并置状态「Interrupting...」；不忙时无操作。

### 4. ConversationBackend trait 增量

- 新增 `fn interrupt_handle(&self) -> Option<InterruptHandle>`（默认 None，mock 不受影响）
- `interrupt` 语义放 handle 里（Arc<AtomicBool> 包装），RuntimeBackend 每回合换新标志，
  避免上一回合残留信号误伤下一回合。

## 测试先行

- 红：`agent::tests::interrupt_stops_pending_tool_calls_and_records_the_fact`
  引用 `with_interrupt_flag` / `InterruptFlag` 编译失败即红。
- 绿路径见 tasks.md。

## 风险

- ureq 模型请求无法中途打断（阻塞读）：接受——请求级超时已有（http 层），最坏等一次
  请求超时。记入须知项。
