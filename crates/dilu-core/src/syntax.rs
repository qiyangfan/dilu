use std::path::Path;
use std::sync::Mutex;

use tree_sitter::Parser;
use tree_sitter_javascript::LANGUAGE as JAVASCRIPT;
use tree_sitter_python::LANGUAGE as PYTHON;
use tree_sitter_rust::LANGUAGE as RUST;
use tree_sitter_typescript::LANGUAGE_TYPESCRIPT as TYPESCRIPT;
/// 扩展名 → grammar 静态注册表：命中才解析，未命中放行（ADR-0014 降级纪律）。
/// tsx 不入首批：JSX 语法歧义误报风险高，翻转条款允许逐语言补充。
/// LanguageFn 非 const 可转，静态表存 LanguageFn，运行时再 into Language。
const LANGUAGES: &[(&str, tree_sitter_language::LanguageFn)] = &[
    ("js", JAVASCRIPT),
    ("mjs", JAVASCRIPT),
    ("cjs", JAVASCRIPT),
    ("py", PYTHON),
    ("rs", RUST),
    ("ts", TYPESCRIPT),
];

/// 进程内语法校验器（ADR-0014 第二层）：parse 全文后查 ERROR/MISSING 节点。
/// Parser 非 Sync，用 Mutex 串行化；解析失败按破损处理，不放行。
pub struct SyntaxValidator {
    parser: Mutex<Parser>,
}

impl SyntaxValidator {
    pub fn new() -> Self {
        let mut parser = Parser::new();
        // tree-sitter 0.25 的 Parser::new 不预绑语言，此处无需 set_language；
        // 具体语言在 validate 内按扩展名设置。
        let _ = &mut parser;
        Self {
            parser: Mutex::new(parser),
        }
    }

    /// 按扩展名选择 grammar 校验全文；无注册语言的路径直接放行。
    pub fn validate(&self, path: &Path, content: &str) -> Result<(), SyntaxError> {
        let Some(language) = language_for(path) else {
            return Ok(());
        };
        let mut parser = self
            .parser
            .lock()
            .map_err(|_| SyntaxError::ParseUnavailable)?;
        if parser.set_language(&language).is_err() {
            return Err(SyntaxError::ParseUnavailable);
        }
        let Some(tree) = parser.parse(content, None) else {
            return Err(SyntaxError::ParseUnavailable);
        };
        if tree.root_node().has_error() {
            return Err(SyntaxError::Broken);
        }
        Ok(())
    }
}

impl Default for SyntaxValidator {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum SyntaxError {
    /// 解析结果含 ERROR/MISSING 节点：写盘拒绝。
    Broken,
    /// 解析器不可用（锁中毒 / 语言 ABI 不兼容）：按破损处理，不放行。
    ParseUnavailable,
}

pub(crate) fn language_for(path: &Path) -> Option<tree_sitter::Language> {
    let extension = path.extension()?.to_str()?;
    let lowered = extension.to_ascii_lowercase();
    LANGUAGES
        .iter()
        .find(|(name, _)| *name == lowered.as_str())
        .map(|(_, language)| (*language).into())
}

#[cfg(test)]
mod tests {
    use super::SyntaxValidator;
    use std::path::Path;

    #[test]
    fn complete_rust_source_passes() {
        let validator = SyntaxValidator::new();
        assert_eq!(
            validator.validate(Path::new("main.rs"), "fn main() { let x = 1; }\n"),
            Ok(())
        );
    }

    #[test]
    fn broken_rust_source_is_rejected() {
        let validator = SyntaxValidator::new();
        assert_eq!(
            validator.validate(Path::new("main.rs"), "fn main() { let x = ; }\n"),
            Err(super::SyntaxError::Broken)
        );
    }

    #[test]
    fn broken_python_source_is_rejected() {
        let validator = SyntaxValidator::new();
        assert_eq!(
            validator.validate(Path::new("s.py"), "def f(:\n    return 1\n"),
            Err(super::SyntaxError::Broken)
        );
    }

    #[test]
    fn complete_python_source_passes() {
        let validator = SyntaxValidator::new();
        assert_eq!(
            validator.validate(Path::new("s.py"), "def f():\n    return 1\n"),
            Ok(())
        );
    }

    #[test]
    fn javascript_and_typescript_are_validated() {
        let validator = SyntaxValidator::new();
        assert_eq!(
            validator.validate(Path::new("a.js"), "function f() { return 1; }"),
            Ok(())
        );
        assert_eq!(
            validator.validate(Path::new("a.ts"), "const x: number = 1;"),
            Ok(())
        );
        assert_eq!(
            validator.validate(Path::new("a.ts"), "const x: = ;"),
            Err(super::SyntaxError::Broken)
        );
    }

    #[test]
    fn unregistered_extensions_pass_through() {
        let validator = SyntaxValidator::new();
        let garbage = "((( not a language at all ]]]";
        assert_eq!(validator.validate(Path::new("notes.txt"), garbage), Ok(()));
        assert_eq!(validator.validate(Path::new("Readme"), garbage), Ok(()));
    }

    #[test]
    fn registry_matches_expected_extensions() {
        for name in ["a.rs", "a.py", "a.js", "a.mjs", "a.cjs", "a.ts"] {
            assert!(super::language_for(Path::new(name)).is_some(), "{name}");
        }
        for name in ["a.txt", "a.tsx", "a.json", "a.toml", "rs", "Readme"] {
            assert!(super::language_for(Path::new(name)).is_none(), "{name}");
        }
    }
}
