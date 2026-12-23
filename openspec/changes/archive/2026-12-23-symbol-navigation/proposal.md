# symbol-navigation 提案：符号导航工具（definition / references）

## Why

ROADMAP M1 条目（ROADMAP.md:89-90）：符号导航工具 definition / references
（tree-sitter 符号索引 + ripgrep 兜底；ADR-0014）。现有 search_files 只做
字面文本匹配，模型定位「这个函数在哪定义 / 谁在调用」要多次搜索拼凑；
ADR-0014 三层栈（AST / LSP / 文本）的 AST 层已随 edit-ast-validation 落了
语法校验一半，符号查询另一半未落地。M1 退出判据含 ADR-0014 验收：
「符号导航在样例仓库 definition 命中可用，杀掉 LSP 进程后编辑仍成功（降级
路径红一次）」——本 change 交付 AST 层的 definition/references，为 LSP 试点
（后续 change）提供降级底座。

## What Changes

- `dilu-core` 新增 `symbol.rs`：tree-sitter 符号查询（进程内，无新进程）——
  - `find_definition(path, line, column, symbol)`：在目标文件按扩展名选 grammar
    解析，定位光标处标识符的定义节点（函数/方法/结构体/变量声明的名字节点）。
    策略：先在同文件找定义（查询 `identifier` 定义位置）；同文件未命中时，
    用纯 Rust 全文遍历在工作区缩小候选文件（rg PATH 增强已撤销：cap-std Dir
    无系统路径，见 design D6），再逐个解析定位。
  - `find_references(path, line, column, symbol)`：同 grammar 解析；全文遍历
    与目标标识符同名的引用节点，按「是否定义节点」分类输出。
  - 语法不支持的语言（无注册 grammar）返回类型化错误（降级纪律：报错不猜）。
- 两个工具插件（NativePlugin / 只读权限 ReadWorkspace）：
  - `find_definition`：输入 `symbol`（必填）+ `path`（可选，提示来源文件加速）；
    输出定义文件 / 行 / 列 / 类别。
  - `find_references`：输入 `symbol`（必填）+ `path`（可选）；输出引用列表
    （文件 / 行 / 列，含定义处标记）。上限 200 条防上下文爆炸。
- `ToolAction::ReadFile` 复用（符号查询是只读操作；无新授权动作）。
- 注册进 PluginRegistry（工具定义随 registry 暴露给模型）。

## Non-goals / Out of Scope

- LSP 适配器缝与 rust-analyzer 试点——单独 change（ROADMAP M1 下一条）；
  本 change 是其降级底座，不写任何 LSP 代码。
- 跨文件精确作用域解析（类型推导 / import 解析）——AST 层按「同名标识符」
  口径，语义精度交给 LSP 层；文档明示口径。
- tsx / 其他语言 grammar——沿用 syntax.rs 既有注册表口径，翻转条款逐语言补充。
- 重命名 / 移动重构——写操作，不在本 change。

## Impact

- 规格：`openspec/specs/symbol-navigation/spec.md`（新能力域）。
- 代码：`crates/dilu-core/src/symbol.rs`（新）+ `lib.rs` 导出 + `plugins.rs`
  注册（或由 registry 装配处注册）；无新依赖（tree-sitter 已在 workspace，
  ripgrep 走 PATH 进程调用不引 crate）。
- 兼容：纯新增工具，既有工具零改动。
- 测试：测试先行（红→绿）；样例仓库 definition 命中（ADR-0014 验收面）+
  降级路径（无 grammar 语言报错）。
