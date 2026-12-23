//! `.claude` 只读兼容开关（ADR-0003）：环境变量名唯一定义处。
//!
//! opt-in 默认关；开启后逐目录 `.claude/CLAUDE.md` 作为 AGENTS.md 缺失回退。
//! 只读硬保证：发现路径只读文件，无写操作经过本模块。

/// opt-in 环境变量名；值等于 `1` 时开启 `.claude` 兼容回退。
pub const DILU_COMPAT_CLAUDE_ENV: &str = "DILU_COMPAT_CLAUDE";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_name_is_stable() {
        assert_eq!(DILU_COMPAT_CLAUDE_ENV, "DILU_COMPAT_CLAUDE");
    }
}
