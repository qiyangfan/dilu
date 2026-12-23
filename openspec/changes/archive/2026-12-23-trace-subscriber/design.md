# trace-subscriber 设计

## D1 订阅者形态：native 进程内插件，纯观测

`TraceSubscriber` 实现 `EventSubscriber`（不实现 `VetoSubscriber`）——诊断口径
无判定权，审批引擎保持唯一判定点（ADR-0016 第 8 条）。内部 `Mutex<File>` 追加写；
每次 `on_event` 一行 JSON。`Clone` 不需要：单会话单订阅者。

被否决备选：环形缓冲 + 后台线程落盘（异步化）。否决原因：M1 会话事件频度低
（每回合几次），同步追加成本可忽略；后台线程引入关闭时序与丢尾问题，复杂度不划算。
翻转条件：单回合事件数上万（code mode 批量调用场景）时再评估。

## D2 span 字段与引用式关联

一行 JSON 字段：`ts`（unix 毫秒）、`event`（session_start/pre_tool_use/
post_tool_use）、`tool`（可选）、`tool_input_digest`（可选，SHA-256 前缀 16 hex）、
`duration_ms`（可选）、`attempt`、`session`（trace 文件名内嵌进程 pid（同 pid 重启 append 混写，turn 从 1 重计；跨运行只靠行时间戳关联），行内不重复）、
`turn`（回合序号，SessionStart 起计数）。

payload 关联：完整工具输入输出在会话 JSONL（原始记录，Article 4）；trace span
用 `session` + `turn` + `tool` + digest 前缀可唯一定位会话树记录，不复制原文。
digest 全串（64 hex）不入 trace——摘要位足以关联，降低敏感面。

## D3 配置面与信任闸

`.dilu/trace.json`：`{"enabled": bool, "export": "none"}`。`export` 值域锁死
`"none"`：出现其他值按配置损坏处理（fail closed 拒启用 trace，启动不受影响——
trace 配置损坏不阻断会话，只不启用）。无文件 = 关闭（零行为）。

不复用 hooks 哈希信任闸：trace 配置不含可执行命令（纯开关 + 未来枚举值），
无注入面；开启 trace 本身只增加本地落盘，信任闸防的「配置变更为攻击者开后门」
在此不成立。记录在案：若未来 trace 配置长出可执行语义（过滤脚本等），须补哈希信任闸。

## D4 fail-open 写入语义

trace 是诊断口径不是原始记录：`on_event` 内写失败 → 丢弃本条、内部计数
（`dropped_events`），继续消费后续事件，不向会话传播错误。与会话 JSONL 的
fail closed（写失败毒化读写，已由 session-storage change 交付）严格区分。
订阅者销毁（Drop）时 flush；进程退出未 flush 最多丢尾部少量事件（诊断可容忍）。

## D5 装配

dilu runtime `build()`：读 `.dilu/trace.json`（无文件 / disabled / 损坏 → 不挂）；
enabled → 打开 trace 文件（`.dilu/trace-<pid>.jsonl`，append 模式）、
构造订阅者、`bus.subscribe`。与 hooks 共用同一 `EventBus`；挂载顺序无关
（纯观测不改变 veto 判定）。测试注入：`AgentLoop::with_event_bus` 已有，
测试直接构造 bus + TraceSubscriber 验证。

## D6 provider / MCP span 的缝

本 change 只消费既有三点事件。provider complete 的耗时 / token 计量、MCP 往返
span 需要在调用点补 emit（agent.rs provider 调用处、mcp 客户端调用处）——schema
字段已留足（duration_ms / attempt），补 emit 点不改内核结构，随 M2 审计流一并做
（审计口径需要同一批调用点，一次留缝两处消费）。proposal 已声明此分期。

## D7 评审返工语义（2026-12-23）

- PreToolUse span 在 veto 判定前发射：被 deny 的调用也留 pre 行（无 post 行即可诊断）——
  HookSubscriber 的观测通道对 PreToolUse 早返回（防重复执行），veto 通道照常裁决，互不影响。
- TraceSubscriber::open 失败降级为不启用（fail-open，诊断口径），不拒会话启动；
  与「配置损坏拒启用 trace 本身」分开：前者是 IO 可用性问题，后者是配置语义问题。
- 文件名收敛为 trace-<pid>.jsonl：同 pid 重启 append 混写两次运行、turn 从 1 重计，
  跨运行只靠行级时间戳关联；项目尚无「会话短 id」实体，不预建（scope 纪律）。
