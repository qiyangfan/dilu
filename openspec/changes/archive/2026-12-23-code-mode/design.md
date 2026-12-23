# code-mode Design

## D1 沙箱引擎与 feature 面

rquickjs `=0.15.0`（MIT；本机 aarch64-apple-darwin 探针通过：cc 编译 vendored QuickJS C 源、
预编译 bindings 免 bindgen）。feature 只开 `["std"]`——最小面，不引 loader/dyn-load
（无模块加载 = 少一个逃逸面）、不引 macro/futures/chrono。

Context 用 `Context::builder().with::<intrinsic::Eval>().with::<intrinsic::Json>()
.with::<intrinsic::MapSet>().with::<intrinsic::TypedArrays>().build(&rt)`：
只给 eval、JSON、MapSet、TypedArrays。不给 RegExp 之外的多余内建是刻意的：
内建越少，逃逸面越小。（RegExp 未加：模型过滤场景 JSON+数组足够；如试用反馈需要再放开。）

被否决备选：
- `Context::full`：加 Date/Proxy/WeakRef/DOMException 等全部内建，逃逸面无谓扩大；
- wasmtime/WASM：ADR-0015 已裁决 rquickjs，WASM 是翻转条件触发的观察项；
- 外部 node/deno 进程：ADR-0015 已否决（热路径多一跳、凭据面扩大）。

## D2 门面注入（关键安全点）

`ctx.globals().set("call_tool", Func::from(move |ctx, name: String, args: String| …))`。
闭包捕获 `Arc<Mutex<CallState>>`（call 计数）与注册表/授权的持有方式见 D3。

- 闭包参数顺序：`Ctx<'js>` 必须是第一个参数（rquickjs FromParam 约定，params.rs:281）。
- 门面只返回 `String`（JSON 序列化的结果或错误对象）。JS 侧自己 `JSON.parse`。
- 任何 Rust 侧 panic 都会在 rquickjs 内被捕获为异常返回 JS——但我们在门面内不 panic：
  全部错误路径返回 `Err(Impossible)` 或 JSON 错误串。
- 授权判定面唯一（3.3 评审澄清）：工具能力在各工具 execute 内部经 run_authorized
  判定，这是唯一判定面；AgentLoop::execute_tool 不做入口判定。门面预构造
  ToolAction 仅用于同一引擎的预检；工具内授权不是冗余，勿删。

**为什么同步而非 Async**：call_tool 的工具执行（读文件、搜索）本身是同步 Rust；
AsyncRuntime 引入 tokio 调度只为假异步，反而扩大 unsafe/复杂度面。promise 由
`drain_jobs()` 收尾处理（若模型写了 Promise，收尾时一并跑完；预算熔断在 drain 阶段
同样由 interrupt handler 保护）。

## D3 门面到授权引擎的桥（真实链路，吸取 delegation depth P1 教训）

`CodeModeTool::execute(input, context)` 收到的 `&ToolContext` 已带 authorizer /
delegation_depth / symbol_enhancer / interrupt flag。门面闭包直接借用这个 context：

- 工具查找：`registry.tool(id)`（execute 时从 `context` 不可得注册表——注册表经
  `CodeModeTool::attach(registry)` 在构建期注入，与 DelegateTool 同款 OnceLock 模式）；
- 授权：`context.run_authorized(&action, || tool.execute(&args, context))`——
  与 AgentLoop::execute_tool 完全同款，判定面唯一（spec Requirement 2）；
- 深度/权限继承：context 本身就是当前回合的 context，天然只减不增（不构造新 context，
  不做任何档位转换——这条是 delegation depth P1 的反向教训：不要复刻第二套判定）。

## D4 四限熔断（宪法 Article 6）

| 限 | 机制 | 默认值 |
|---|---|---|
| 内存 | `rt.set_memory_limit(64 MiB)` | 64 MiB |
| 栈 | `rt.set_max_stack_size(1 MiB)` | 1 MiB |
| 硬超时 | `rt.set_interrupt_handler`：闭包检查 `Instant::now() >= deadline`，true 即不可捕获异常 | 10 s |
| call_tool 次数 | 门面内 `CallState.count >= 32` 拒绝 | 32 次 |

超时是墙钟时间（含 call_tool 的 Rust 执行时间）。interrupt handler 是唯一能打断
`while(true){}` 的机制——memory limit 打不断死循环（分配不增长时）。
handler 需在 eval 前 set；eval 返回后清除。

被否决备选：单独线程 + join timeout——线程无法被杀（Rust 无安全 kill），
泄漏线程积累；interrupt handler 是 QuickJS 官方机制，确定性中断。

墙钟语义补充（3.3 评审返工）：handler 只在 JS 执行间隙被查询，call_tool
阻塞在宿主 Rust 侧（如 bash 前台）时查不到——门面入口补 deadline 比对，
超限即返回超时 JSON。两机制合起来才是完整的墙钟时间。

## D5 tool_search 渐进披露

**过滤点选在 provider 请求组装处**（agent.rs `tools: self.registry.tool_definitions()`），
而非注册表本身：注册表保持全量（授权、执行、catalog 数据源都不动）。

- `AgentLoop` 新增 `visible_tools_mode: VisibleTools`（All / CatalogWithSearch）；
- `CatalogWithSearch` 时 `tool_definitions()` 输出替换为：`tool_catalog` 完整定义
  （description = 目录文本）+ `tool_search` 完整定义 + `code_mode` 完整定义；
- `tool_catalog` / `tool_search` 是**虚拟工具**：不进注册表，定义由 AgentLoop 按
  注册表现状即时生成；调用处理：`tool_search` 在 execute_tool 特判返回匹配定义 JSON
  （只读动作，走 read_authorized 不增攻击面）；`tool_catalog` 调用返回目录 JSON；
- 阈值 12：`registry.tool_definitions().len() >= 12` 时才进入 CatalogWithSearch。
  当前全量 = provider 1 + 基础工具 + memory 3 + context 4 + websearch + delegate ≈ 15+，
  默认开箱即触发收窄；`DILU_CODE_MODE=off` 时恒 All。

**模型视角契约**：模型看到 tool_catalog/tool_search/code_mode 后，所有工具调用
仍用真名（write_file 等）——call_tool 门面按注册表真名查找，tool_search 只是
定义查询通道。AgentLoop::execute_tool 收到非虚拟工具名时按原路径走（工具仍注册，
执行面不变）；收到虚拟名时特判。这保证「遮蔽而非删」：任何绕过 tool_search 直接
call_tool 的尝试照常工作。

## D6 dilu 接线

- `DILU_CODE_MODE`：缺省 = on；值 "off" = 关。off 时不注册 CodeModeTool、
  AgentLoop 用 All 视图。
- on 时：注册 CodeModeTool（attach 注册表）+ AgentLoop 视图按阈值自动决定。
- AgentLoop 构造处（runtime.rs respond）串 `with_visible_tools(...)`。

## D7 测试先行（红）

1. 沙箱逃逸负向（先红）：codemode.rs 测试 `sandbox_denies_host_direct_access` ——
   `eval("require")` / `import` / 全局枚举不含宿主符号；
2. 同一审批引擎（先红）：只读档下 call_tool write_file 返回拒绝 JSON，文件未变；
3. 四限（先红）：死循环超时 / 内存超限 / 次数超限各一；
4. 渐进披露（先红）：≥ 阈值收窄 / < 阈值全量 / tool_search 命中返回完整 schema；
5. config（先红）：默认 on 注册 code_mode；off 后不注册且全量直出。

红记录进本 change red-record.md；实现后全部转绿 + clippy -D warnings + fmt。

## D8 验收对照（ROADMAP M1 判尺）

- 逃逸负向红一次：D7.1 的红记录；
- 判尺 1 开/关对照：mock provider 下同一提示词跑 code mode on/off 两回合，
  记录 tools 数组体积与往返次数（口径进 red-record.md 验收节）。
