//! 项目指令发现：逐目录收集 AGENTS.md（含 `.claude` 只读兼容回退，opt-in）。
//!
//! 纪律（ADR-0003）：兼容面只读、永不写 `.claude`；永不读用户级目录——本模块
//! 只遍历仓库内路径，物理上到不了 `~`。单文件截断 64 KiB，超大文件不拖垮上下文。

use std::io::Read;
use std::path::{Path, PathBuf};

/// 测试专用自增计数器，保证临时目录唯一（与 agent.rs 同模式，不引新依赖）。
#[cfg(test)]
static NEXT_INSTRUCTION_DIR: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 单份指令文件的大小上限；超出截断并加标记（design D3）。
const MAX_INSTRUCTION_FILE_BYTES: usize = 64 * 1024;

const TRUNCATION_MARKER: &str = "\n[truncated]";

/// 收集仓库内逐目录项目指令，根优先、越深越后，段间双换行。
///
/// `compat_env` 传 `DILU_COMPAT_CLAUDE` 的值（`Some("1")` 开启 `.claude` 回退）。
/// 仓库边界 = 向上最近的含 `.git` 的祖先；找不到则以 workspace 为界。
pub fn collect_project_instructions(
    workspace: &Path,
    compat_env: Option<&str>,
) -> std::io::Result<String> {
    collect_project_instructions_with_sources(workspace, compat_env).map(|loaded| loaded.text)
}

/// 一次读取同时返回拼好的指令正文与对应的相对文件路径，供 TUI 启动摘要展示；
/// 摘要与模型实际拿到的内容来自同一次读取，不会出现读失败时仍列出文件的情况。
#[derive(Debug, Default, Eq, PartialEq)]
pub struct ProjectInstructions {
    pub text: String,
    pub sources: Vec<String>,
}

pub fn collect_project_instructions_with_sources(
    workspace: &Path,
    compat_env: Option<&str>,
) -> std::io::Result<ProjectInstructions> {
    let root = locate_repository_root(workspace);
    let chain = directory_chain(&root, workspace);
    let compat_claude = compat_env.is_some_and(|value| value == "1");

    let mut sections = Vec::new();
    let mut sources = Vec::new();
    for directory in chain {
        if let Some((path, text)) = read_instruction_for_level(&directory, compat_claude)? {
            // 空白文件跳过，不产生空段（评审 P2）。
            if !text.trim().is_empty() {
                let shown = path
                    .strip_prefix(&root)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .into_owned();
                sources.push(shown);
                sections.push(text);
            }
        }
    }
    Ok(ProjectInstructions {
        text: sections.join("\n\n"),
        sources,
    })
}

/// 向上找最近的有 `.git` 的祖先目录；找不到返回 workspace 本身。
fn locate_repository_root(workspace: &Path) -> PathBuf {
    let mut current = workspace.to_path_buf();
    loop {
        if current.join(".git").exists() {
            return current;
        }
        if !current.pop() {
            return workspace.to_path_buf();
        }
    }
}

/// 仓库根 → workspace 的每一级目录（含两端）；workspace 在仓库外时只含 workspace 链。
fn directory_chain(root: &Path, workspace: &Path) -> Vec<PathBuf> {
    let mut chain = Vec::new();
    let mut current = Some(workspace);
    while let Some(directory) = current {
        chain.push(directory.to_path_buf());
        if directory == root {
            break;
        }
        current = directory.parent();
    }
    chain.reverse();
    chain
}

/// 单目录级：优先 AGENTS.md；缺失且 opt-in 时回退 `.claude/CLAUDE.md`。
fn read_instruction_for_level(
    directory: &Path,
    compat_claude: bool,
) -> std::io::Result<Option<(PathBuf, String)>> {
    let agents = directory.join("AGENTS.md");
    if let Some(text) = read_truncated(&agents)? {
        return Ok(Some((agents, text)));
    }
    if compat_claude {
        let claude = directory.join(".claude").join("CLAUDE.md");
        return Ok(read_truncated(&claude)?.map(|text| (claude, text)));
    }
    Ok(None)
}

/// 读文件并按上限截断；不存在或符号链接返回 None，读失败向上传播由调用方降级。
/// 符号链接拒读（评审 P1）：仓库可控的重定向不得把读取引到用户级/系统文件。
fn read_truncated(path: &Path) -> std::io::Result<Option<String>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() {
        return Ok(None);
    }
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::with_capacity(MAX_INSTRUCTION_FILE_BYTES + 1);
    file.take((MAX_INSTRUCTION_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() <= MAX_INSTRUCTION_FILE_BYTES {
        return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
    }
    let mut text = String::from_utf8_lossy(&bytes[..MAX_INSTRUCTION_FILE_BYTES]).into_owned();
    text.push_str(TRUNCATION_MARKER);
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;

    fn temp_repo() -> std::io::Result<(PathBuf, PathBuf)> {
        let dir = std::env::temp_dir().join(format!(
            "dilu-instructions-{}-{}",
            std::process::id(),
            NEXT_INSTRUCTION_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let root = dir.join("repo");
        fs::create_dir_all(root.join(".git"))?;
        Ok((dir, root))
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).ok();
        }
        fs::write(path, content).ok();
    }

    #[test]
    fn root_and_nested_instructions_are_joined_root_first() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        write(&root.join("AGENTS.md"), "root rules");
        let app = root.join("crates").join("app");
        write(&app.join("AGENTS.md"), "app rules");

        let text = collect_project_instructions(&app, None)?;
        assert_eq!(text, "root rules\n\napp rules");
        Ok(())
    }

    #[test]
    fn missing_files_yield_empty_output() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        let text = collect_project_instructions(&root, None)?;
        assert_eq!(text, "");
        Ok(())
    }

    #[test]
    fn workspace_outside_git_repo_is_its_own_boundary() -> std::io::Result<()> {
        let base = std::env::temp_dir().join(format!(
            "dilu-instructions-{}-{}",
            std::process::id(),
            NEXT_INSTRUCTION_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let root = base.join("plain");
        write(&root.join("AGENTS.md"), "plain rules");

        let text = collect_project_instructions(&root, None)?;
        fs::remove_dir_all(&base).ok();
        assert_eq!(text, "plain rules");
        Ok(())
    }

    #[test]
    fn claude_fallback_requires_opt_in() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        write(&root.join(".claude").join("CLAUDE.md"), "legacy rules");

        let off = collect_project_instructions(&root, None)?;
        assert_eq!(off, "");

        let on = collect_project_instructions(&root, Some("1"))?;
        assert_eq!(on, "legacy rules");
        Ok(())
    }

    #[test]
    fn agents_md_wins_over_claude_fallback() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        write(&root.join("AGENTS.md"), "agents");
        write(&root.join(".claude").join("CLAUDE.md"), "legacy");

        let text = collect_project_instructions(&root, Some("1"))?;
        assert_eq!(text, "agents");
        Ok(())
    }

    #[test]
    fn oversized_file_is_truncated_with_marker() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        write(&root.join("AGENTS.md"), &"x".repeat(64 * 1024 + 1));

        let text = collect_project_instructions(&root, None)?;
        // 64 KiB 原文 + 截断标记，比原文件（64 KiB + 1）短。
        assert_eq!(text.len(), 64 * 1024 + TRUNCATION_MARKER.len());
        assert!(text.ends_with(TRUNCATION_MARKER));
        assert!(text.starts_with(&"x".repeat(64 * 1024)));
        Ok(())
    }

    /// 符号链接指令文件拒读（评审 P1）：仓库可控重定向不得引到仓库外文件。
    #[cfg(unix)]
    #[test]
    fn symlinked_instruction_file_is_ignored() -> std::io::Result<()> {
        use std::os::unix::fs::symlink;
        let (base, root) = temp_repo()?;
        let outside = base.join("outside.md");
        write(&outside, "secret from outside");
        symlink(&outside, root.join("AGENTS.md"))?;

        let text = collect_project_instructions(&root, None)?;
        fs::remove_dir_all(&base).ok();
        assert_eq!(text, "");
        Ok(())
    }

    /// 空白指令文件不产生空段（评审 P2）。
    #[test]
    fn blank_instruction_file_yields_no_section() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        write(&root.join("AGENTS.md"), "   \n\n");

        let text = collect_project_instructions(&root, None)?;
        assert_eq!(text, "");
        Ok(())
    }

    #[test]
    fn unrelated_opt_in_values_stay_off() -> std::io::Result<()> {
        let (_base, root) = temp_repo()?;
        write(&root.join(".claude").join("CLAUDE.md"), "legacy");

        let text = collect_project_instructions(&root, Some("true"))?;
        assert_eq!(text, "");
        Ok(())
    }
}
