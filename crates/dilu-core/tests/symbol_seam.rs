//! lsp-bridge 工具缝测试（dilu-core symbol 工具的 LSP 前置缝 + 降级标注）。
//!
//! 红阶段：`SymbolNavigationEnhancer` trait 尚未存在，编译失败即红。
//! 绿阶段：用假 enhancer（不依赖真 LSP 进程）验证工具缝三件事：
//! 1. enhancer 命中 → source: "lsp"；
//! 2. enhancer 不可用（Err）→ 静默降级 AST → source: "ast"；
//! 3. enhancer 未配置（None）→ 纯 AST → source: "ast"。

#![allow(clippy::unwrap_used, clippy::expect_used)] // 集成测试豁免（GATES 测试口径）

use std::path::{Path, PathBuf};

use dilu_core::symbol::{
    DefinitionHit, FindDefinitionTool, ReferenceReport, SymbolError, SymbolNavigationEnhancer,
};
use dilu_core::tools::{ApplicationAuthorizer, PermissionTier, Tool, ToolContext};
use serde_json::json;

/// 假 enhancer：可配置为命中 lsp / 报不可用。
struct FakeEnhancer {
    definition: Result<Option<DefinitionHit>, SymbolError>,
}

impl SymbolNavigationEnhancer for FakeEnhancer {
    fn find_definition(
        &self,
        _workspace_root: &Path,
        _hint: Option<&Path>,
        _symbol: &str,
    ) -> Result<Option<DefinitionHit>, SymbolError> {
        match &self.definition {
            Ok(Some(hit)) => Ok(Some(DefinitionHit {
                path: hit.path.clone(),
                line: hit.line,
                column: hit.column,
                kind: hit.kind.clone(),
            })),
            Ok(None) => Ok(None),
            Err(_) => Err(SymbolError::Unavailable),
        }
    }

    fn find_references(
        &self,
        _workspace_root: &Path,
        _hint: Option<&Path>,
        _symbol: &str,
    ) -> Result<ReferenceReport, SymbolError> {
        Err(SymbolError::Unavailable)
    }
}

/// 临时工作区：一个 rust 文件 + 一个调用点。
fn workspace_fixture(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("dilu-lsp-seam-{}-{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    std::fs::write(
        root.join("main.rs"),
        "fn greet(name: &str) -> String {\n    format!(\"hello {name}\")\n}\n\nfn main() {\n    let message = greet(\"world\");\n    let _ = message;\n}\n",
    )
    .expect("write");
    root
}

/// 构造挂了 enhancer 的工具上下文（泄漏 authorizer 换 'static 借用）。
fn context_with(
    root: &Path,
    enhancer: Option<std::sync::Arc<dyn SymbolNavigationEnhancer>>,
) -> dilu_core::tools::ToolContext<'static> {
    let authorizer: &'static ApplicationAuthorizer = Box::leak(Box::new(
        ApplicationAuthorizer::new(PermissionTier::ReadOnly),
    ));
    let root: &'static Path = Box::leak(root.to_path_buf().into_boxed_path());
    let builder = ToolContext::build(root, authorizer);
    let builder = match enhancer {
        Some(enhancer) => builder.with_symbol_enhancer(enhancer),
        None => builder,
    };
    builder.finish().expect("context")
}

#[test]
fn enhancer_hit_marks_source_lsp() {
    let root = workspace_fixture("lsp-hit");
    let enhancer: std::sync::Arc<dyn SymbolNavigationEnhancer> =
        std::sync::Arc::new(FakeEnhancer {
            definition: Ok(Some(DefinitionHit {
                path: PathBuf::from("src/lsp-greet.rs"),
                line: 7,
                column: 7,
                kind: "lsp".to_owned(),
            })),
        });
    let context = context_with(&root, Some(enhancer));
    let output = FindDefinitionTool
        .execute(&json!({"symbol": "greet"}), &context)
        .expect("tool succeeds");
    assert_eq!(output["source"], json!("lsp"));
    assert_eq!(output["candidates"][0]["path"], json!("src/lsp-greet.rs"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn enhancer_unavailable_degrades_to_ast() {
    let root = workspace_fixture("degrade");
    let enhancer: std::sync::Arc<dyn SymbolNavigationEnhancer> =
        std::sync::Arc::new(FakeEnhancer {
            definition: Err(SymbolError::Unavailable),
        });
    let context = context_with(&root, Some(enhancer));
    let output = FindDefinitionTool
        .execute(&json!({"symbol": "greet"}), &context)
        .expect("tool succeeds after degradation");
    assert_eq!(output["source"], json!("ast"));
    let candidates = output["candidates"].as_array().expect("candidates array");
    assert!(
        candidates
            .iter()
            .any(|c| c["path"] == json!("main.rs") && c["line"] == json!(1)),
        "AST layer must answer: {output}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn no_enhancer_answers_pure_ast() {
    let root = workspace_fixture("none");
    let context = context_with(&root, None);
    let output = FindDefinitionTool
        .execute(&json!({"symbol": "greet"}), &context)
        .expect("tool succeeds");
    assert_eq!(output["source"], json!("ast"));
    let _ = std::fs::remove_dir_all(&root);
}

/// references 工具同样带 source 标注（降级路径 spec 场景）。
#[test]
fn references_tool_marks_source_ast_when_enhancer_fails() {
    let root = workspace_fixture("refs");
    let enhancer: std::sync::Arc<dyn SymbolNavigationEnhancer> =
        std::sync::Arc::new(FakeEnhancer {
            definition: Err(SymbolError::Unavailable),
        });
    let context = context_with(&root, Some(enhancer));
    let output = dilu_core::symbol::FindReferencesTool
        .execute(&json!({"symbol": "greet"}), &context)
        .expect("tool succeeds");
    assert_eq!(output["source"], json!("ast"));
    assert!(output["references"].as_array().expect("refs").len() >= 2);
    let _ = std::fs::remove_dir_all(&root);
}
