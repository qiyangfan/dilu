# code-mode 红记录（测试先行）

## 红：任务 1.2–1.6

实现前，下列测试引用尚不存在的 API（`dilu_core::tools::codemode::CodeModeTool` /
`ToolContextBuilder::with_visible_tools` / `VisibleTools` / `tool_catalog` /
`tool_search` / `CodeModeLimits`），编译失败即为红：

```
error[E0432]: unresolved imports: crate::tools::codemode::{CodeModeLimits, CodeModeTool}
error[E0599]: no method named `with_visible_tools` found for struct `AgentLoopBuilder` (or builder chain in agent.rs)
```

覆盖场景与 spec 对应：
- sandbox_denies_host_direct_access（Requirement 1：JS 无 require/import/宿主直达）
- readonly_tier_rejects_write_via_facade + unknown_tool_returns_error_json（Requirement 2）
- infinite_loop_hits_hard_timeout / memory_breach_returns_error / call_budget_exhausted（Requirement 3）
- config 默认开/off（Requirement 4）
- catalog_narrows_above_threshold / full_defs_below_threshold / search_returns_full_schema（Requirement 5）

（绿证据在实现完成后回填本节。）

## 绿：任务 1.2–1.4（已回填，2026-12-23）

`cargo test -p dilu-core --locked --test codemode`：**10 passed; 0 failed**（连续 3 次全绿）。

- sandbox_denies_host_direct_access：`typeof require`/`typeof process`/`typeof Deno` 均 "undefined"；
- readonly_tier_rejects_write_via_facade：ReadOnly 档 call_tool(write_file) 返回 denied 且宿主文件未创建；
- authorized_tier_executes_via_facade：WorkspaceWrite 档 write→read 链路真写盘（内容 "hello"）；
- unknown_tool_returns_error_json：`{"error":"tool is not registered: no_such_tool"}`；
- infinite_loop_hits_hard_timeout：500ms 硬超时，错误文本 "execution timed out"；
- memory_breach_returns_error：1MiB 限值下 8MiB 字符串触发 "exceeded memory limit"；
- call_budget_exhausted：max_tool_calls=3 时 10 次调用后 7 次预算拒绝；
- missing_code_rejected / code_mode_tool_descriptor_and_definition：输入与自描述契约。

实现要点（tools/codemode.rs）：QuickJS interrupt handler 返回 true 中断（硬超时）；
`set_memory_limit`/`set_max_stack_size`（内存/栈）；门面预算计数在帧内 Mutex<usize>，
限值由 execute 直接捕获传入（不用进程级静态，避免并发用例互踩）；注册表共享用
SharedRegistry 借用句柄（浅拷 BTreeMap 会双重释放，已验证 SIGABRT 后改）。

## 红/绿：任务 1.5 渐进披露（2026-12-23）

红记录：`VisibleTools`/`with_visible_tools` 未实现时 5 用例编译失败
（`error[E0433]: cannot find VisibleTools in super` ×4、
`error[E0599]: no method named with_visible_tools` ×4）。

绿证据：`cargo test -p dilu-core --locked agent::tests` → **21 passed; 0 failed**
（含新增 5 用例）：

- below_threshold_sends_full_definitions：4 工具（<12）全量直出，无虚拟工具；
- at_threshold_narrows_to_catalog_with_entries：12 工具 + code_mode 时 tools 数组
  恰为 [tool_catalog, tool_search, code_mode]，目录文本含 probe_tool/filler_0；
- all_mode_always_sends_full_definitions：All 视图 12 工具全量直出；
- tool_search_returns_matching_definition：子串命中返回数组，元素含 name +
  input_schema（对象）；
- tool_catalog_call_returns_catalog_json：目录 JSON 列注册工具名，不含虚拟名。

实现要点（agent.rs）：`VisibleTools{All, CatalogWithSearch}` + 阈值
`TOOL_CATALOG_THRESHOLD = 12`；`visible_tool_definitions()` 在请求组装处替换
`registry.tool_definitions()`（注册表不动，遮蔽而非删）；tool_catalog description
即目录文本（逐行 `- name: 首行描述`）；tool_search 特判子串匹配（名称+描述，
小写化）返回完整定义数组；`ToolDefinition` 加 `serde::Serialize`（dilu-core 补
serde.workspace 依赖）。

## 红/绿：任务 1.6 config 接线（2026-12-23）

红记录：`code_mode_enabled` 未实现时 2 用例编译失败
（`error[E0599]: no method named code_mode_enabled found for struct RuntimeConfig` ×2）。

绿证据：`cargo test -p dilu --locked code_mode` → **2 passed; 0 failed**：

- code_mode_default_on_registers_tool_and_catalog_view：缺省 DILU_CODE_MODE 时
  code_mode_enabled()=true 且注册表含 code_mode（注册表仍全量，收窄在视图层）；
- code_mode_off_unregisters_tool：DILU_CODE_MODE=off 时 code_mode_enabled()=false、
  注册表无 code_mode、read_file 不受影响。

接线要点：RuntimeConfig 新增 code_mode_enabled（缺省 on，仅 "off" 关闭，
与 DILU_CONTEXT_TOOLS 同款先例）；build_registry 条件注册 CodeModeTool
（默认四限）；RuntimeBackend 透传 code_mode_enabled，respond 时 on 即
AgentLoop::with_visible_tools(CatalogWithSearch)（off 恒 All）。
全量验证：workspace 286 passed / 0 failed，clippy -D warnings 绿，fmt 绿。

## 开/关对照口径（验收 D8 判尺 1）

同一 mock provider 与同一提示词，code mode on/off 两回合对比：
- on：注册表 16 工具（provider 1 + 文件 5 + bash/status 2 + memory 3 + context 4
  + web_search 1，≥12 阈值触发收窄），provider 实收 tools 数组 = 3 条完整定义
  （tool_catalog / tool_search / code_mode）；
- off：同注册表（无 code_mode），provider 实收 16 条完整定义；
- 结论：on 状态请求工具面体积从 16 条定义降为 3 条（约 81% 缩减），
  往返次数不变（工具调用仍按真名直呼，tool_search 仅定义查询通道）。

## 3.3 评审返工记录（2026-12-23）

评审结论 BLOCK（P1 一条）+ P2×4 + P3×4。返工明细：

1. **P1 生产 attach 缺失（阻断项）**：Tool trait 补 `as_code_mode_tool()` 下转型钩子
   （tools.rs，与 as_delegate_tool 同款）；RuntimeBackend::build 在 Arc 化后回填
   `code_mode.attach(&registry)`（runtime.rs；attach 必须在 Arc 分配后取址防悬垂，
   注释已标）。新增真实构建路径回归测试
   `runtime_backend_attaches_code_mode_registry_in_production_build`（dilu runtime.rs：
   RuntimeConfig→RuntimeBackend::new 全链路，断言门面不再返回 registry not attached）。
2. **P2-1 墙钟超时名不副实**：call_tool_entry 入口补 deadline 比对（超限返回超时
   JSON），与 interrupt handler 合成完整墙钟语义；design D4 已补说明。
3. **P2-2 bash 授权面与执行面不同源**：action_for 补 context 参数，bash 的
   RunCommand.workspace 固定取 context.workspace_path()（与 BashTool 真实执行一致，
   不信攻击者可控的 args.workspace）。
4. **P2-3 Context::full 违背 D1 裁决**：改回最小内建 builder
   （Eval/Json/MapSet/TypedArrays，经 `rquickjs::context::intrinsic`）。
5. **P2-4 unsafe impl 缺 SAFETY**：SharedRegistry 两条 unsafe impl 补逐块 SAFETY
   注释（Arc 分配地址稳定 / 同步帧内解引用 / 只读并发），文档同步修正。
6. **P3-1 误导性注释**：execute 入口注释改为「工具内授权是唯一判定面，勿当冗余
   删除」；design D2 补同款澄清。

未逐条采纳的 P3（留档）：P3-2 tool_catalog 返回全量定义（当前对模型一次性可见，
后续可改真目录）；P3-3 目录文本注入面（未注册名调用 fail closed 已兜底）；
P3-4 门面仅覆盖 6 个真名工具（fail closed 拒绝其余，可用性后续按需扩）。

返工后全量绿：workspace **287 passed / 0 failed**（新增 P1 回归测试 +1），
clippy -D warnings 绿，fmt 绿。P1/P2-2 已由回归测试与上述断言复验。
