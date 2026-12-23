# symbol-navigation 设计

## D1 查询口径：同名标识符（AST 层）

ADR-0014 三层栈分工：AST 层给「快而粗」的符号事实，LSP 层（后续）给语义精确。
本 change 口径：定义 = 标识符作为「定义名字」出现（函数/方法/结构体/枚举/
变量声明的 name 子节点）；引用 = 同名标识符的非定义出现。同文件优先；
跨文件用纯 Rust 全文遍历缩候选（与 search_files 同款目录走法），逐候选解析。
输出一律 workspace 相对路径 + 1-based 行列。已知同名口径误报面（LSP 层兜底
前模型可预期）：rust `scoped_identifier`（qualified path 调用判成定义候选）、
python `keyword_argument`（kwargs 名判成定义候选）。

## D2 grammar 与降级

复用 syntax.rs 既有 LANGUAGES 注册表（js/mjs/cjs/py/rs/ts）查询节点时用
同款扩展名→grammar 映射（提取公共函数，消除重复注册）。无注册语言的文件
报 `UnsupportedLanguage` 类型化错误（fail closed，不猜）；工具边界带
`unsupported language: <path>` message。统一 skipped 口径（P1/P2 评审返工后）：
无 grammar、解析破损（has_error，references 路径拒给可能错误的结果）、读失败
/非 UTF-8 三类一律计入 `skipped` 数（透明降级：模型知道哪些文件没查）；
definition 路径保持宽容解析（hint 命中即返回，不整体失败）。

## D3 进程内执行与授权

tree-sitter 解析进程内完成（SyntaxValidator 同款 Mutex<Parser> 模式，共享
一个 Parser 实例不可行——符号查询需要独立 tree；用独立 Parser，Mutex 串行；
进程级 `SHARED_QUERY` LazyLock 复用）。两个工具都走 `ToolAction::ReadFile`
只读授权（查询不写；无 rg 子进程——PATH 方案撤销后零进程）。

## D4 结果上限与稳定性

references 上限 200 条（超出截断 + `truncated: true`）；definition 只回
第一个命中（多命中全列，`candidates` 数组——同名定义跨文件时模型自行判断）。
解析失败（has_error 的文件）：跳过该文件计入 skipped，不整体失败——
与「编辑路径校验」不同，查询要尽量给出部分结果。

## D5 测试（红→绿）

1. 样例 Rust 仓库（测试夹具）：find_definition 命中同文件函数定义（行/列/类别）。
2. 同文件 references：函数被调用 2 处 + 定义 1 处，输出分类正确。
3. 跨文件 definition：A 文件调用、B 文件定义——纯 Rust 候选路径命中。
4. 无 grammar 语言（如 `.md`）报 UnsupportedLanguage。
5. 解析失败的文件跳过（skipped 计数）+ 其余文件结果正常。
6. references 超 200 条截断标记。
7. 只读授权：ReadOnly 档可用（无写授权要求）。

## D6 被否决备选

- 引入 ripgrep crate（`grep-searcher` 系）：依赖面大，deny 白名单要新增一串；
  纯 Rust 遍历已覆盖，零新依赖。
- rg 走 PATH 子进程缩候选（原 D1 方案，实现期撤销）：cap-std `Dir` 不暴露
  系统路径，`current_dir` 不可得；传入系统路径需 ambient 授权面，得不偿失。
  翻转条件：工作区量级大到纯 Rust 遍历成为可测瓶颈时，在工具入口层
  （持系统路径处）恢复 rg 预过滤。
- tree-sitter queries（.scm 查询文件）：表达力强但调试成本高，首版用
  遍历比较（child_by_field_name("name")），够用即止。
- 把符号工具接 LSP：那是下一个 change 的事，不预建。
