## Review — openspec change `trace-subscriber` 独立只读评审

评审口径：读码 + 文档勾稽，未运行 `make check` / `cargo test`（只读约束），测试数字仅核对记录与代码存在性的一致性。

### 结论

**Merge verdict: BLOCK** — 1 条 P1（spec 场景在生产路径不成立）+ 3 条 P2 + 3 条 P3。四条红线面（无外发路径、无 payload 复制、写入期 fail-open、默认关闭零行为）读码确认成立；P1 是 emit 路径缺口，修复面很小。

### 确认正确的要点

1. **无外发路径红线成立**：trace.rs 全模块只依赖 std::fs / serde_json / cap_std，无任何网络代码；`parse_trace_config` 对 `export` 值域锁死——缺省/Null/"none" 合法，其余任何值（含 "otlp"）→ `TraceConfigError::InvalidFormat`，错误文案含 "trace stays disabled"（crates/dilu-core/src/trace.rs:66-92）；export 字段解析后无任何消费点（纯值域闸）。测试 `config_defaults_and_rejections` 覆盖 otlp/非法 JSON/enabled 类型错/顶层数组/"none" 合法（trace.rs:245-292）。
2. **无 payload 复制成立**：span 字段仅 ts/event/attempt/turn + 可选 tool/tool_input_digest/duration_ms（trace.rs:132-162）；digest 截 16 hex（`DIGEST_PREFIX_LEN: usize = 16`，trace.rs:18、:153-155）；`LifecycleEvent` 本身不携带原文（crates/dilu-core/src/events.rs:40-70），agent 只把 `digest_prefix` 结果放进事件（crates/dilu-core/src/agent.rs:361）。测试断言 digest 恰 16 位、全文不含 64 位全串（trace.rs:313-333）。
3. **写入期 fail-open 成立**：`on_event` 锁毒化取 `poisoned.into_inner()` 继续丢条不传播（trace.rs:168-172）；写失败丢条计数 + 关 sink 防刷屏（trace.rs:178-185）；无 `?`、无 panic 面，测试 `write_failure_is_fail_open`（trace.rs:339-358）。与会话 JSONL fail closed 的区分两侧代码都成立：`SessionStore.poisoned` + `persist_append` 写失败毒化（crates/dilu-session/src/lib.rs:95、:119-122、:134-137、:217-235），design D4 口径一致。
4. **默认关闭零行为成立（读码确认）**：无配置 → `TraceConfig{enabled:false}`（trace.rs:97-101）；disabled/损坏/IO 错 → runtime 降级 `trace: None` 不拒启（crates/dilu/src/runtime.rs:211-224）；`needs_bus = !self.hooks.is_empty() || self.trace.is_some()`，两者皆无不建总线、不落文件（runtime.rs:291-308）。
5. **纯观测、无双通道重复成立**：`TraceSubscriber` 只实现 `EventSubscriber`（trace.rs:164、:193），未实现 `VetoSubscriber`；runtime 只走 `bus.subscribe` 观测通道（runtime.rs:303）；veto 通道与观测通道分离（events.rs:108-109、:117-124、:132-146）。双通道挂载的只有 HookSubscriber，其 `on_event` 对 PreToolUse 早返回防重复（crates/dilu-core/src/hooks.rs:338-343）。
6. Drop flush 尽力而为（trace.rs:199-208）；`Arc<TraceSubscriber>` 转发实现（trace.rs:193-196）；turn 由 SessionStart 推进、同回合同值有测试（trace.rs:299-312、:326）。
7. ROADMAP M1 条目（docs/ROADMAP.md:68-70）中 provider/MCP span 的缺口属 proposal/design D6 已声明分期，非遗漏。

### 问题清单

#### P1-1 PreToolUse span 在生产路径永远不产生 —— spec 两个 Scenario 不成立

- 证据：agent.rs:359-363 构造 pre_event 后只调用 `self.event_bus.pre_tool_use_veto(&pre_event)`；`EventBus::pre_tool_use_veto` 只遍历 vetoers（events.rs:132-139），从不 `emit`；`emit` 只遍历 subscribers（events.rs:142-146），而 TraceSubscriber 挂在 subscribers（runtime.rs:303）。全仓确认生产代码中 `pre_tool_use` 构造点仅 agent.rs:359 一处。
- 影响：spec「开启后逐事件落 JSONL」Requirement 下「工具调用落两条 span」与「输入只落摘要」两个 Scenario 同时不成立——生产 trace 文件只有 session_start + post_tool_use 行，且 post_tool_use 事件构造无 digest 字段（events.rs:60-58），`tool_input_digest` 永不出现；关联粒度劣化为 turn+tool+ts。
- 根因：proposal.md Impact 明言「agent.rs 不改（SessionStart 已发射；emit 点复用）」——但 PreToolUse 只有 veto 判定点、没有 emit 点可复用，提案假设错误，design.md D2/D5 沿用未核对。tasks.md 1.3 的测试直接 `subscriber.on_event(&LifecycleEvent::pre_tool_use(...))` 注入（trace.rs:302-305），绕过真实 emit 路径，故测试绿而生产不成立。
- 最小修复：agent.rs 增加一行 `self.event_bus.emit(&pre_event)`。建议放 veto 判定之前——被 deny 的调用也留 pre span（无 post 行即可诊断），且 HookSubscriber 观测通道对 PreToolUse 早返回（hooks.rs:340-343）不会重复执行 hook；若只记获批调用则放 veto 之后，二选一需在 design D5 补一句语义。同时补一个走真实路径的集成测试（AgentLoop + trace 跑一次工具回合断言两行）。

#### P2-1 `TraceSubscriber::open` 失败拒绝整个会话启动，与 trace.rs 自身注释矛盾

- 证据：runtime.rs:219-220 `.map_err(RuntimeError::Workspace)?`——trace 开启且 .dilu/ 不可写时 build() 直接 Err，会话起不来。而 trace.rs:119 注释明写「打开失败返回 Err（装配期失败 = 不启用 trace）」，runtime 却把 Err 上抛成拒启。spec「trace 写入 fail-open」字面只约束写入期，不构成 spec 违反，但「可选诊断功能导致会话无法启动」违背诊断口径（对比：配置损坏走 `Ok(_) | Err(_) => None` 降级，runtime.rs:223）。
- 最小修复：open 失败同样降级 `None`，与注释对齐；design D5 补 open 失败语义。附注：`.dilu/trace.json` 可读的前提是 .dilu/ 已存在（trace.rs:54），「目录不存在」仅剩 TOCTOU 窗口，不是独立问题。

#### P2-2 文件名用进程 pid，不是 spec/proposal/design 统一声称的「会话短 id」

- 证据：runtime.rs:217-218 `std::process::id()`；spec.md 写 `.dilu/trace-<会话短id>.jsonl`、proposal.md 写「trace-<session短id>」、design D2「文件名内嵌会话短 id」，而 tasks.md 2.1 自己又写成「trace-<pid>.jsonl」——文档间术语打架。
- 影响：pid ≠ 会话标识；同 pid 重启 append 混写两次会话 span，turn 归零重计（trace.rs:134-136）后同文件出现 1,1,2,2… 交错，「文件名内嵌会话短 id」的关联承诺不成立；且项目尚无「会话短 id」实体。
- 最小修复：二选一收敛口径——(a) 实现会话短 id（如 journal 首记录 id 前 8 位）并同步四处文档；(b) 改口径为 trace-<pid>，spec/proposal/design 全部改写并写明同 pid 重启混写语义。当前 spec 与实现不一致，必须收敛。

#### P2-3 tasks.md 2.1 勾稽不实：声称的「无配置零行为集成测试」不存在

- 证据：tasks.md 2.1 标 [x] 并写「无配置零行为集成测试」；runtime.rs 测试区 8 处 backend 构造全部 `trace: None`（:1095、:1219、:1268、:1320、:1368、:1414、:1512、:1585），无任何 trace 装配路径测试。dilu-core 的 `config_defaults_and_rejections` 只测配置解析返回值，不测 runtime 行为。
- 最小修复：补两个 runtime 级测试（无配置 → 无文件、行为不变；enabled → 文件创建、span 落行），tasks 2.1 描述改为实际交付内容；可并入 P1-1 的集成测试。

#### P3（报告注记）

1. `.dilu/trace-*.jsonl` 未进 .gitignore（.gitignore 全文无该条目）——本机诊断产物有误提交开源仓的风险（内容仅摘要，故 P3），建议本 change 顺手加一行。
2. tasks.md.tmp 为 0 字节残留，归档（tasks 2.4）前清理。
3. trace 文件权限靠 umask（trace.rs:120-124 未设 0600）；.dilu 私有目录语义目前是约定（对比 runtime.rs:94-98 仅用于 ~/.local）。span 只含摘要、敏感面低，非必须。另 red-record/tasks 2.2 的测试数字（4 passed / 228 passed）未复跑，仅核对记录一致性。

### Merge verdict

**BLOCK** —— P1-1 使 spec「开启后逐事件落 JSONL」的两个 Scenario 在生产路径不成立；修复为 agent.rs 一行 emit + 一个真实路径测试，修完并收敛 P2-2 口径后可转 OK。

---
未跑 `make check`/`cargo test`，测试数字取自 red-record.md/tasks.md 记录未复验；P2-1 的「open 失败拒启」若产品上接受「开 trace 就要求 .dilu 可写」，可降级为文档对齐项。