//! 符号查询（ADR-0014 AST 层）：definition / references，同名标识符口径。
//!
//! 同文件优先；跨文件用纯 Rust 全文遍历缩候选（rg PATH 增强已撤销：
//! cap-std Dir 无系统路径，见 design D6）再逐个解析。无注册 grammar 报
//! UnsupportedLanguage（fail closed）；无 grammar / 破损 / 读失败文件一律
//! 计入 skipped（部分结果优先）。只读操作，零写入。

use std::path::{Path, PathBuf};

use cap_std::fs::Dir;
use std::sync::Mutex;

use serde_json::{Value, json};
use tree_sitter::Parser;

use crate::ToolDefinition;
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::syntax;
use crate::tools::read_policy::enforce_read_policy;
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

/// references 硬上限（防上下文爆炸，design D4）。
pub const MAX_REFERENCES: usize = 200;

/// 符号查询器：独立 Parser（SyntaxValidator 的实例不共享 tree）。
pub struct SymbolQuery {
    parser: Mutex<Parser>,
}

/// LSP 前置缝（ADR-0014 三层栈）：definition/references 先问语义层，
/// 崩溃/超时/未配置静默降级 AST 层，结果带 source 标注。
/// dilu-core 不持有进程：实现方（dilu-lsp）经 Arc 注入工具上下文。
pub trait SymbolNavigationEnhancer: Send + Sync {
    /// 语义层 definition 查询；`Err` = 不可用（工具缝降级 AST，不报错）。
    fn find_definition(
        &self,
        workspace_root: &Path,
        hint: Option<&Path>,
        symbol: &str,
    ) -> Result<Option<DefinitionHit>, SymbolError>;

    /// 语义层 references 查询；`Err` = 不可用（同上）。
    fn find_references(
        &self,
        workspace_root: &Path,
        hint: Option<&Path>,
        symbol: &str,
    ) -> Result<ReferenceReport, SymbolError>;
}

#[derive(Debug, Eq, PartialEq)]
pub enum SymbolError {
    /// LSP 层不可用（未配置/崩溃/超时；工具缝据此降级 AST）。
    Unavailable,
    /// 目标文件无注册 grammar：报错不猜（降级纪律）。
    UnsupportedLanguage,
    /// 解析结果含 ERROR/MISSING 节点：结果不可信，references 按 skip 计。
    Broken,
    /// 解析器不可用（锁中毒 / 语言 ABI 不兼容）。
    ParseUnavailable,
    /// workspace IO 失败。
    Io,
}

/// 定义命中：文件 + 1-based 行列 + 定义类别（函数/结构体等父节点类型名）。
#[derive(Debug, Eq, PartialEq)]
pub struct DefinitionHit {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub kind: String,
}

/// 引用命中：文件 + 1-based 行列 + 是否定义处。
#[derive(Debug, Eq, PartialEq)]
pub struct ReferenceHit {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub is_definition: bool,
}

/// 跨文件引用结果：命中 + 跳过文件数 + 截断标记。
#[derive(Debug, Eq, PartialEq)]
pub struct ReferenceReport {
    pub hits: Vec<ReferenceHit>,
    pub skipped: usize,
    pub truncated: bool,
}

impl SymbolQuery {
    pub fn new() -> Self {
        Self {
            parser: Mutex::new(Parser::new()),
        }
    }

    /// 同文件定义查找：光标处标识符的定义节点；未命中回 None。
    pub fn definition_in_file(
        &self,
        path: &Path,
        content: &str,
        symbol: &str,
    ) -> Result<Option<DefinitionHit>, SymbolError> {
        let tree = self.parse(path, content)?;
        let root = tree.root_node();
        let mut result = None;
        visit_nodes(root, &mut |node| {
            if result.is_some() {
                return;
            }
            // 定义名字 = 父节点的 "name" 字段子节点且文本等于目标符号。
            if node.kind() == "identifier"
                && let Some(parent) = node.parent()
                && let Some(name_field) = parent.child_by_field_name("name")
                && name_field.id() == node.id()
            {
                let text = node.utf8_text(content.as_bytes()).unwrap_or("");
                if text == symbol {
                    result = Some(DefinitionHit {
                        path: path.to_path_buf(),
                        line: node.start_position().row + 1,
                        column: node.start_position().column + 1,
                        kind: parent.kind().to_owned(),
                    });
                }
            }
        });
        Ok(result)
    }

    /// 同文件引用查找：同名标识符全出现，按是否定义处分类。
    /// 破损文件（has_error）拒绝给出可能错误的结果，由上层计 skip。
    pub fn references_in_file(
        &self,
        path: &Path,
        content: &str,
        symbol: &str,
    ) -> Result<Vec<ReferenceHit>, SymbolError> {
        let tree = self.parse(path, content)?;
        if tree.root_node().has_error() {
            return Err(SymbolError::Broken);
        }
        let root = tree.root_node();
        let mut hits = Vec::new();
        visit_nodes(root, &mut |node| {
            if node.kind() != "identifier" {
                return;
            }
            let text = node.utf8_text(content.as_bytes()).unwrap_or("");
            if text != symbol {
                return;
            }
            let is_definition = node
                .parent()
                .and_then(|parent| parent.child_by_field_name("name"))
                .is_some_and(|child| child.id() == node.id());
            hits.push(ReferenceHit {
                path: path.to_path_buf(),
                line: node.start_position().row + 1,
                column: node.start_position().column + 1,
                is_definition,
            });
        });
        Ok(hits)
    }

    fn parse(&self, path: &Path, content: &str) -> Result<tree_sitter::Tree, SymbolError> {
        let Some(language) = syntax::language_for(path) else {
            return Err(SymbolError::UnsupportedLanguage);
        };
        let mut parser = self
            .parser
            .lock()
            .map_err(|_| SymbolError::ParseUnavailable)?;
        parser
            .set_language(&language)
            .map_err(|_| SymbolError::ParseUnavailable)?;
        parser
            .parse(content, None)
            .ok_or(SymbolError::ParseUnavailable)
    }
}

impl Default for SymbolQuery {
    fn default() -> Self {
        Self::new()
    }
}

/// 朴素先序递归遍历（符号量级小，无需游标优化）。
fn visit_nodes<'a>(node: tree_sitter::Node<'a>, visit: &mut dyn FnMut(tree_sitter::Node<'a>)) {
    visit(node);
    let mut child = node.child(0);
    while let Some(current) = child {
        visit_nodes(current, visit);
        child = current.next_sibling();
    }
}

/// 工作区符号查询：同文件未命中时缩候选逐个解析（D1/D2）。
/// 读禁区对通用读路径一致生效（P2-6）：hint 与候选逐文件问询策略，
/// 命中禁区不读取、不回显（与 search_files 同口径）。
pub(crate) fn find_definition_in_workspace(
    query: &SymbolQuery,
    workspace: &Dir,
    hint: Option<&Path>,
    symbol: &str,
    policy: &crate::tools::read_policy::ReadPolicy,
) -> Result<Vec<DefinitionHit>, SymbolError> {
    use crate::tools::read_policy::DenyDecision;
    // hint 文件优先。
    if let Some(hint) = hint
        && workspace_file_is_regular(workspace, hint)
        && policy.is_denied_in_workspace(workspace, hint) == DenyDecision::Allowed
        && let Some(content) = read_workspace_file(workspace, hint)
        && let Some(hit) = query.definition_in_file(hint, &content, symbol)?
    {
        return Ok(vec![hit]);
    }
    let mut hits = Vec::new();
    for path in candidate_files(workspace, hint) {
        if !workspace_file_is_regular(workspace, &path)
            || policy.is_denied_in_workspace(workspace, &path) != DenyDecision::Allowed
        {
            continue;
        }
        let Some(content) = read_workspace_file(workspace, &path) else {
            continue;
        };
        if let Ok(Some(hit)) = query.definition_in_file(&path, &content, symbol) {
            hits.push(hit);
        }
    }
    Ok(hits)
}

/// 工作区引用查询：候选文件逐个解析，解析失败跳过计 skipped；上限截断（D4）。
/// 读禁区对通用读路径一致生效（P2-6）：hint 与候选逐文件问询策略，命中
/// 禁区只计 skipped 不回显路径（与 search_files 同口径）。
pub(crate) fn find_references_in_workspace(
    query: &SymbolQuery,
    workspace: &Dir,
    hint: Option<&Path>,
    symbol: &str,
    policy: &crate::tools::read_policy::ReadPolicy,
) -> Result<ReferenceReport, SymbolError> {
    use crate::tools::read_policy::DenyDecision;
    let mut hits = Vec::new();
    let mut skipped = 0usize;
    let mut truncated = false;
    let candidates = candidate_files(workspace, hint);
    for path in candidates {
        if hits.len() >= MAX_REFERENCES {
            truncated = true;
            break;
        }
        if !workspace_file_is_regular(workspace, &path)
            || policy.is_denied_in_workspace(workspace, &path) != DenyDecision::Allowed
        {
            skipped += 1;
            continue;
        }
        let Some(content) = read_workspace_file(workspace, &path) else {
            skipped += 1;
            continue;
        };
        match query.references_in_file(&path, &content, symbol) {
            Ok(mut file_hits) => {
                hits.append(&mut file_hits);
            }
            Err(SymbolError::UnsupportedLanguage) | Err(SymbolError::Broken) => {
                // 无 grammar / 破损文件计入 skipped（design D2 口径：跳过要透明）。
                skipped += 1;
            }
            Err(_) => skipped += 1,
        }
    }
    if hits.len() > MAX_REFERENCES {
        hits.truncate(MAX_REFERENCES);
        truncated = true;
    }
    Ok(ReferenceReport {
        hits,
        skipped,
        truncated,
    })
}

/// 候选文件：hint 之外，ripgrep 可用走 `rg -l --fixed-strings`；
/// 否则纯 Rust 全文遍历（与 search_files 同款目录走法）。排序保证确定性。
fn candidate_files(workspace: &Dir, hint: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    collect_text_files(workspace, Path::new(""), &mut candidates);
    candidates.retain(|path| Some(path.as_path()) != hint);
    // 纯 Rust 全文遍历（rg PATH 增强已撤销，见 design D6）；量级由
    // collect_text_files 的目录排除控制。
    candidates.sort();
    candidates
}

/// cap-std 读文件为 UTF-8 文本（失败返回 None，调用方按跳过/继续处理）。
fn read_workspace_file(workspace: &Dir, path: &Path) -> Option<String> {
    if !workspace_file_is_regular(workspace, path) {
        return None;
    }
    let mut file = workspace.open(path).ok()?;
    let mut buffer = String::new();
    use std::io::Read;
    file.read_to_string(&mut buffer).ok()?;
    Some(buffer)
}

fn workspace_file_is_regular(workspace: &Dir, path: &Path) -> bool {
    workspace
        .symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file())
}

/// 递归收集文本文件（跳过隐藏目录与 .git / target）。
fn collect_text_files(directory: &Dir, prefix: &Path, out: &mut Vec<PathBuf>) {
    let read_point = if prefix.as_os_str().is_empty() {
        Path::new(".")
    } else {
        prefix
    };
    let Ok(entries) = directory.read_dir(read_point) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(|entry| entry.ok()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        let rel = prefix.join(name);
        match entry.file_type() {
            Ok(file_type) if file_type.is_dir() => collect_text_files(directory, &rel, out),
            Ok(file_type) if file_type.is_file() => out.push(rel),
            _ => {}
        }
    }
}

/// 共享查询器（Mutex<Parser> 进程内串行，工具间复用）。
pub static SHARED_QUERY: std::sync::LazyLock<SymbolQuery> =
    std::sync::LazyLock::new(SymbolQuery::new);

fn input_symbol(input: &Value) -> Result<String, ToolError> {
    input
        .get("symbol")
        .and_then(Value::as_str)
        .filter(|symbol| !symbol.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))
}

/// 错误消息用的文件标签（无 hint 时泛指工作区查询）。
fn symbol_file_label(hint: Option<&Path>) -> String {
    hint.map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| "workspace query".to_owned())
}

fn input_hint(input: &Value) -> Option<PathBuf> {
    input
        .get("path")
        .and_then(Value::as_str)
        .filter(|path| !path.trim().is_empty())
        .map(PathBuf::from)
}

/// find_definition 工具：只读（ReadFile 授权面）。
pub struct FindDefinitionTool;

impl NativePlugin for FindDefinitionTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "find_definition",
            permissions: &[PluginPermission::ReadWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for FindDefinitionTool {
    fn name(&self) -> &'static str {
        "find_definition"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "Find where a symbol is defined, in the hinted file first and then across the workspace (same-name AST matching)."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "symbol": {"type": "string", "minLength": 1, "description": "Identifier to locate"},
                    "path": {"type": "string", "description": "Optional workspace-relative file hint to search first"}
                },
                "required": ["symbol"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        // 候选收集与逐文件读取都经 read_policy 把关（P2-6），外显动作锚在
        // hint 文件的 ReadFile 授权面（与旧 execute 内构建同源）。
        let hint = input_hint(input);
        Some(ToolAction::ReadFile {
            path: hint.unwrap_or_default(),
        })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let symbol = input_symbol(input)?;
        let hint = input_hint(input);
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            // 读禁区对通用读路径一致生效（P2-6）：策略损坏全拒（与
            // search_files 同口径 fail closed），候选读取前逐文件问询策略。
            let policy = context.read_policy();
            if policy.is_poisoned() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message(crate::tools::read_policy::POISONED_POLICY_MESSAGE.to_owned()));
            }
            if let Some(path) = hint.as_deref() {
                enforce_read_policy(context, &action, path)?;
            }
            // LSP 前置缝（spec lsp-bridge）：命中标 source=lsp；不可用/未配置
            // 静默降级 AST（结果仍带 source=ast，透明不猜）。
            let lsp_hit = match context
                .symbol_enhancer()
                .map(|enhancer| {
                    enhancer.find_definition(context.workspace_path(), hint.as_deref(), &symbol)
                })
                .transpose()
            {
                Ok(inner) => inner.flatten(),
                Err(_) => None,
            };
            if let Some(hit) = lsp_hit {
                return Ok(json!({
                    "source": "lsp",
                    "candidates": [{
                        "path": hit.path.to_string_lossy(),
                        "line": hit.line,
                        "column": hit.column,
                        "kind": hit.kind,
                    }]
                }));
            }
            let hits = find_definition_in_workspace(
                &SHARED_QUERY,
                context.workspace(),
                hint.as_deref(),
                &symbol,
                policy,
            )
            .map_err(|error| match error {
                SymbolError::UnsupportedLanguage => ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message(format!(
                        "unsupported language: {}",
                        symbol_file_label(hint.as_deref())
                    )),
                _ => ToolError::new(ToolErrorKind::Io),
            })?;
            Ok(json!({
                "source": "ast",
                "candidates": hits.iter().map(|hit| json!({
                    "path": hit.path.to_string_lossy(),
                    "line": hit.line,
                    "column": hit.column,
                    "kind": hit.kind,
                })).collect::<Vec<_>>()
            }))
        })
    }
}

/// find_references 工具：只读（ReadFile 授权面）。
pub struct FindReferencesTool;

impl NativePlugin for FindReferencesTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "find_references",
            permissions: &[PluginPermission::ReadWorkspace],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for FindReferencesTool {
    fn name(&self) -> &'static str {
        "find_references"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name().to_owned(),
            description: "List occurrences of a symbol across the workspace, marking definitions, skipping unparseable files, capped at 200 results."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "symbol": {"type": "string", "minLength": 1, "description": "Identifier to find references for"},
                    "path": {"type": "string", "description": "Optional workspace-relative file hint to search first"}
                },
                "required": ["symbol"],
                "additionalProperties": false
            }),
        }
    }
    fn action(&self, input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        let hint = input_hint(input);
        Some(ToolAction::ReadFile {
            path: hint.unwrap_or_default(),
        })
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        let symbol = input_symbol(input)?;
        let hint = input_hint(input);
        // 动作单源（收敛B）：复用 action() 推导，execute 内不再留第二份构建。
        let action = self
            .action(input, context)
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;

        context.run_authorized(&action, || {
            // 读禁区对通用读路径一致生效（P2-6）：策略损坏全拒（与
            // search_files 同口径 fail closed），候选读取前逐文件问询策略。
            let policy = context.read_policy();
            if policy.is_poisoned() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput)
                    .with_message(crate::tools::read_policy::POISONED_POLICY_MESSAGE.to_owned()));
            }
            if let Some(path) = hint.as_deref() {
                enforce_read_policy(context, &action, path)?;
            }
            // LSP 前置缝同 find_definition：命中 source=lsp，否则降级 AST。
            let lsp_report = context
                .symbol_enhancer()
                .map(|enhancer| {
                    enhancer.find_references(context.workspace_path(), hint.as_deref(), &symbol)
                })
                .transpose()
                .ok()
                .flatten();
            if let Some(report) = lsp_report {
                return Ok(json!({
                    "source": "lsp",
                    "references": report.hits.iter().map(|hit| json!({
                        "path": hit.path.to_string_lossy(),
                        "line": hit.line,
                        "column": hit.column,
                        "is_definition": hit.is_definition,
                    })).collect::<Vec<_>>(),
                    "skipped": report.skipped,
                    "truncated": report.truncated,
                }));
            }
            let report = find_references_in_workspace(
                &SHARED_QUERY,
                context.workspace(),
                hint.as_deref(),
                &symbol,
                policy,
            )
            .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
            Ok(json!({
                "source": "ast",
                "references": report.hits.iter().map(|hit| json!({
                    "path": hit.path.to_string_lossy(),
                    "line": hit.line,
                    "column": hit.column,
                    "is_definition": hit.is_definition,
                })).collect::<Vec<_>>(),
                "skipped": report.skipped,
                "truncated": report.truncated,
            }))
        })
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
mod tests {
    use super::*;

    const RUST_SAMPLE: &str = r#"
fn greet(name: &str) -> String {
    format!("hello {name}")
}

fn main() {
    let message = greet("world");
    println!("{message}");
}
"#;

    fn sample() -> SymbolQuery {
        SymbolQuery::new()
    }

    /// D5-1：同文件函数定义命中（行/列/类别）。
    #[test]
    fn definition_in_file_finds_function() {
        let query = sample();
        let hit = query
            .definition_in_file(Path::new("sample.rs"), RUST_SAMPLE, "greet")
            .expect("parse");
        let hit = hit.expect("greet is defined in file");
        assert_eq!(hit.line, 2);
        assert_eq!(hit.kind, "function_item");
    }

    /// D5-2：同文件 references：定义 1 处 + 调用 1 处，分类正确。
    #[test]
    fn references_in_file_classify_definitions_and_calls() {
        let query = sample();
        let hits = query
            .references_in_file(Path::new("sample.rs"), RUST_SAMPLE, "greet")
            .expect("parse");
        let definitions = hits.iter().filter(|hit| hit.is_definition).count();
        let calls = hits.iter().filter(|hit| !hit.is_definition).count();
        assert_eq!(definitions, 1);
        assert_eq!(calls, 1);
        assert_eq!(
            hits.iter()
                .find(|hit| !hit.is_definition)
                .map(|hit| hit.line),
            Some(7)
        );
    }

    /// D5-4：无 grammar 语言报 UnsupportedLanguage。
    #[test]
    fn unsupported_language_is_typed_error() {
        let query = sample();
        let error = query
            .definition_in_file(Path::new("notes.md"), "# hello", "hello")
            .expect_err("markdown has no grammar");
        assert_eq!(error, SymbolError::UnsupportedLanguage);
    }

    /// D5-3：跨文件 definition——A 文件调用、B 文件定义。
    #[test]
    fn workspace_definition_finds_across_files() {
        let root = std::env::temp_dir().join(format!("dilu-sym-def-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("src")).expect("mkdir");
        std::fs::write(
            root.join("src/caller.rs"),
            "mod util;\nfn run() { util::helper(); }\n",
        )
        .expect("write");
        std::fs::write(root.join("src/util.rs"), "pub fn helper() -> u32 { 1 }\n").expect("write");
        let workspace =
            cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).expect("open");

        let query = sample();
        let policy = crate::tools::read_policy::ReadPolicy::load(&workspace);
        let hits = find_definition_in_workspace(&query, &workspace, None, "helper", &policy)
            .expect("query");
        // 同名口径（design D1）：caller.rs 的字段名命中也算候选——按路径排序全列，
        // 定义文件在候选中即视为命中。
        assert!(
            hits.iter()
                .any(|hit| hit.path == Path::new("src/util.rs") && hit.line == 1),
            "definition file must appear among candidates: {:?}",
            hits
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// D5-5：解析失败的文件跳过计 skipped，其余正常。
    #[test]
    fn references_report_skips_broken_files() {
        let root = std::env::temp_dir().join(format!("dilu-sym-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("mkdir");
        std::fs::write(
            root.join("good.rs"),
            "fn used() {}\nfn main() { used(); }\n",
        )
        .expect("write");
        std::fs::write(root.join("broken.rs"), "fn oops( {\n").expect("write");
        let workspace =
            cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).expect("open");

        let query = sample();
        let policy = crate::tools::read_policy::ReadPolicy::load(&workspace);
        let report =
            find_references_in_workspace(&query, &workspace, None, "used", &policy).expect("query");
        assert_eq!(report.hits.len(), 2);
        assert_eq!(report.skipped, 1, "broken file must be counted as skipped");
        assert!(!report.truncated);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// D5-6：超过 200 条截断并带标记。
    #[test]
    fn references_report_truncates_at_cap() {
        let root = std::env::temp_dir().join(format!("dilu-sym-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("mkdir");
        // 一个文件 250 次同名引用。
        let mut content = String::from("fn spam() {}\nfn main() {\n");
        for _ in 0..250 {
            content.push_str("    spam();\n");
        }
        content.push_str("}\n");
        std::fs::write(root.join("big.rs"), content).expect("write");
        let workspace =
            cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).expect("open");

        let query = sample();
        let policy = crate::tools::read_policy::ReadPolicy::load(&workspace);
        let report =
            find_references_in_workspace(&query, &workspace, None, "spam", &policy).expect("query");
        assert_eq!(report.hits.len(), MAX_REFERENCES);
        assert!(report.truncated);
        let _ = std::fs::remove_dir_all(&root);
    }
    /// 读禁区对符号查询一致生效（P2-6）：凭据形态文件即使可解析为源码也
    /// 不进候选，命中只计 skipped 不回显路径；策略损坏时全拒（与
    /// search_files 同口径 fail closed）。旧实现候选收集/逐文件读取完全
    /// 不问 read_policy，凭据路径被读入且路径名随命中回显。
    #[test]
    fn symbol_tool_respects_read_policy_zones() -> Result<(), Box<dyn std::error::Error>> {
        struct AllowAll;
        impl crate::tools::ToolAuthorizer for AllowAll {
            fn authorize(
                &self,
                _: &crate::tools::ToolAction,
            ) -> crate::tools::AuthorizationDecision {
                crate::tools::AuthorizationDecision::Allowed
            }
        }

        let root = std::env::temp_dir().join(format!("dilu-sym-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("keys"))?;
        std::fs::write(
            root.join("main.rs"),
            "fn probe_sym() {}\nfn main() { probe_sym(); }\n",
        )?;
        std::fs::write(root.join("keys/id_rsa.rs"), "fn probe_sym() {}\n")?;
        let context = ToolContext::new(&root, std::sync::Arc::new(AllowAll))?;

        let report = FindReferencesTool.execute(&json!({"symbol": "probe_sym"}), &context)?;
        let paths: Vec<String> = report["references"]
            .as_array()
            .expect("references array")
            .iter()
            .filter_map(|hit| hit["path"].as_str().map(str::to_owned))
            .collect();
        assert!(
            !paths.iter().any(|path| path.contains("id_rsa")),
            "denied file must not leak into hits: {paths:?}"
        );
        assert_eq!(
            report["skipped"],
            json!(1),
            "denied file counts as skipped: {report}"
        );

        // 策略损坏：新建 context 重装策略 → 全拒。
        std::fs::create_dir_all(root.join(".dilu"))?;
        std::fs::write(root.join(".dilu/read-policy.json"), "{oops")?;
        let poisoned_context = ToolContext::new(&root, std::sync::Arc::new(AllowAll))?;
        let poisoned =
            FindReferencesTool.execute(&json!({"symbol": "probe_sym"}), &poisoned_context);
        let Err(error) = poisoned else {
            return Err("poisoned policy must deny symbol queries".into());
        };
        assert!(
            error.to_string().contains("read policy is corrupted"),
            "poison message expected: {error}"
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symbol_candidates_skip_symlink_aliases_to_reserved_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("dilu-sym-symlink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join(".dilu/memory"))?;
        std::fs::write(
            root.join(".dilu/memory/secret.rs"),
            "fn hidden_probe() {}\n",
        )?;
        std::os::unix::fs::symlink(".dilu/memory/secret.rs", root.join("alias.rs"))?;
        std::fs::write(root.join("visible.rs"), "fn visible_probe() {}\n")?;
        let workspace = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        let policy = crate::tools::read_policy::ReadPolicy::load(&workspace);

        let paths = candidate_files(&workspace, None);
        assert_eq!(paths, vec![PathBuf::from("visible.rs")]);
        let hits = find_definition_in_workspace(
            &sample(),
            &workspace,
            Some(Path::new("alias.rs")),
            "hidden_probe",
            &policy,
        )
        .map_err(|error| std::io::Error::other(format!("symbol lookup failed: {error:?}")))?;
        assert!(
            hits.is_empty(),
            "symlink hint must not read protected source"
        );
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
