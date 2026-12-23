# Tasks: trace-subscriber

## 1. dilu-core TraceSubscriber + 配置面

- [x] 1.1 红：`trace` 模块不存在，引用编译失败（红记录留档）。
      （red-record.md：lib.rs 加 `pub mod trace;` 前引用编译失败 E0432。）
- [x] 1.2 `TraceConfig` 解析：无文件 = 关闭、`enabled: true` = 开启、
      `export` 非 `"none"` = 损坏拒启用（fail closed 只对 trace 本身）、非法 JSON 同上。
      （config_defaults_and_rejections：7 例含 export 越界、enabled 类型错、顶层数组。）
- [x] 1.3 `TraceSubscriber`：逐事件一行 JSONL（ts/event/attempt/tool/
      tool_input_digest 16hex/duration_ms/turn），无 payload 原文；
      先红（断言 span 字段与摘要长度）后绿。
      （spans_written_per_event_without_payload：3 行、digest 16hex 且 ≠64 位全串、
      duration_ms/turn 字段断言。）
- [x] 1.4 fail-open：写失败丢条计数不阻断；Drop flush。
      （write_failure_is_fail_open：sink 关闭后丢 2 条计数 = 2，on_event 不 panic。）
- [x] 1.5 digest 截断与 turn 计数守护测试。
      （并入 1.3 断言：digest 16 位、全文不含 64 位全串；reopen_appends_without_truncation
      验 append 语义。）

## 2. runtime 装配 + workspace 验证

- [x] 2.1 dilu runtime 装配：读配置、enabled 才挂订阅者、文件名带进程 pid；
      runtime 级装配集成测试随 2.5 评审返工补齐（原勾稽不实，评审 P2-3 指出）。
      （runtime.rs build()：load_trace_config → enabled 才 open .dilu/trace-<pid>.jsonl
      并挂进 respond() 总线（hooks 非空或 trace 启用才建 bus）；损坏配置降级不启用
      （诊断口径不阻断启动，与 hooks fail closed 拒启形成对比——hooks 可执行有注入面，
      trace 纯观测无）；`impl EventSubscriber for Arc<TraceSubscriber>` 解 'static
      共享；`cargo test -p dilu --locked` 43 测试全绿。）
- [x] 2.2 workspace 全量测试 + clippy + fmt + `openspec validate --strict`。
      （workspace 228 passed / 0 failed；clippy -D warnings 绿；fmt 绿；strict 绿。）
- [ ] 2.3 独立评审（无外发路径 + 无 payload 复制 + fail-open 边界）。
- [x] 2.5 评审返工：P1-1 pre span 生产路径 emit + 真实链路集成测试；P2-1 open 失败降级；
      P2-2 文件名口径收敛 trace-<pid>；P2-3 补 runtime 级装配测试（无配置无文件 / enabled 落行）；
      P3-1 .gitignore trace 产物。
      （agent.rs emit 先于 veto——被 deny 的调用也留 pre span，HookSubscriber 观测通道对
      PreToolUse 早返回不重复执行；open 失败 ok() 降级不拒启；文档统一 trace-<pid> 并写明
      同 pid 重启 append 混写语义（spec 加 Same-pid restart Scenario）；runtime 级集成测试
      trace_disabled_by_default_and_enabled_runs_spans_through_real_turn 走真实 AgentLoop
      回合断言 session_start/pre_tool_use/post_tool_use 三类 span + 无 payload 原文；
      .gitignore 加 .dilu/trace-*.jsonl；dilu 44 测试绿，workspace clippy/fmt 绿。）
- [x] 2.4 归档本 change，ROADMAP M1 trace 条目勾稽回写。（2026-12-23 归档 + spec 同步 openspec/specs/trace-subscriber；ROADMAP 已勾）
