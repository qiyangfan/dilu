# 红记录：prompt-injection-points 测试先行

日期：2026-12-23
change：prompt-injection-points（M1「合适时机插入」）

先写五条注入测试（design D5），再实现。红证据如下：

```
error[E0561]: mismatched types / unresolved field `pending_injections`
error[E0599]: no method named `with_pending_injection` found for struct `AgentLoop`
```

测试列表（crates/dilu-core/src/agent.rs tests 模块；红阶段四条，第 5 条返工补）：
1. `queued_prompt_is_injected_at_tool_boundary`：多轮工具回合，第一轮工具落盘后
   注入消息出现在第二轮请求尾部，`[queued] ` 前缀，journal 为一条 user 记录。
2. `multiple_queued_prompts_inject_fifo_in_one_record`：两条注入一次边界一条记录。
3. `turns_without_injections_keep_requests_unchanged`：无注入时请求不含注入前缀；
   None 短路（构造时不挂句柄）由本条兼盖。
4. `interrupted_turn_leaves_queued_prompts_queued`：回合开始前打断，注入不被消费、留在队列。
5. `interrupt_during_tool_round_leaves_queued_prompts_queued`：工具轮进行中打断
   （评审 F4 补），轮后打断判定直接收尾，注入不被消费、无第二轮模型请求。

（勘误：初稿列了五条，其中 `loop_without_injection_handle_behaves_unchanged`
未单独成测，None 短路并入第 3 条构造路径——如实更正。）

初跑 `cargo test -p dilu-core --locked agent::tests` 编译失败（红），
实现 `with_pending_injection` + 边界 drain 后转绿。
