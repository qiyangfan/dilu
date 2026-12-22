# 设计：编辑路径 AST 语法校验

## 上下文

ADR-0014 三层编辑栈的第二层。第一层（SHA-256 行锚点）已上线于 `tools/file.rs`；
本 change 只补「写盘前语法校验」，不碰符号索引（M1）与 LSP（M1 opt-in）。

## 选型

**tree-sitter 核心 + 官方 grammar crate（进程内）**，与 ADR-0014 一致：

| 备选 | 结论 |
|---|---|
| tree-sitter + grammar crate | 选中。进程内、error-tolerant、MIT、单二进制友好（C 源码随 crate 编译） |
| 只做括号配对等自研检查 | 否决：误报/漏报都高，ADR-0014 明文否决自研语言分析 |
| LSP 主校验 | 否决：ADR-0014 已明确降为第三层 opt-in |
| 语法破损时警告放行 | 否决：违反「不把破损文件留给后续工具链」的条目语义 |

版本策略：tree-sitter 核心 `0.25` 系；四个 grammar 选与核心兼容的当前稳定版，
一律 `=x.y.z` 精确锁版（AGENTS.md 供应链纪律）。grammar crate 自带 `CSource` 构建，
无需 tree-sitter-cli。

## 结构

- `crates/dilu-core/src/syntax.rs`：
  - `pub struct SyntaxValidator`（惰性初始化 Parser，内部 `Mutex<Parser>`——tree-sitter
    Parser 非 Send 边界用互斥兜住）；
  - `pub fn validate(&self, path: &Path, content: &str) -> Result<(), SyntaxErrorKind>`：
    按扩展名查表 → 无表项放行 `Ok(())` → 命中则解析 → 根节点遍历查 `is_error()` /
    `is_missing()` → 任一命中返回 `Err(SyntaxErrorKind::Parse)`；
  - 语言注册表用静态表（`&[(&str, Language)]`），新增语言加一行，不写分支。
- `tools.rs`：`ToolErrorKind` 增加 `SyntaxInvalid`，Display 文案
  `"edit produced invalid syntax"`（英文对外文本）。
- `tools/file.rs`：`WriteFileTool` / `EditFileTool` 在 `run_authorized` 闭包内、
  `atomic_write` 之前调用校验；`ToolContext` 增加 `syntax_validator: Option<Arc<SyntaxValidator>>`
  （`with_syntax_validator` 构建器，默认 None = 旧行为，测试与未知部署可关）。
- `dilu` 运行时接线：`RuntimeConfig::build_registry` 注入 `SyntaxValidator`（默认开；
  无配置开关——M0 保持最小面，未来有需求再加环境变量）。

## 权衡

- **每次写盘全量解析**：单文件解析毫秒级，M0 体量下不构成瓶颈；增量解析需要
  跨调用维护树状态，复杂度不值，留待有实测数据再议（不为假想需求预建）。
- **校验器放 `ToolContext` 而非工具内**：工具无状态纪律不变；校验器由运行时注入，
  便于测试替换（None 直接跳过）。
- **JSX/TSX 不入首批**：`.tsx` 依赖配置判别，误报风险高；ADR-0014 翻转条款本就允许
  逐语言降级，首批从窄开始。

## 测试先行计划（红→绿）

红：`syntax.rs` 测试模块引用未实现的 `SyntaxValidator`（编译红 =
`unresolved import`/`cannot find`，同 agent-runtime 先例）。
绿后逐场景补齐：好文件通过 / 坏 `.rs` 拒绝 / `edit_file` 破坏 `.py` 拒绝且原文件不变 /
`.txt` 放行 / 注册表命中表；再加 `file.rs` 集成点测试（validator=None 时行为不变）。

## 风险与回退

- grammar 多版本共存：`bans multiple-versions = "warn"` 只警告不拦；锁版时统一到单版本。
- 误报（合法代码被判 ERROR）：翻转条款已备（逐语言降级）；首批四语言均为 tree-sitter
  生态最成熟 grammar，风险低。
- 回退：运行时不注入 validator 即回到现状，无数据迁移。
