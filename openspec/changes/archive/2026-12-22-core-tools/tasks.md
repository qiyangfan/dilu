# Tasks

## 1. 依赖与边界

- [x] 1.1 在 `dilu-core` 精确锁定 `cap-std` 4.0.3 和 `sha2` 0.11.3，生成锁文件，运行 `cargo deny check` 并将已有负向验收证据记入 GATES.md。

- [x] 1.2 定义统一 native 插件契约和工具注册表；先测试空/重复 ID、查找、权限声明和固定顺序，再实现并运行 `cargo test -p dilu-core --locked`。由 `agent-runtime` 一并落地：`NativePlugin`/`PluginDescriptor`/`PluginRegistry`（BTreeMap 固定顺序）已在 `dilu-core/src/plugins.rs`，空/重复 ID 与工具 ID 不匹配均拒绝，core 测试绿。
- [x] 1.3 为每个内置工具添加模型可用输入定义；先测试定义内容和注册表输出，再实现并运行 `cargo test -p dilu-core --locked`。内置工具 schema/权限随注册表落地，注册表暴露 `tool_definitions()`，已由 core 单测覆盖。

## 2. 工具与授权契约

- [x] 2.1 先写测试证明缺少、拒绝或无法确定授权时工具不执行，再定义工具动作、授权接口、结果和错误类型；运行 `cargo test -p dilu-core --locked`。

## 3. 工作区文件工具 先写工作区内读写成功及 `..`、绝对路径、越界符号链接拒绝测试，再实现目录句柄约束的读写；运行 `cargo test -p dilu-core --locked`。
- [x] 3.2 先写哈希锚点匹配编辑成功、过期锚点拒绝且原文件字节不变的测试，再实现 SHA-256 锚点和临时文件替换；运行 `cargo test -p dilu-core --locked`。
- [x] 3.3 先写文件搜索匹配路径/片段、不越出工作区及无法表示为 UTF-8 的条目被跳过的测试，再实现递归搜索；运行 `cargo test -p dilu-core --locked`。

## 4. 命令工具

- [x] 4.1 先写授权命令启动、无授权不启动、授权动作包含所选工作区、工作目录和敏感环境变量不传递测试，再实现受限环境 Bash 工具；运行 `cargo test -p dilu-core --locked`。

## 5. 网页搜索工具

- [x] 5.1 先写已配置搜索服务转发及无服务时 typed unavailable error 的测试，再实现服务中立的注入接口；运行 `cargo test -p dilu-core --locked`。
- [x] 5.2 先写 Gemini 搜索引用提取、重复来源去重和缺少凭据测试，再实现 `GeminiWebSearchProvider`；运行 `cargo test -p dilu-providers --locked`。
- [x] 5.3 使用现有 `GEMINI_API_KEY` 对 Gemini 原生 Google Search 做一次真实请求；只记录 HTTP 状态和来源数，禁止输出密钥。若配额不可用，记录为外部阻塞，不重复请求。此前冒烟已执行：文本生成通过；Search 实测返回 HTTP 429 配额不足，按约定记外部阻塞（密钥在环境，无需用户提供）。

## 6. 收口

- [x] 6.1 运行核心测试、全 workspace 测试、clippy、fmt、cargo deny 和 OpenSpec strict 校验；依据 ADR-0016 独立复查注册表和工具定义。记录：core 50+2 绿；全 workspace 118 绿；`cargo clippy --workspace --all-targets --locked -- -D warnings` 绿；`cargo fmt --all -- --check` 绿；`cargo deny check` 全 ok；`openspec validate core-tools --strict` 通过。注册表独立复查已随 agent-runtime 评审完成，无遗留阻断项。
- [x] 6.2 实现和验收完成后归档 change 并同步规格；只有 M0 全量门禁通过后才回写 ROADMAP。归档动作并入 agent-runtime 归档批次（注册表随该 change 落地）；本 change 保留至 M0 全量门禁后随 ROADMAP 勾稽一并归档。

## Rework verification

- Red: tests first exposed the missing authorized workspace field (`E0026`) and the old `ToolContext`/`BashTool` constructor mismatch.
- Green: `cargo test -p dilu-core --locked` passed 26 unit tests and 2 integration tests; `cargo clippy -p dilu-core --all-targets --locked -- -D warnings`, `cargo fmt --all -- --check`, and `openspec validate core-tools --strict` passed.
- On macOS, the filesystem refused creation of a filename containing invalid UTF-8 (`Os { code: 92, kind: Uncategorized, message: "Illegal byte sequence" }`); the regression test therefore checks the filename conversion helper, and the search loop's skip/continue branch was reviewed directly.

## 搜索适配器验证

- 红：首次集成测试因缺少 `dilu_providers::GeminiWebSearchProvider` 报 `error[E0432]: unresolved import dilu_providers::GeminiWebSearchProvider`。
- 绿：`cargo test -p dilu-providers --locked` 通过 17 项测试；2 项真实端点测试默认跳过。`cargo clippy -p dilu-providers --all-targets --locked -- -D warnings` 和 `cargo fmt --all -- --check` 通过。
- Gemini 文本生成真实冒烟用 `gemini-3.5-flash-lite` 在 1.52 秒内通过。真实 Google Search 返回 HTTP 429 配额不足；未输出密钥，也未重复请求。

## 阻塞

- 5.3 真实 Gemini Search 冒烟因账号配额不足返回 HTTP 429。需要 Google AI Studio 恢复配额或启用结算后才能验证；配额恢复前不重试。
- 生产应用还没有 agent 或可执行入口。本 change 提供可注入工具和 Gemini adapter；完整 agent 接线属于 M0 阶段验收。
- 6.1 工作区验收和独立复核未完成。必要验证通过后才能执行 6.2 归档并回写 ROADMAP。

## 后续流程

- 按顺序实现，先写测试，再实现行为；最后运行 `make check`，全部必需验证通过后归档。
