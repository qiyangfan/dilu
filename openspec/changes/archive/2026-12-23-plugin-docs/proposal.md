# plugin-docs：工具文档自动生成强校验门禁

## Why

工具描述是模型选工具的唯一依据，但手工维护的文档会随代码演进漂移——改了工具行为
忘了改描述，模型就拿着过时契约做错事。dsh 的教训（立项报告 §四H）：工具文档必须
由生成器**真启动每个插件**读运行时定义生成，与代码永不漂移；并做成门禁——
漂移注入必须红一次，否则门禁形同虚设（ADR-0016 决策 2、GATES.md 台账条目）。

## What Changes

1. **`dilu-core` 新增 `docs_gen.rs`**：`generate_tool_docs(registry) -> String`——
   遍历注册表**已注册**插件的运行时 `ToolDefinition`（名称 + 描述 + input_schema），
   生成 `docs/tools.md`（含生成器头注：本文件由生成器产出，勿手改）；
2. **门禁双命令**（`dilu` 子命令形态，供 Makefile 与 CI 复用）：
   - `dilu tool-docs generate`：构建生产注册表 → 生成 `docs/tools.md`；
   - `dilu tool-docs check`：重新生成到内存与磁盘文件逐字节比对，不一致即非零退出
     （门禁语义：漂移即红）；
3. **GATES 接线**：`make check` 的 doclink 检查前置加 `tool-docs check`
   （工具注册表已定型：M1 工具面 15+ 定义）；
4. **负向验收**：测试内注入漂移（篡改磁盘文件一处描述）→ check 红（非零退出 +
   明确报哪个工具漂移）→ 复原 → check 绿。

## Capabilities

### 修改的 specs

- `specs/plugin-docs/spec.md`（新能力域）：
  - Requirement 1：生成器真启动插件——文档内容来自运行时 `ToolDefinition`，
    不是手写文本或编译期常量；
  - Requirement 2：漂移即红——磁盘文档与运行时定义不一致时 check 非零退出，
    报告首个漂移工具名；
  - Requirement 3：确定性输出——同一注册表两次生成逐字节一致（排序稳定），
    不因插件注册顺序抖动。

## Non-goals

- 不生成英文/双语版本、不接 mkdocs/网站（文档载体就是仓内 markdown）；
- 不校验 docs/tools.md 以外文件（ADR/README 手写内容不在门禁范围）；
- 不做 MCP 外部工具的文档生成（外部工具定义非编译期事实，延后 MCP 文档化决策）；
- 不改动任何工具行为。

## Impact

- 代码：`crates/dilu-core/src/docs_gen.rs`（新）、`crates/dilu/src/main.rs`（子命令）、
  `docs/tools.md`（生成产物入库）、`Makefile`（check 链）、
  `openspec/specs/plugin-docs/spec.md`（归档时）；
- 门禁：`make check` 新增一环（漂移注入红一次后进台账）。
