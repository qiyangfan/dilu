## Review（openspec change `plugin-docs`，只读，未改任何文件）

### 逐条核验表

| # | 检查项 | 结论 | 证据 |
|---|---|---|---|
| 1 | 生成器真启动插件 | **PASS** | `generate_tool_docs` 唯一数据源是 `registry.tool_definitions()`（crates/dilu-core/src/docs_gen.rs，`generate_tool_docs` 函数体）；`tool_definitions` 走 `plugin.capability()` → `tool.definition()` 动态取值（crates/dilu-core/src/plugins.rs:157-164），非手写文本、非编译期常量。注册表由 `RuntimeConfig::build_registry` 注册全部内置工具（crates/dilu/src/config.rs:313-367）。「真启动」语义在 native 架构下落地为「真注册」，与 ADR-0016 决策 1/2（docs/adr/0016-extension-ladder.md:11-16）和 design D1 自洽，D1 还记录了被否决的 proc-macro 备选及理由。 |
| 2 | 漂移即红最严口径 | **PASS** | `check_tool_docs` 先整体字节等值（docs_gen.rs，`if expected == disk_content` 提前返回 Ok），任何字节差（含 CRLF、尾部空行、EOF 换行差异）必红。定位逻辑（section_names/section_bodies）只影响报错名字、不影响红绿：节头漂移按节名报，节头一致正文漂移走 bodies 分支报对工具，缺节报缺失工具名，全部失配退化为 file-level None——只存在「定位降级」，不存在漏报。spec 的两个场景（改描述、缺新工具条目）均有测试覆盖（crates/dilu-core/tests/docs_gen.rs 第三个测试）。报错英文（`tool docs drifted for '{tool}'`），符合铁律 9。 |
| 3 | 确定性输出 | **PASS** | 注册表本身是 BTreeMap（plugins.rs:79），`register` 强制工具名 == descriptor.id（plugins.rs:89-96），遍历序即名字典序；docs_gen 再显式 `sort_by(name)` 兜底（docs_gen.rs 注释「防未来顺序变化」）。schema 用 `serde_json::to_string_pretty`，serde_json 无 preserve_order 特性（根 Cargo.toml:24），对象键按字典序输出，docs/tools.md 实物印证（additionalProperties/properties/required/type 顺序）。乱序注册逐字节一致有测试。 |
| 4 | 生产接线同源 | **PASS（带 P1/P2 发现）** | `tool_docs_command` 用 `RuntimeConfig::from_env_map(真实环境变量)` + `build_registry(&workspace)`（crates/dilu/src/main.rs:47-52），与 TUI 路径（main.rs:31 `current_dir`）同源；用的是不含 MCP 的 `build_registry`，符合 proposal Non-goals 与 D4。但见 Finding 1/2：check 结果依赖本机 API key 和工具面开关环境变量，存在误红场景；`current_dir()` 对 make 门禁无碍（workspace 只被 DelegateTool 用，不影响文档内容）。 |
| 5 | docs/tools.md 是真实生成物 | **PASS（静态核对）** | 18 节工具名+描述与代码 `definition()` 逐条吻合（background.rs:150、process.rs:47、codemode.rs:337、context.rs:211/286/331/392、delegate.rs:204、file.rs:37/84/136、symbol.rs:373、memory.rs:301/315/332、search.rs:35、web.rs:56），「18 tools registered.」与 build_registry 默认面（11 固定 + 4 context + code_mode + web_search + delegate = 18）一致；头注与生成器字符串逐字一致。**限制**：本环境无 shell 工具，无法现场重跑 `generate` 比对字节；静态核对全一致，建议复验时跑 `make tool-docs`（red-record 记录已绿）。 |
| 6 | Makefile 接线 | **PASS（带 P3）** | `check: fmt lint test deny secrets doclink tool-docs spec-check ci-lint`（Makefile:10）含 tool-docs；目标用 `cargo run --quiet -p dilu --locked`（Makefile:33），--locked 符合门禁纪律。但 ci.yml 的 gate job 没跑它（见 Finding 1）；design D5 写「doclink 之前加」，实际排在 doclink 之后（见 Finding 3）。 |
| 7 | 红绿勾稽 | **PASS（tasks.md 除外）** | red-record 的红记录 E0432 指向 tests/docs_gen.rs:7:16，与现文件第 7 行 `use dilu_core::docs_gen::...` 吻合；CLI 红记录的 stderr 文本与 DocsDrift Display + main 的 `dilu: {error}` 前缀逐字吻合。tasks.md 1.1–2.2 实际已完成（测试在、产物在、Makefile 在）但全部未勾选（见 Finding 5）。 |
| 8 | 宪法红线 | **PASS** | docs_gen.rs 与 tests/docs_gen.rs 均无 `unwrap`/`expect`（测试用 `ok_or_else`/`unwrap_or`，连 cfg_attr 放行都不需要）；注释中文且写「为什么」（如「再 sort 一次防未来顺序变化」「CLI 用户可见文本英文（仓库铁律 9）」）；CLI 文本英文；无新增第三方依赖（只用了工作区已有 serde_json）。 |

### Findings

**Finding 1 — P1：门禁只活在本地，GATES 总表未登记，且根因是 check 依赖凭据**
- 位置：.github/workflows/ci.yml:42（gate job 只有 `fmt lint test deny doclink spec-check ci-lint`，无 tool-docs）；GATES.md:26-40 门禁总表无 tool-docs 行，GATES.md:53「明确不装」行写「M0 注册表定型后引入」——触发条件已满足但未迁入总表；crates/dilu/src/config.rs:318（`build_registry` 注册 `build_provider()`，Gemini 分支 `required_key` 缺 key 即错）+ config.rs:447-451。
- 证据链：proposal What Changes 第 2 条写明「供 Makefile 与 **CI** 复用」；GATES.md 头部口径「与 Makefile / CI 同源单源」「红灯必须拦合并」。现状：① CI 抓不到文档漂移；② 就算想加也加不了——`tool-docs check` 在无 `GEMINI_API_KEY` 的环境（如 CI）直接死于配置错误而误红。provider 插件本身不产生 ToolDefinition（tool_definitions 只滤 Tool capability），为文档去构建 provider 是多余且要凭据的。
- 最小修复：`tool_docs_command` 改走免凭据的纯工具注册面（把 build_registry 里 provider 那一行拆出，或提供 docs 专用的默认配置路径）→ GATES.md 总表补一行（命令、阻断面、负向验收指向 red-record）并更新「明确不装」行 → ci.yml gate 加入 tool-docs。

**Finding 2 — P2：check 结果受本机环境变量影响，存在误红/污染入库产物场景**
- 位置：crates/dilu/src/main.rs:48-52（环境变量直透 `from_env_map`）；crates/dilu/src/config.rs:154-157（`DILU_CONTEXT_TOOLS=off` 关 4 个 context 工具、`DILU_CODE_MODE=off` 关 code_mode）。
- 证据链：开发者 shell 里带 `DILU_CONTEXT_TOOLS=off` 时注册面 18→14，与入库的默认面文档不符 → `make check` 误红；反之，若有人在此种环境跑 `generate`，会把非默认面写进 docs/tools.md，污染后所有默认环境的人都误红。
- 最小修复：`tool_docs_command` 构造固定默认变量映射（剥离 `DILU_CONTEXT_TOOLS`/`DILU_CODE_MODE` 等面开关）再建配置；可与 Finding 1 的免凭据修复一次做掉。

**Finding 3 — P3：design D5 与 Makefile 顺序不符**
- design.md D5 写「在 doclink **之前**加」，Makefile:10 实际 tool-docs 在 doclink 之后。无功能差异，改 design 文档或调 Makefile 顺序，二选一。

**Finding 4 — P3：节头一致、仅正文漂移的定位分支无单元测试**
- tests/docs_gen.rs 第三个测试用 `docs.replace("write", "overwrite")`，节头和正文同时变了，走的是 section_names 失配路径；`section_bodies` 分支目前只有 red-record 里 CLI 手工红一次（background_status 描述改 TAMPERED）的口头证据。补一个只改描述文本、不动节头的断言即可。

**Finding 5 — P3：tasks.md 勾选状态与实现不符**
- 1.1–2.2 六项已全部落地（测试、实现、负向验收、子命令、产物+Makefile 接线）但 tasks.md 全是 `- [ ]`。按仓库「诚实：没做就写没做」的同款纪律，做完该勾。3.1 待本评审结论后勾，3.2 未勾符合预期。

### Merge verdict

**BLOCK**（范围很窄）：Finding 1 须在归档（tasks 3.2）前修——按本仓先例（ROADMAP.md:102「评审 P1 生产 attach 缺失返工后归档」），P1 返工后再归档；Finding 2 建议同批修掉。核心实现本身（生成器、字节级 check、确定性、测试、产物）质量过关，返工面只在门禁登记与命令的环境解耦。

---
跳过未查：未实际重跑 `generate` 做字节比对（本环境无 shell，已静态核对全部 18 节）；workspace 测试/clippy/fmt 未复跑（采信自测记录 290 passed）。风险：若 docs/tools.md 与最新代码有静态核对覆盖不到的 schema 细节差异，跑一次 `make tool-docs` 即可暴露。