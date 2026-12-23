## 评审（lifecycle-hooks 独立只读评审）

先说结论：**安全机制本身是扎实的，没发现放宽方向的漏洞；但有一个 spec 场景和生产行为对不上（必须改文字），有一个功能性缺口（session_start / post_tool_use 的 hook 在生产路径永远不会执行）**。这两条不解决就归档，归档后的 spec 就成了「权威但错误」的行为契约，所以判 BLOCK（都是小修改，不是大返工）。

---

### 确认正确的要点（带证据）

**信任闸（核查面 1）**
- 首载写基线：`crates/dilu-core/src/hooks.rs:209-222`——lock 只在 `read_lock` 返回 None 时用 `workspace.create` 写入，内容含 `sha256` + `recorded_at_unix`，满足 spec「哈希 + 记录时间」。
- 变更拒载：`hooks.rs:223-243`——`trusted != digest && !allow_change` 即 TrustGate；错误文本含 "confirm the change"（`hooks.rs:97-104`）。
- lock 损坏归类正确：lock JSON 解析失败、缺 `sha256` 都归 `TrustGate` 而不是 `Io`，fail closed，语义正确（信任闸的职责就是「状态可疑即拒」）。
- 进程内无 TOCTOU 放宽面：digest 从实际读入的 content 计算，加载的就是被哈希的那份，读与比用的是同一快照；首载窗口内配置被改只会导致下次 TrustGate 拒载，方向是收紧不是放宽。跨进程并发首载可能都写 lock（后者覆盖前者），但结果仍是「下次启动不一致即拒」，无放宽（细节见 P3-3）。

**deny 语义（核查面 2）**
- 退出码只有 `Some(2)` 产生 `Denied`（`hooks.rs:251-303`）；`Some(0)` = `Allowed`，在 `deny_hooks` 里只等于「不拦」（`hooks.rs:313-324`），不产生任何授权效果—— veto 返回 None 后工具照走 `execute_tool` → `run_authorized` 审批矩阵。
- 其他退出码 / 信号 / 超时 / spawn 失败全部归 `Failed`，`deny_hooks` 只认 `Denied`，所有失败路径都不放宽。测试用真实进程逐一验证了 exit 2 / exit 1 / spawn 失败（`hooks.rs` 测试 `exit_code_semantics_allow_deny_fail`）。
- ReadOnly 档完全不执行：`hook_enabled = tier != ReadOnly`（`hooks.rs:309-311`），veto 与观测两条通道都先过这个闸；测试用 marker 文件证明进程没起来（`read_only_tier_skips_hook_execution`）。
- SessionStart / PostToolUse 结果结构上进不了判定通道：`EventBus::emit` 只遍历 `subscribers`（`events.rs:142-146`），`pre_tool_use_veto` 只在 PreToolUse 点被调用（`agent.rs:363`），veto 通道里的订阅者对非 PreToolUse 事件直接返回 None（`hooks.rs:328-334`）。

**防环与单次执行（核查面 3）**
- 结构性保证成立：`run_hook_process` 只起子进程，不持有总线引用（`hooks.rs:251`）；HookSubscriber 内部没有任何 `emit` 调用。hook 执行不可能再触发事件。
- `on_event` 对 PreToolUse 直接 return（`hooks.rs:337-340`）确实能防「双通道重复执行」——但前提是双通道都挂载。**生产路径只挂了 veto 通道**（见 P2-1），所以「只执行一次」目前是靠「观测通道根本没挂」实现的。

**真实执行路径（核查面 4）**
- tier 同源：`runtime.rs:279` 用 `self.authorizer.tier()` 构造 HookSubscriber，与审批器是同一个 `ApplicationAuthorizer::tier()`（`crates/dilu-core/src/tools/permissions.rs:26-28`）。
- 输入一致：veto 拿的是 `call.name` + `digest_prefix(call.arguments.to_string())`（`agent.rs:359-362`），随后 `execute_tool(&call.id, &call.name, &call.arguments)`（`agent.rs:377`）消费同一对 name/arguments。digest 覆盖完整 arguments JSON，工具名单独在事件的 `tool` 字段里，覆盖面成立。
- deny 拦截后 `continue`（`agent.rs:364-373`）：不执行工具、不发 PostToolUse、消息入会话树，正确。预算耗尽与打断分支在 veto 之前直接短路，不执行也不发事件（`agent.rs:338-356`）。
- fail closed 装配：`runtime.rs:195-197` 加载失败 → `RuntimeError::Hooks`（`runtime.rs:313-314, 326`）拒启；空 hooks 完全不建总线（`runtime.rs:273-282`），零行为成立。

**spec 一致性与测试真实性（核查面 5/6）**
- 8 个场景中 6 个在生产路径成立且有真实进程测试背书（见上文）。测试全部走 `/bin/sh` 真实脚本 + 落盘断言（sink.json 校验 stdin 载荷含 digest "cafe12"、marker.txt 证 ReadOnly 不执行、trust gate 用真实文件写读），没有 mock 直调。
- `red-record.md` 与测试实体吻合（两条红测试的名字、断言、失败原因都能对上代码现状）；`tasks.md` 2.4/2.5 如实未勾。诚实性无问题。
- 全仓无其他接线点：`with_event_bus` / `attach_hooks` 仅 `runtime.rs:280-281` 与测试使用，无遗漏面。

---

### 问题清单

**P1-1｜spec 场景「非法配置拒载」在生产路径不成立**
- 位置：`openspec/changes/lifecycle-hooks/specs/lifecycle-hooks/spec.md:31` vs `crates/dilu/src/runtime.rs:195-197`
- spec THEN 写「全部 hooks 不加载，错误文本指明文件与原因，**会话可继续**（无 hooks 生效）」。生产路径里 `build()` 对任何加载失败（含 InvalidFormat）直接 `RuntimeError::Hooks` 拒启——带非法 hooks.json 的项目根本起不来，会话无法继续。场景字面不成立。
- 说明：实现的取向其实更安全（配置损坏若静默降级为零 hooks，攻击者破坏 hooks.json 就能废掉 deny hook——这正是要防的），符合宪法 Article 2，**不该改实现，该改 spec 文字**：把该场景的 THEN 改为「拒绝启动并返回明确错误」或按 InvalidFormat / TrustGate 拆成两个场景分别写 THEN。
- 最小修复：归档前同步 spec 文字（一行改动）。

**P2-1｜session_start / post_tool_use hook 在生产装配下永远不会执行**
- 位置：`crates/dilu-core/src/hooks.rs:350-352`（`attach_hooks` 只 `subscribe_veto`）+ `runtime.rs:277-281`（只调 `attach_hooks`）；`hooks.rs:337-347` 的 `EventSubscriber` impl 在生产路径是死代码。
- `parse_hooks_config` 接受三种事件类型（`hooks.rs` ~L117-146），用户配置 `on: "session_start"` 或 `"post_tool_use"` 能通过信任闸正常加载，但 `emit` 遍历的 `subscribers` 列表永远为空——hook 静默不跑，无任何报错。design.md D5（「SessionStart / PostToolUse 的 hook 结果……只记录」）预设了它们会执行，与实现矛盾。对安全工具来说，「用户以为在跑的审计 hook 实际没跑」是真实的完整性问题。
- 修复二选一（都很小）：(a) `attach_hooks` 里补一行 `bus.subscribe(Box::new(subscriber))`——`on_event` 的 PreToolUse 早返回（`hooks.rs:339`）本来就是为双通道共存准备的，补上后防重复执行的保证依然成立；或 (b) 本 change 不接观测通道，那就在 parse 阶段拒绝 session_start/post_tool_use 条目（明确报错），别收下不干活。
- 说明：严格按本次评级口径（P1=违反红线或 spec 场景在生产路径不成立）8 个场景没有一条直接失败，故列 P2 顶端；但它与 design 文本矛盾且用户必然踩到，应在归档（tasks 2.5）前解决。

**P2-2｜spec 对 PreToolUse 时点的定义与实现顺序相反**
- 位置：`spec.md:8`「PreToolUse（工具调用**授权后**、执行前）」vs `agent.rs:357-377`
- 实现：veto 判定在预算检查之后、`execute_tool` 之前；而授权发生在 `execute_tool` → `tool.execute` → `run_authorized` 内部（`crates/dilu-core/src/tools.rs:358`）。即 hook 先行、授权矩阵后行，与 spec「授权后」字面相反（`tasks.md` 2.1 同措辞）。
- hook 先行没有安全问题（deny 只收紧，先拦更保守），三个 deny/allow 场景在该顺序下全部成立；但「授权后执行前」的 SHALL 定义与实现不符，归档后就是错误契约。
- 最小修复：改 spec/tasks 文字为「工具执行前、审批判定前」（不建议反过来改代码去满足旧文字——那需要把授权从 execute_tool 里拆出来，改动大、收益只是措辞）。

**P2-3｜proposal/design 的「RunCommand 语义过审批器」与实现的档位闸不一致，实现比文字宽**
- 位置：`proposal.md:27-28`、`design.md:65-66` vs `hooks.rs:309-311` + `tools/permissions.rs`（`access_class`: RunCommand = Execute；WorkspaceWrite 只放行非 Execute）
- 按proposal 文字，hook 命令以 RunCommand 语义过审批器，则 WorkspaceWrite 档 RunCommand 被拒 → hook 不该执行；实现是 `tier != ReadOnly` 即执行，WorkspaceWrite 档会执行 hook。ReadOnly 跳过这一安全关键点保住了，信任闸也堵住了「改配置注入新命令」的路（变更必拒载），所以不是放宽漏洞，但「纳入审批面」的强度与文档承诺不符。
- 最小修复：把 proposal/design 的措辞改为实际机制（「按档位闸：仅 ReadOnly 档不执行；配置本身受哈希信任闸保护」），或在归档前真把 hook 命令逐条走 `authorizer.authorize(&ToolAction::RunCommand)`。倾向改文档：现机制与 deny-only 语义自洽，逐条过审批器反而会让 WorkspaceWrite 档失去 deny hook 这个核心用途。

**P3-1｜10 秒超时的真实 kill 路径无测试**
- `hooks.rs` 测试 `quick_hook_finishes_within_timeout` 只证快速完成；`started.elapsed() > HOOK_TIMEOUT → kill` 分支（`hooks.rs:295-299`）无测试覆盖。测试注释已自认。可补一个把超时常量参数化的小测试，或留到 M2。

**P3-2｜确认通道在生产路径不存在，错误指引悬空**
- `load_hooks_config(&dir, false)` 硬编码（`runtime.rs:195`），CLI 旗标明确不在本 change（design D6）；错误文本却说 "confirm the change explicitly to reload"（`hooks.rs:97-104`）——用户照做无门，当前唯一出路是手删 `.dilu/hooks.lock` 重录基线。且 `allow_change=true` 也不刷新 lock（注释已自认），确认语义是一次性的。建议归档前把错误文本改成可执行的指引（「删除 .dilu/hooks.lock 以重录基线，或使用（待上线）的确认旗标」）。

**P3-3｜首载写 lock 非独占**
- `cap_std` 的 `Dir::create` 非独占语义，并发首载两个进程都能写，后写覆盖先写；结果仍是下次启动不一致即拒（fail closed），单用户 CLI 风险可忽略。记录在案即可，不建议加锁复杂度。

**P3-4｜deny 回树是自由文本，未走 `ToolErrorKind::AuthorizationDenied` 分类**
- `agent.rs:364-373` 直接拼 `{"error": "Blocked by pre_tool_use hook: …"}`；design D5 说「类型化 `ToolError::AuthorizationDenied` 语义（沿用既有错误分类）」。既有授权拒绝在树里的形态也是 `{"error": 文本}`（`tools.rs:128` 经 `tool_error_message` 扁平化），所以对外形态一致，只是没复用枚举。改文档措辞或复用 ToolError 均可，行为无差。

**P3-5｜proposal「配置文件句柄只读保护」未按字面实现**
- `proposal.md:26` 说「加载后句柄只读，防运行中篡改」；实际是 build 时一次读入结构体后不再重读（`runtime.rs:128-129`），无保留句柄、无权限收紧。运行中篡改确实影响不了已启动会话（效果等价），但机制描述与实现不符，归档时顺手改措辞。

---

### Merge verdict: **BLOCK**（小修后即可放行）

阻塞项就两件，都是归档（tasks 2.5）前必须完成的文字/一行级修改：
1. P1-1：spec「非法配置拒载」场景的 THEN 与生产的拒启行为二选一对齐（建议改 spec 文字，实现方向更安全、应保留）；
2. P2-1：决定 session_start/post_tool_use hook 的命运——补挂观测通道（一行）或 parse 阶段拒绝这两类条目，不能继续「收下但不跑」。

P2-2 / P2-3 是同一性质的文档-实现措辞对齐，建议随归档一并改掉。安全机制本身（信任闸 fail closed、deny 只收紧、ReadOnly 不执行、防环、失败路径全走 Failed 不拦截）经核查全部成立，无放宽方向的漏洞。

**未覆盖项**：按任务要求未跑 `make check` / `cargo test`，tasks 2.3 声称的 224 passed 未复核；red-record.md 的「历史红」无法只读复现，仅核对了其与测试实体的逻辑一致性；cap_std `Dir::create` 的非独占语义基于 API 惯例推断，未查证版本源码。