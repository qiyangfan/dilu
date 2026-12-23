# 设计：审计决策事件流

## D1 — 审计是事件总线的第三个订阅者，不新建第二套机制

ADR-0016 第 9 条已裁决观测三口径同源：会话 JSONL、审计、trace 都消费同一条
事件总线。本 change 只加订阅者 + 补 emit 点，不动总线分发机制。

- 被否决备选：独立审计模块直接埋点（第二套写入路径，与 trace 双轨漂移，
  违背「同一拦截点不出现并行机制」）。
- 翻转条件：若审计需要 trace 不需要的高频事件（如逐连接网络裁决），可在
  总线上加专用 EventKind，仍走同一条分发。
- 隐含消费面（评审 P2 备忘）：本 change 新增的 EventKind（决策/后台生命周期/
  provider 完成）会自动成为未来任何 hooks 订阅器的可订阅目标；事件载荷只含
  digest 与元数据，不含原文，无安全红线，无需拦截机制。

## D2 — 「永远在线」的实现：无配置即启用，enabled 不可关

trace 默认关闭（诊断口径可关）；审计相反——无 `.dilu/audit.json` 即启用。
提供 `{"enabled": false}` 关闭审计等于给攻击者留「改一行配置抹掉审计」的
通道（与 project-trust D3 同理：能改项目文件的人不能顺手续掉审计）。
`export` 字段值域锁死 `"none"`，与 trace 一致，防遥测外发面。

- 被否决备选：提供关闭开关（安全口径不可关是 ROADMAP 明文；企业场景审计
  关闭即合规失败）。「用户明确要求关闭」场景：直接删订阅者挂载是代码级
  改动，不提供配置通道。
- 翻转条件：无——这是宪法 Article 2 安全面语义，除非宪法修订。

## D3 — 决策事件在 run_authorized 内发射，来源字段区分判定层

授权判定集中在 `ToolContext::run_authorized` / `read_authorized`（tools.rs:378-387），
是唯一拦截点。决策事件在此发射：`decision` ∈ allowed / denied / indeterminate，
`source` 区分 `application_tier`（档位判定）与 `hook_veto`（PreToolUse 否决，
在 agent.rs 发射，VetoSubscriber 判定后补一条 denied 事件）。

ToolContext 需要持有事件总线：`ToolContextBuilder::with_event_bus` 注入，
缺省 None（测试构造不受影响；None 时不发射——但生产组装段必挂）。

- 命令/路径原文不进事件：一律只落 SHA-256 前 16 hex digest + 动作类型
  （工作区内路径也只落摘要——评审 P2 后收紧：相对路径仍可能含敏感目录名，
  且 SIEM 对账可用「摘要 + 决策 + 时间」完成，不必携原文；与 trace 同为
  digest-only，消除两套口径）。

## D4 — 后台任务事件：经注入回调发射，表不反向依赖总线

BackgroundTaskTable 在 dilu-core，EventBus 也在 dilu-core，但表被 clone 进
多个 ToolContext，直接持有总线引用会引入 Arc 环。用注入回调缝：
`BackgroundTaskTable::with_event_sink(Box<dyn Fn(BackgroundTaskEvent)>)`，
runtime 组装段把「构造 LifecycleEvent 并 emit」装进 sink。insert 发
`BackgroundTaskStarted`（命令 digest），收割发现退出发 `BackgroundTaskExited`
（退出码）。收割在 status 与 list 查询路径，事件随查询产生（诚实：退出时间以
收割时刻为准，记录查询口径；list 与 status 用同一「首认边沿」幂等发 once）。

如实备注（评审 P2）：后台生命周期事件经 sink 回调直达审计发射点，未经总线
分发全程——目的只是切断表→总线的 Arc 环，sink 内部仍是「构造 LifecycleEvent
后 bus.emit」，审计与其它订阅者看到的事件序列一致，无双轨事实；sink 是
组装缝，不是第二套分发。

- 被否决备选：表直接持有 `Arc<EventBus>`（克隆扩散到每个 context，生命周期
  纠缠；回调缝一行注册即断开）。

## D5 — provider 完成事件：回合级一条，不逐请求

`ProviderCompleted`（模型名、耗时 ms、输出 token 数）在 agent 回合循环里
provider.complete 返回后发射。MCP 调用已有 McpCall ToolAction 走
run_authorized 决策事件 + Pre/PostToolUse span，无需新事件类型。

- token 计量字段（TPS/TTFT/缓存命中）属 trace 口径增强，本 change 只落
  审计需要的最小字段（模型 + 耗时 + 输出规模），计量增强留 trace 域后续。

## D6 — 审计文件 fail-open 与 trace 一致，但启用失败 fail closed

写盘失败（磁盘满等）：丢该条、eprintln 警告、会话继续（审计丢条 vs 会话
不可用，取后者；与 trace 语义一致）。但审计文件**创建**失败（权限/路径）：
启动时 eprintln 明确告警「audit stream unavailable」并继续会话——不阻断
（审计缺失不应造成会话不可用），但必须显式可见，不静默降级。

- 每行含 monotonic 序号 + 时间戳，供 SIEM 侧检测丢条/乱序。
