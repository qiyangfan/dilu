## 评审：openspec change `code-mode`

### 结论先行

**P1 一条：生产路径漏接线，code_mode 在真实运行中完全不可用。** 测试全绿是因为测试自己手工 attach 了注册表；生产构建代码里没有任何地方调 `CodeModeTool::attach`。

---

### Finding P1 — 生产路径 `CodeModeTool` 从未 attach，门面在生产必然失败

**位置与证据链：**
- 注册但不接线：`crates/dilu/src/config.rs:338-342` 只 `registry.register(CodeModeTool::new(...))`，无 attach；
- 唯一的 Arc 化后回填只做了 delegate：`crates/dilu/src/runtime.rs:190-198`（`delegate.runner().attach(Arc::clone(&registry))`）；
- 全仓 src 内 `.attach(` 调用点只有 runtime.rs:197、runtime.rs:2002（均为 delegate）；
- 无法接线是结构性的：`Tool` 下转型钩子只有 `as_delegate_tool`（`crates/dilu-core/src/tools.rs:374`），没有 `as_code_mode_tool`，宿主拿不到 `&CodeModeTool` 去调 attach；
- 失败路径：未 attach 时 `run_sandbox` 直接返回裸 `InvalidInput`（`crates/dilu-core/src/tools/codemode.rs:95-98`，fail closed，无安全问题），但工具已注册且在目录模式里作为三个可见定义之一 advert 给模型——模型每次调 code_mode 都得到无消息的错误；
- 代码注释声称的接线并不存在：`codemode.rs:100`「构建后由宿主（build_registry / 测试）attach」——build_registry 没做；测试全靠手工 attach（`crates/dilu-core/tests/codemode.rs:61-64`、agent.rs 测试 fixture:2134）。

**后果：** spec Requirement 2 的全部场景在生产不可达；ROADMAP M1「code mode 批量调用沙箱」验收判尺不成立。属 change 自身目标未完成，阻断归档（tasks 3.3）。

**最小修复：** `Tool` trait 加 `fn as_code_mode_tool(&self) -> Option<&CodeModeTool> { None }`（与 as_delegate_tool 同款，tools.rs:370-375 处）；CodeModeTool 实现返回 `Some(self)`；runtime.rs build 的 Arc 化回填处加同款 if-let 调 `cm.attach(&registry)`。**注意陷阱：attach 必须在 `Arc::new(registry)` 之后调用**——`shared_registry` 存的是 `registry as *const PluginRegistry`（codemode.rs:175-179），若在 Arc 化前对局部变量取指针，结构体 move 进 Arc 分配后指针悬空（delegate 用 Arc 克隆所以没这个坑，code mode 是裸借用，顺序错了就是 UAF）。并补一条走 RuntimeConfig→RuntimeBackend 真实构建路径的门面回归测试（现有 10 个测试全是手工 attach，测不出这个洞）。

---

### Finding P2 ×4

1. **10s 硬超时不是设计声称的「墙钟时间」。** interrupt handler 只在 JS 执行间隙被查询（codemode.rs:117-120）；`call_tool("bash", …)` 阻塞在宿主 Rust 侧时无任何中断，内层 bash 前台最长 600s（process.rs:57 `"maximum": 600`）后才转后台。单次 execute 墙钟可远超 10s。design.md D4 明文「超时是墙钟时间（含 call_tool 的 Rust 执行时间）」——实现与之矛盾。进程不悬挂（内层工具有自己的超时），但熔断上限名不副实。最小修复：`call_tool_entry` 入口加一行 deadline 比对（超限返回超时 JSON），并把 design D4 措辞改到与实现一致。
2. **action_for("bash") 的授权 workspace 与实际执行 workspace 不一致。** 门面用 args 里攻击者可控的 `workspace` 字段构造 `ToolAction::RunCommand`（codemode.rs:265-271，缺失时 `unwrap_or_default` 空路径）；而 BashTool 真实执行固定用 `context.workspace_path()`（process.rs:71-74、:83）。现行 `ApplicationAuthorizer` 对 RunCommand 只看类别不看路径（permissions.rs:63-69、:42-45），今天无害；但任何按 workspace 判定的授权器（hooks 侧或未来自定义）会基于一个假路径做判断，违反 spec Requirement 2「与常规调用同一授权路径」的语义。修复：action_for 里 bash 分支改用 `context.workspace_path()`（需把 context 传进 action_for）。
3. **`Context::full` 与 design D1 的明文决策相反。** design.md D1 把 `Context::full` 列为「被否决备选」（内建越多逃逸面越大），要求最小 intrinsic builder；实现用了 `Context::full(&runtime)`（codemode.rs:137）。安全性质（无宿主直达）不受影响，但这是对一个已裁决设计点的无声推翻——要么改回最小内建，要么在 design.md 里记录翻转理由。
4. **`unsafe impl Send/Sync` 缺 SAFETY 注释，且与结构体自己的文档矛盾。** `codemode.rs:177` 文档写「（非 Send：借用不跨线程）」，紧接 :183-184 两条 `unsafe impl Send/Sync` 无任何 SAFETY 注释。宪法 Article 9 要求逐块 SAFETY 注释；按 Tool: Send+Sync 的约束这里确实需要 impl，但必须写清论证（指针指向 Arc 分配、仅在同步帧内解引用、注册表只读并发访问），并改正文档。

### Finding P3（建议级）

1. **误导性注释：** `codemode.rs:321-324` 称「入口授权由 agent.execute_tool 的统一 ToolAction 判定承担」——实际上 `AgentLoop::execute_tool`（agent.rs:623-661）不做任何入口 ToolAction 判定，授权全部在各工具 execute 内部经 `run_authorized`（file.rs:51/105/173、process.rs:80、search.rs:55、web.rs:77、delegate.rs:334）。无安全后果（沙箱本身无能力，一切效果都过门面逐调用授权），但未来维护者若信了这句注释、把工具内授权当冗余删掉，就是真洞。改注释。
2. **tool_catalog 虚调用返回的是全量定义数组而非「目录 JSON」。** agent.rs:666-668 直接 `to_value(&definitions)`（含全部 input_schema）。design D5 说「返回目录 JSON」。只读、无害，但让目录模式的省 token 目的形同虚设——模型一次 tool_catalog 就拿回一切，不必用 tool_search。
3. **目录文本注入面：** catalog 文本取各工具 description 首行（agent.rs:728-736）；MCP 工具的 description 来自外部服务器，可伪造目录行诱导模型调不存在的工具。兜底安全：未注册名在 agent.rs:629-630 返回 "Tool is not registered."，门面侧 codemode.rs:231-232 返回 JSON 错误，均 fail closed。可接受，建议留档。
4. **门面只覆盖 6 个真名工具**（read_file/write_file/edit_file/bash/search_files/web_search，codemode.rs:258-279）；memory_*、context_*、delegate、background_status、code_mode 自身（递归被天然阻断）全部落入 "cannot authorize tool" 安全拒绝。行为安全且符合 fail closed，但目录文本不告知模型这一限制，属可用性瑕疵。另 design D2 提到的 promise `drain_jobs()` 收尾未实现（无 futures feature，pending promise 不会跑），影响极小。

---

### 必查项逐条 PASS/FAIL

| # | 项 | 结论 | 证据 |
|---|---|---|---|
| 1 | 沙箱逃逸面 | PASS（附 P2-3/P2-4） | 仅注入 `call_tool` 一个全局（codemode.rs:139-146），无 require/process/console；HOST_FRAME 帧由 FrameGuard Drop 清空（:63-75），panic 展开同样走 Drop；SharedRegistry 生命周期契约有注释与 shortcut 说明（:169-174），3 处 unsafe 块均有 SAFETY（:93-95、:178-180、:246-248），集中在单文件——但两条 unsafe impl 缺注释（P2-4） |
| 2 | 授权同一性 | PASS（附 P2-2/P3-1） | 门面逐调用 `context.run_authorized`（codemode.rs:252），与各工具内部同一引擎（tools.rs:352-367 为唯一入口）；action_for 覆盖 6 个真名，未映射工具 fail closed 拒绝（codemode.rs:275-277）；无第二套判定、无放大路径 |
| 3 | 四限熔断 | PASS（附 P2-1） | 默认 32MiB/256KiB/10s/64 次（codemode.rs:41-46）；handler 在 eval 前设置（:117-120→:143），随 runtime drop 清理；`while(true){}` 由 handler 打断（tests/codemode.rs:212-226）；预算为帧内 Mutex 计数、错误调用也计数（tests:250-265）；无 panic/悬挂路径 |
| 4 | 遮蔽契约 | PASS | 阈值 12（agent.rs:101）；视图仅 CatalogWithSearch 且 ≥12 时替换为 3 定义（:190-221），注册表不动；虚拟工具特判（:625-627、:664-691）；code_mode 缺席时 `if let Some` 安全跳过（:200-201、:218-220） |
| 5 | 虚拟工具安全面 | PASS（附 P3-2/P3-3） | 纯只读：registry.tool_definitions + 过滤，无文件/网络/宿主状态；定义含 input_schema（ToolDefinition 已 Serialize）；伪造条目无法变成可调用工具（错误路径安全） |
| 6 | dilu 接线 | FAIL（P1） | 开关/注册/透传本身正确：config.rs:157、:338-342；runtime.rs:248、:318-321；两个 config 测试与行为一致（config.rs:916-941）——但缺 attach 回填 |
| 7 | 红绿勾稽 | PASS | red-record 红记录 E0432/E0433/E0599 与绿证据（10+21+2）与实测文件吻合：codemode 测试 10 个、agent.rs `#[test]` 恰 21 处、config 2 个；tasks 勾选状态与实现相符（3.2 即本评审） |
| 8 | 宪法红线 | PASS（附 P2-4） | codemode.rs/agent.rs/config.rs 主代码无 unwrap/expect（全 map_err/ok_or_else/unwrap_or）；错误显式 ToolError；注释中文且写为什么；code mode 未新引入任何环境变量透传（bash env 白名单与 KEY/SECRET/TOKEN 过滤未动） |

---

### Merge verdict: **BLOCK**

唯一阻断项是 P1 attach 缺失——change 的核心门面在生产路径上不可用，spec Requirement 2 场景与 M1 判尺均无法在真实运行中成立。修复面很小（一个下转型钩子 + runtime.rs 两行回填 + 一条真实构建路径的回归测试），修完复验 P1 与 P2-2 即可放行；四条 P2 建议随 3.3 返工一并处理。

**未查/风险声明：** 未实际运行测试与 clippy（采信任务给定的全绿口径，复核命令 `cargo test --workspace --locked`）；未审计 rquickjs 0.15 vendored C 源内部；hooks 子系统对 code_mode 的 descriptor 权限消费（hooks.rs:560）只做了浅查。