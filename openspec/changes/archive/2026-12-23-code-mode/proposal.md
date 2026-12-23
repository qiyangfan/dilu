# code-mode：批量工具调用沙箱 + tool_search 渐进披露

## Why

模型逐条调用工具时，每次往返都要携带完整工具定义与结果原文——MiniMax 官方数据表明，
同模型不同 harness 的 token 成本差 3 倍，主因即此。行业（MiniMax / pi / DeepSeek /
opencode）已趋同支持 code mode：模型写一段 JS 在沙箱内并行调工具、本地过滤、
只回传精简结果。这是 ADR-0015 认定的「已验证的最大效率杠杆」，按 ADR 提前到 M1。

配套的 **tool_search 渐进披露**（ADR-0015/0019）解决工具面膨胀：工具数超过阈值时，
模型默认只看到工具目录（名称 + 一句话说明），按需用 tool_search 拉取具体定义。
ADR-0019 已定性：这是注册表过滤问题，不是搜索引擎问题。

## What Changes

1. **`dilu-core` 新增 `tools/codemode.rs`**：`CodeModeTool`——模型提交一段 JS 源码，
   QuickJS（rquickjs，精确锁版）沙箱内执行。沙箱只注入一个门面函数
   `call_tool(name, args_json) -> 字符串`：
   - 门面走 `ToolContext::run_authorized`，与普通工具调用**同一审批策略引擎**，
     权限只减不增（宪法 Article 6 直通）；
   - JS 执行环境是隔离层：无文件系统 / 网络 / 宿主直达，一切经门面（逃逸负向用例红一次）；
   - 资源熔断（宪法 Article 6）：内存上限（`set_memory_limit`）、栈上限、
     硬超时（interrupt handler，超时即中断解释器）、单回合 call_tool 次数上限；
2. **tool_search 渐进披露**：注册表工具数 ≥ 阈值（默认 12）时，模型默认工具面只含
   工具目录（`tool_catalog`，名称 + 一句话说明）与 `tool_search`、`code_mode` 三个入口；
   `tool_search(query)` 返回匹配工具的完整定义。遮蔽而非删除（ADR-0015：Manus 模式）——
   工具仍注册、授权面不变，只收窄模型可见定义；
3. **`dilu` config 接线**：默认开（ADR-0015：B 类效率机制默认全开）；
   `DILU_CODE_MODE=off` 显式关闭（关闭后工具面回到逐条全量定义）；
4. **依赖**：workspace 锁定 `rquickjs =0.15.0`（MIT，已本机探针验证构建与 API），
   最小 feature 面；`cargo generate-lockfile` + `cargo deny check`。

## Capabilities

### 修改的 specs

- `specs/code-mode/spec.md`（新能力域）：
  - Requirement 1：JS 沙箱隔离——无文件/网络/宿主直达，逃逸尝试一律失败（负向验收红一次）；
  - Requirement 2：门面同一审批引擎——code mode 内的 call_tool 与普通调用同权限判定，
    拒绝结果回传沙箱；权限只减不增；
  - Requirement 3：资源熔断——内存/栈/超时/调用次数四限默认生效，超限返回可读错误不 panic；
  - Requirement 4：默认开启、显式关闭——`DILU_CODE_MODE=off` 后模型工具面回到逐条全量定义；
  - Requirement 5：tool_search 渐进披露——工具数 ≥ 阈值时默认只见目录 + 检索入口，
    检索命中返回完整定义；工具数低于阈值时全量定义直出（零开销路径）。

## Impact

- 代码：`crates/dilu-core/src/tools/codemode.rs`（新）、`crates/dilu-core/src/tools.rs`
  （catalog/search 遮蔽逻辑）、`crates/dilu/src/config.rs`（接线 + 遮蔽应用）、
  根 `Cargo.toml` + `Cargo.lock`（rquickjs）、`crates/dilu-core/Cargo.toml`；
- 不改：宪法 / GATES 阈值 / 既有工具授权面 / 会话存储；TUI 与 provider 层零接触；
- 验收（ROADMAP M1 :109）：沙箱逃逸负向用例红一次；判尺 1 跑 code mode 开/关对照记录口径。

## Non-goals

- 不做模块加载 / require / ESM import（沙箱内只有单段脚本 + 门面函数）；
- 不做沙箱内异步（Promise 门面同步化：call_tool 直接返回字符串；
  `drain_jobs` 仅用于收尾，不引入 AsyncRuntime）；
- 不做外部插件动态加载（M3）、不做 MCP 工具直通沙箱（工具面走注册表既有定义）；
- 不做 tool_search 的语义/向量检索（ADR-0019 已否决；只做注册表过滤）；
- 不改 12 条底线闸门与 GATES 阈值（本 change 不入底线闸门，单独验收）。
