//! 技能开放标准兼容（`.agents/skills/` + SKILL.md）。
//!
//! 只读发现面：扫描 workspace 单层技能目录，解析 frontmatter 的
//! `name`/`description`，生成每技能一行的索引文本。索引常驻上下文，
//! 正文由模型经既有只读工具按需获取（design D0）；显式安装入口会复制用户指定的本地技能目录。

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};

/// 单个技能的索引条目。
pub struct SkillEntry {
    pub name: String,
    pub description: String,
    /// SKILL.md 相对 workspace 的路径（索引里给模型用）。
    pub path: String,
}

/// 索引行描述截断上限：索引是常驻上下文，超长描述只留头部。
const DESCRIPTION_LIMIT: usize = 160;
const FRONTMATTER_LIMIT_BYTES: usize = 16 * 1024;
const SKILL_MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const SKILL_MAX_FILES: usize = 128;
const SKILL_MAX_ENTRIES: usize = 512;
const SKILL_MAX_DEPTH: usize = 8;
static NEXT_INSTALL_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 扫描 `<workspace>/.agents/skills/*/SKILL.md` 生成索引文本。
/// 返回空字符串表示无技能或全部无效；损坏条目跳过并尾注（design D3）。
/// 符号链接拒读（评审 P1）：路径组件或 SKILL.md 本身为 symlink 时按缺失跳过，
/// 与 instructions::read_truncated 同口径——仓库可控的重定向不得把读取引到仓库外文件。
pub fn collect_skill_index(workspace: &Path) -> std::io::Result<String> {
    collect_skill_index_with_names(workspace).map(|index| index.text)
}

/// 技能索引正文与技能名来自同一次扫描；技能名可能含冒号，不能从渲染后的索引文本反解析。
#[derive(Debug, Default, Eq, PartialEq)]
pub struct SkillIndex {
    pub text: String,
    pub names: Vec<String>,
}

pub fn collect_skill_index_with_names(workspace: &Path) -> std::io::Result<SkillIndex> {
    let skills_root = workspace.join(".agents");
    let skills_dir = skills_root.join("skills");
    if is_symlink(&skills_root) || is_symlink(&skills_dir) {
        return Ok(SkillIndex::default());
    }
    let entries = match std::fs::read_dir(&skills_dir) {
        Ok(entries) => entries,
        // 目录不存在：无技能面，不是错误。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SkillIndex::default());
        }
        Err(error) => return Err(error),
    };

    let mut skill_entries = Vec::new();
    let mut invalid_count = 0usize;
    for entry in entries {
        let entry = entry?;
        let skill_md = entry.path().join("SKILL.md");
        if is_symlink(&entry.path()) || !skill_md.is_file() || is_symlink(&skill_md) {
            continue;
        }
        match parse_frontmatter(&skill_md) {
            Some((name, description)) => {
                let path = skill_md
                    .strip_prefix(workspace)
                    .unwrap_or(&skill_md)
                    .to_string_lossy()
                    .into_owned();
                skill_entries.push(SkillEntry {
                    name,
                    description,
                    path,
                });
            }
            None => invalid_count += 1,
        }
    }

    if skill_entries.is_empty() && invalid_count == 0 {
        return Ok(SkillIndex::default());
    }

    let names = skill_entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    let mut index = String::from("## 可用技能（.agents/skills）\n\n");
    index.push_str("正文不在此处；需要时按路径用只读工具读取对应 SKILL.md。\n\n");
    for entry in &skill_entries {
        index.push_str(&format!(
            "- {}: {}（路径：{}）\n",
            entry.name,
            truncate_description(&entry.description),
            entry.path
        ));
    }
    if invalid_count > 0 {
        index.push_str(&format!("\n（跳过 {invalid_count} 个无效技能条目）\n"));
    }
    Ok(SkillIndex { text: index, names })
}

/// 读取已安装技能正文；路径和文件仍按只读索引的符号链接规则验证。
pub fn read_skill_body(workspace: &Path, name: &str) -> std::io::Result<Option<String>> {
    // 只把 name 与 frontmatter 比较，不将它拼进路径；查找面沿用发现面接受的名称。
    if name.is_empty() || name.len() > FRONTMATTER_LIMIT_BYTES {
        return Ok(None);
    }
    let skills_dir = workspace.join(".agents").join("skills");
    if is_symlink(&workspace.join(".agents")) || is_symlink(&skills_dir) {
        return Ok(None);
    }
    let entries = match std::fs::read_dir(&skills_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut matched = None;
    for entry in entries {
        let entry = entry?;
        let directory = entry.path();
        if is_symlink(&directory) || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = directory.join("SKILL.md");
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => metadata,
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if parse_frontmatter(&path).is_none_or(|(found, _)| found != name) {
            continue;
        }
        if matched.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "duplicate installed skill name",
            ));
        }
        if metadata.len() > SKILL_MAX_TOTAL_BYTES as u64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "skill body exceeds the size limit",
            ));
        }
        let text = std::fs::read_to_string(&path)?;
        let body = skill_body(&text).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid skill frontmatter")
        })?;
        matched = Some(body.to_owned());
    }
    Ok(matched)
}

/// 将用户指定的本地技能目录或 SKILL.md 安全复制到 workspace 的技能目录。
/// 目标必须不存在；复制在同一目录内暂存并通过 rename 一次提交。
pub fn install_local_skill(workspace: &Path, source: &Path) -> std::io::Result<String> {
    let source = if source.file_name().is_some_and(|name| name == "SKILL.md") {
        source.parent().ok_or_else(invalid_skill_source)?
    } else {
        source
    };
    if has_symlink_component(source)? {
        return Err(invalid_skill_source());
    }
    let source = source.canonicalize()?;
    if !source.is_dir() {
        return Err(invalid_skill_source());
    }
    let skill_file = source.join("SKILL.md");
    let metadata = std::fs::symlink_metadata(&skill_file)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(invalid_skill_source());
    }
    if metadata.len() > SKILL_MAX_TOTAL_BYTES as u64 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "skill body exceeds the size limit",
        ));
    }
    let skill_text = std::fs::read_to_string(&skill_file)?;
    let (name, _) = parse_frontmatter(&skill_file).ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "invalid skill frontmatter")
    })?;
    if !valid_skill_name(&name) || skill_body(&skill_text).is_none() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid skill name or frontmatter",
        ));
    }

    let workspace = workspace.canonicalize()?;
    let agents_dir = workspace.join(".agents");
    let skills_dir = agents_dir.join("skills");
    ensure_real_directory(&agents_dir)?;
    ensure_real_directory(&skills_dir)?;
    let destination = skills_dir.join(&name);
    if std::fs::symlink_metadata(&destination).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "skill destination already exists",
        ));
    }
    let temporary = skills_dir.join(format!(
        ".dilu-install-{}-{}",
        std::process::id(),
        NEXT_INSTALL_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir(&temporary)?;
    let mut entry_count = 0;
    let mut file_count = 0;
    let mut total_bytes = 0;
    let copy_result = copy_skill_tree(
        &source,
        &temporary,
        0,
        &mut entry_count,
        &mut file_count,
        &mut total_bytes,
    );
    if let Err(error) = copy_result {
        let _ = std::fs::remove_dir_all(&temporary);
        return Err(error);
    }
    if let Err(error) = std::fs::rename(&temporary, &destination) {
        let _ = std::fs::remove_dir_all(&temporary);
        return Err(error);
    }
    Ok(name)
}

fn invalid_skill_source() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "invalid local skill source",
    )
}

fn valid_skill_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn skill_body(text: &str) -> Option<&str> {
    let mut lines = text.split_inclusive('\n');
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut offset = text.lines().next()?.len();
    if text.as_bytes().get(offset) == Some(&b'\n') {
        offset += 1;
    }
    while offset <= FRONTMATTER_LIMIT_BYTES {
        let rest = text.get(offset..)?;
        let line_end = rest.find('\n').map_or(rest.len(), |index| index + 1);
        let line = rest.get(..line_end)?;
        offset = offset.saturating_add(line.len());
        if line.trim() == "---" {
            return text.get(offset..);
        }
        if line_end == rest.len() {
            break;
        }
    }
    None
}

fn ensure_real_directory(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(invalid_skill_source())
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(path),
        Err(error) => Err(error),
    }
}

fn has_symlink_component(path: &Path) -> std::io::Result<bool> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut current = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => current.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => current.push(component.as_os_str()),
            Component::Normal(_) => {
                current.push(component.as_os_str());
                if is_symlink(&current) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

fn is_version_control_metadata(name: &std::ffi::OsStr) -> bool {
    matches!(
        name.to_str(),
        Some(".git" | ".hg" | ".svn" | ".bzr" | "_darcs" | ".pijul" | "CVS")
    )
}

fn copy_skill_tree(
    source: &Path,
    destination: &Path,
    depth: usize,
    entry_count: &mut usize,
    file_count: &mut usize,
    total_bytes: &mut usize,
) -> std::io::Result<()> {
    if depth > SKILL_MAX_DEPTH {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "skill directory exceeds the depth limit",
        ));
    }
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(source)? {
        *entry_count = entry_count.saturating_add(1);
        if *entry_count > SKILL_MAX_ENTRIES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "skill has too many files and directories",
            ));
        }
        entries.push(entry?);
    }
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let file_name = entry.file_name();
        if is_version_control_metadata(&file_name) {
            continue;
        }
        let source_path = entry.path();
        let destination_path = destination.join(file_name);
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(invalid_skill_source());
        }
        if file_type.is_dir() {
            std::fs::create_dir(&destination_path)?;
            copy_skill_tree(
                &source_path,
                &destination_path,
                depth.saturating_add(1),
                entry_count,
                file_count,
                total_bytes,
            )?;
        } else if file_type.is_file() {
            *file_count = file_count.saturating_add(1);
            if *file_count > SKILL_MAX_FILES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "skill has too many files",
                ));
            }
            let mut input = std::fs::File::open(&source_path)?;
            let remaining = SKILL_MAX_TOTAL_BYTES.saturating_sub(*total_bytes);
            let mut bytes = Vec::new();
            Read::by_ref(&mut input)
                .take(u64::try_from(remaining.saturating_add(1)).unwrap_or(u64::MAX))
                .read_to_end(&mut bytes)?;
            if bytes.len() > remaining {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "skill exceeds the total size limit",
                ));
            }
            *total_bytes = total_bytes.saturating_add(bytes.len());
            let mut output = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&destination_path)?;
            output.write_all(&bytes)?;
            output.sync_all()?;
        } else {
            return Err(invalid_skill_source());
        }
    }
    Ok(())
}

/// 路径为符号链接时返回 true（不存在返回 false）。
fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

/// 解析 SKILL.md frontmatter，返回 (name, description)。
/// 无 `---` 围栏、缺 name、围栏内非 `key: value` 行的 name 键 → None。
fn parse_frontmatter(path: &Path) -> Option<(String, String)> {
    let file = std::fs::File::open(path).ok()?;
    let bounded = file.take((FRONTMATTER_LIMIT_BYTES + 1) as u64);
    let mut reader = BufReader::new(bounded);
    let mut line = String::new();
    let mut bytes_read = reader.read_line(&mut line).ok()?;
    if bytes_read > FRONTMATTER_LIMIT_BYTES || line.trim() != "---" {
        return None;
    }
    let mut name = None;
    let mut description = None;
    let mut closed = false;
    loop {
        line.clear();
        let count = reader.read_line(&mut line).ok()?;
        if count == 0 {
            break;
        }
        bytes_read += count;
        if bytes_read > FRONTMATTER_LIMIT_BYTES {
            return None;
        }
        let trimmed = line.trim();
        if trimmed == "---" {
            closed = true;
            break;
        }
        if let Some((key, value)) = trimmed.split_once(':') {
            let value = value.trim().trim_matches('"').trim_matches('\'');
            match key.trim() {
                "name" if !value.is_empty() => name = Some(value.to_owned()),
                "description" => description = Some(value.to_owned()),
                _ => {}
            }
        }
    }
    // 有开头围栏但无闭合：解析失败，不把正文当 frontmatter（评审 P2）。
    if !closed {
        return None;
    }
    Some((name?, description.unwrap_or_default()))
}

fn truncate_description(description: &str) -> &str {
    match description.char_indices().nth(DESCRIPTION_LIMIT) {
        Some((index, _)) if description.len() > index => &description[..index],
        _ => description,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_SKILL_DIR: AtomicUsize = AtomicUsize::new(0);

    fn temp_workspace() -> std::io::Result<std::path::PathBuf> {
        let dir = std::env::temp_dir().join(format!(
            "dilu-skills-{}-{}",
            std::process::id(),
            NEXT_SKILL_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn write_skill(root: &Path, name: &str, frontmatter: &str, body: &str) -> std::io::Result<()> {
        let dir = root.join(".agents").join("skills").join(name);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            format!("---\n{frontmatter}---\n\n{body}"),
        )
    }

    #[test]
    fn two_valid_skills_produce_two_index_lines() -> std::io::Result<()> {
        let root = temp_workspace()?;
        write_skill(
            &root,
            "alpha",
            "name: alpha\ndescription: \"First skill\"\n",
            "# Alpha\nBody text.",
        )?;
        write_skill(
            &root,
            "beta",
            "name: beta\ndescription: Second skill\n",
            "# Beta",
        )?;

        let index = collect_skill_index(&root)?;
        fs::remove_dir_all(&root).ok();
        assert!(index.contains("- alpha: First skill（路径：.agents/skills/alpha/SKILL.md）"));
        assert!(index.contains("- beta: Second skill（路径：.agents/skills/beta/SKILL.md）"));
        assert!(!index.contains("跳过"));
        Ok(())
    }

    #[test]
    fn missing_skills_directory_yields_empty_index() -> std::io::Result<()> {
        let root = temp_workspace()?;
        let index = collect_skill_index(&root)?;
        fs::remove_dir_all(&root).ok();
        assert_eq!(index, "");
        Ok(())
    }

    #[test]
    fn invalid_entries_are_skipped_with_a_note() -> std::io::Result<()> {
        let root = temp_workspace()?;
        // 缺 name。
        write_skill(&root, "broken", "description: no name here\n", "body")?;
        // 无 frontmatter。
        let plain = root.join(".agents").join("skills").join("plain");
        fs::create_dir_all(&plain)?;
        fs::write(plain.join("SKILL.md"), "# no frontmatter")?;
        // 合法的一个。
        write_skill(&root, "good", "name: good\ndescription: works\n", "body")?;

        let index = collect_skill_index(&root)?;
        fs::remove_dir_all(&root).ok();
        assert!(index.contains("- good: works"));
        assert!(index.contains("跳过 2 个无效技能条目"));
        Ok(())
    }

    #[test]
    fn non_skill_files_are_ignored() -> std::io::Result<()> {
        let root = temp_workspace()?;
        // 目录里没有 SKILL.md：不计数也不进索引。
        let dir = root.join(".agents").join("skills").join("empty-dir");
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("README.md"), "not a skill")?;

        let index = collect_skill_index(&root)?;
        fs::remove_dir_all(&root).ok();
        assert_eq!(index, "");
        Ok(())
    }

    /// 评审 P1 回归：skills 面拒读符号链接（与 instructions::read_truncated 同口径）。
    #[test]
    #[cfg(unix)]
    fn symlinked_skill_paths_are_ignored() -> std::io::Result<()> {
        use std::os::unix::fs::symlink;
        let base = temp_workspace()?;
        let root = base.join("repo");
        fs::create_dir_all(&root)?;
        let outside = base.join("outside.md");
        fs::write(&outside, "secret from outside")?;

        // SKILL.md 本身是 symlink。
        let dir = root.join(".agents").join("skills").join("leak");
        fs::create_dir_all(&dir)?;
        symlink(&outside, dir.join("SKILL.md"))?;
        assert_eq!(collect_skill_index(&root)?, "");

        // 技能目录是 symlink。
        fs::remove_dir_all(&dir)?;
        symlink(&base, dir)?;
        assert_eq!(collect_skill_index(&root)?, "");

        // .agents/skills 目录本身是 symlink。
        fs::remove_dir_all(root.join(".agents"))?;
        fs::create_dir_all(root.join(".agents"))?;
        symlink(&base, root.join(".agents").join("skills"))?;
        assert_eq!(collect_skill_index(&root)?, "");

        // .agents 本身是 symlink。
        fs::remove_dir_all(root.join(".agents"))?;
        symlink(&base, root.join(".agents"))?;
        assert_eq!(collect_skill_index(&root)?, "");

        fs::remove_dir_all(&base).ok();
        Ok(())
    }

    /// 有开头围栏无闭合：解析失败跳过，不把正文当 frontmatter（评审 P2）。
    #[test]
    fn unclosed_frontmatter_is_skipped() -> std::io::Result<()> {
        let root = temp_workspace()?;
        let dir = root.join(".agents").join("skills").join("open");
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: open\n\n正文里有 name: 冒不出 frontmatter\n",
        )?;

        let index = collect_skill_index(&root)?;
        fs::remove_dir_all(&root).ok();
        assert!(index.contains("跳过 1 个无效技能条目"));
        Ok(())
    }

    #[test]
    fn skill_names_come_from_frontmatter_even_with_colons() -> std::io::Result<()> {
        let root = temp_workspace()?;
        write_skill(
            &root,
            "team",
            "name: team:review\ndescription: Reviews changes\n",
            "body",
        )?;

        let index = collect_skill_index_with_names(&root)?;
        assert_eq!(
            read_skill_body(&root, "team:review")?.as_deref(),
            Some("\nbody")
        );
        fs::remove_dir_all(&root).ok();
        assert_eq!(index.names, vec!["team:review"]);
        assert!(index.text.contains("- team:review: Reviews changes"));
        Ok(())
    }

    #[test]
    fn install_skips_version_control_metadata() -> std::io::Result<()> {
        let root = temp_workspace()?.canonicalize()?;
        let source = root.join("source");
        fs::create_dir_all(source.join(".git"))?;
        fs::write(
            source.join("SKILL.md"),
            "---\nname: review\ndescription: Review changes\n---\nBody",
        )?;
        fs::write(
            source.join(".git").join("config"),
            "local repository metadata",
        )?;

        let name = install_local_skill(&root, &source)?;
        let installed = root.join(".agents").join("skills").join(name);
        assert!(!installed.join(".git").exists());

        fs::remove_dir_all(&root).ok();
        Ok(())
    }
}
