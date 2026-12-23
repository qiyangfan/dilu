# Design

## 上下文

宪法 Article 6 三红线（深度封顶 / 权限只减不增 / 预算熔断）直通实现。ADR-0018 M1
条目要求子代理后台化 + BackgroundTaskCompleted 回调。M0 已有：AgentLoop（16 次/回合
上限 + 打断标志 + 内存 journal 先例）、BackgroundTaskTable（bash 后台承载）、三档
权限矩阵。

## 关键决策

### D0：子代理 = 受限 AgentLoop 复用，不写第二套循环

`SubagentRunner` 组装一个新 `AgentLoop`：同 provider/registry/authorizer 工厂，
独立内存 journal，独立工具调用上限（SUBAGENT_TOOL_CALL_LIMIT = 8）。父循环已验证的
journal 纪律、预算计数、打断语义直接继承，避免第二套循环的漂移风险。

被否决备选：为子代理单写精简循环——重复实现 journal/预算/打断三套语义，漂移风险高，
否决。

### D1：深度与档位进 ToolContext，判定集中在 authorizer

`ToolContext` 增加 `delegation_depth: usize`；`permissions.rs` 对 `ToolAction::Delegate`
的判定 = 执行档 + 深度 < MAX_DELEGATION_DEPTH(2)。档位单调序用既有
`PermissionTier` 的偏序（ReadOnly < WorkspaceWrite < CommandExecution），请求档位
比继承档宽时静默压回继承档并返回注记文本。判定集中一处，避免工具内散落 if。

被否决备选：在 DelegateTool::execute 里自查深度/档位——判定逻辑散出 authorizer，
矩阵测试覆盖不到，否决。

### D2：子代理 IO 只回摘要（任务级 IO 纪律）

子代理结果 = 最终文本 + 工具调用计数，中间 tool 消息不入父会话树（内存 journal
即弃）。父会话只增两条：assistant 的 delegate 调用 + tool 结果摘要。防会话树被
子代理全量 payload 撑爆（ADR-0016 纪律）。

### D3：后台子代理 = 线程 + mpsc 回执，事件进 BackgroundTaskTable

复用 bash 后台的表载体：`spawn_background` 开线程跑同步 SubagentRunner，
完成把 `BackgroundTaskCompleted { task_id, summary, tool_calls }` 写入表内事件槽。
硬打断只清前台 interrupt 标志，不触后台线程（ADR-0018 第 2 条）。M1 最小形态：
完成事件排队入表，主循环下一轮 respond 头部把未消费事件注入为 system 提示——
不做流式面板（M3 候选，ADR-0018 翻转项）。

被否决备选：通道直接抢占注入——撕裂生成、作废缓存（ADR-0018 第 3 条），否决。

### D4：预算独立且更小

子代理 8 次/回合（父 16 次）。理由：委托场景是「检索/汇总」类窄任务，8 次足够；
小上限把委托逃逸的爆炸半径压到父回合的一半以下（宪法 Article 6 熔断精神）。

### D5：注册表延迟 attach（DelegateTool ↔ Registry 循环引用）

DelegateTool 需要持有注册表才能组装子 AgentLoop，但它自己又要注册进同一张表：
`PluginRegistry::register` 需要可变借用，而 `SubagentRunner` 持 `Arc<PluginRegistry>`
后表即冻结，无法再注册 delegate 自身。解法：`SubagentRunner.registry` 用
`Arc<OnceLock<Arc<PluginRegistry>>>` 延迟填充——构建顺序为「注册其余插件 →
构造 DelegateTool（runner 未 attach）→ 注册 delegate → 冻结 Arc →
runner.attach(arc)」，run 时未 attach 则按类型化 InvalidInput 拒绝并写委托注记。

被否决备选：PluginRegistry 内部改 `ArcSwap`/运行时可变注册——为一个构造顺序问题
给全仓引入 interior mutability 注册面，扩大不可变注册表的安全论证范围，否决；
DelegateTool::new 接收已冻结 Arc 再由宿主事后改注册表——违反「注册完成后冻结」
的既有纪律，否决。

## 测试策略（红→绿）

权限判定属测试先行域。红：`ToolAction::Delegate` 未定义时编译失败 +
permissions 矩阵缺第 8 列。绿：深度拒绝、宽档降级、窄档接受、8 次熔断、
后台穿越打断、完成事件可见，全部单测 + 一条端到端（mock provider）。
