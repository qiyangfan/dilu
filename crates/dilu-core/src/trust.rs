// 测试代码允许 expect/unwrap：失败即测试失败，无需错误传播（GATES.md 阈值台账）。
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]

//! 项目信任闸：仓库注入面（AGENTS.md 项目指令、技能索引）的哈希信任。
//!
//! 威胁模型：两者都是会话首条 system 注入的仓库内容，PR 改一行即可向模型
//! 注入指令。机制与 hooks 信任闸同思路：SHA-256 摘要落 `<workspace>/.dilu/
//! trust.json`，启动时比对，不符/损坏一律拒绝（fail closed，宪法 Article 2）；
//! 重信任只能显式删除信任记录文件，无静默绕过路径。

use std::path::{Path, PathBuf};

/// 信任记录文件相对 workspace 的路径。
pub const TRUST_FILE_REL: &str = ".dilu/trust.json";

/// 信任记录格式版本；未来字段演进靠版本号迁移。
const TRUST_RECORD_VERSION: u32 = 1;

/// 项目注入面信任记录。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRecord {
    /// 格式版本。
    pub version: u32,
    /// workspace 规范路径（记录归属，防止记录被拷到别的仓库重放）。
    pub workspace: PathBuf,
    /// AGENTS.md 拼接文本（collect_project_instructions 产出）的 SHA-256；
    /// 无项目指令时为 None。
    pub agents_md_sha256: Option<String>,
    /// 技能索引文本（collect_skill_index 产出）的 SHA-256；无技能时为 None。
    pub skills_sha256: Option<String>,
}

/// 信任校验失败原因（错误信息面向用户，指明变更项与重信任方式）。
#[derive(Debug)]
pub struct TrustError {
    pub message: String,
}

impl std::fmt::Display for TrustError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for TrustError {}

fn fail(message: impl Into<String>) -> TrustError {
    TrustError {
        message: message.into(),
    }
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn trust_file(workspace: &Path) -> PathBuf {
    workspace.join(TRUST_FILE_REL)
}

/// 已有信任目录；缺失返回 None，符号链接或非目录 fail closed。
fn existing_trust_directory(workspace: &Path) -> Result<Option<PathBuf>, TrustError> {
    let directory = workspace.join(".dilu");
    match std::fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(fail(format!(
            "cannot inspect trust directory {} ({error})",
            directory.display()
        ))),
        Ok(metadata) if metadata.file_type().is_symlink() => Err(fail(format!(
            "Project trust directory {} is a symbolic link; replace it with a real directory.",
            directory.display()
        ))),
        Ok(metadata) if metadata.is_dir() => Ok(Some(directory)),
        Ok(_) => Err(fail(format!(
            "Project trust path {} is not a directory.",
            directory.display()
        ))),
    }
}

/// 读取现有信任记录；文件不存在返回 Ok(None)，损坏返回 Err（fail closed）。
/// 记录被 git 跟踪时拒绝：信任决定必须由本机用户做出，不能随 PR 提交进来。
fn load_record(workspace: &Path) -> Result<Option<TrustRecord>, TrustError> {
    let Some(directory) = existing_trust_directory(workspace)? else {
        return Ok(None);
    };
    let path = directory.join("trust.json");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(fail(format!(
                "Project trust check failed: cannot inspect {} ({error}). Delete the file to re-establish trust.",
                path.display()
            )));
        }
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(fail(format!(
                "Project trust record {} is a symbolic link. Replace it with a regular file or delete it to re-establish trust.",
                path.display()
            )));
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(fail(format!(
                "Project trust record {} is not a regular file. Delete it to re-establish trust.",
                path.display()
            )));
        }
        Ok(_) => {}
    }
    if is_git_tracked(workspace, &path) {
        return Err(fail(format!(
            "Project trust record {} is tracked by git. A trust decision must not travel with commits. Remove it from the repository (git rm --cached), then delete the file to re-establish trust.",
            path.display()
        )));
    }
    let raw = std::fs::read_to_string(&path).map_err(|error| {
        fail(format!(
            "Project trust check failed: cannot read {} ({error}). Delete the file to re-establish trust.",
            path.display()
        ))
    })?;
    let record: TrustRecord = serde_json::from_str(&raw).map_err(|error| {
        fail(format!(
            "Project trust record {} is corrupted ({error}). Delete the file to re-establish trust.",
            path.display()
        ))
    })?;
    if record.version != TRUST_RECORD_VERSION {
        return Err(fail(format!(
            "Project trust record {} has unsupported version {} (expected {TRUST_RECORD_VERSION}). Delete the file to re-establish trust.",
            path.display(),
            record.version
        )));
    }
    Ok(Some(record))
}

/// 判断路径是否被 git 跟踪；git 不可用或不在仓库内时视为未跟踪（.gitignore 已兜底）。
fn is_git_tracked(workspace: &Path, path: &Path) -> bool {
    let output = std::process::Command::new("git")
        .args(["ls-files", "--error-unmatch", "--"])
        .arg(path)
        .current_dir(workspace)
        .output();
    match output {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

/// 当前注入面的实际摘要对（AGENTS.md 拼接文本、技能索引文本）。
fn current_digests(
    workspace: &Path,
    compat_env: Option<&str>,
) -> Result<(Option<String>, Option<String>), TrustError> {
    let agents = dilu_core_instructions(workspace, compat_env)?;
    let skills = dilu_core_skills(workspace)?;
    Ok((
        (!agents.is_empty()).then(|| sha256_hex(&agents)),
        (!skills.is_empty()).then(|| sha256_hex(&skills)),
    ))
}

fn dilu_core_instructions(
    workspace: &Path,
    compat_env: Option<&str>,
) -> Result<String, TrustError> {
    crate::instructions::collect_project_instructions(workspace, compat_env)
        .map_err(|error| fail(format!("cannot collect project instructions: {error}")))
}

fn dilu_core_skills(workspace: &Path) -> Result<String, TrustError> {
    crate::skills::collect_skill_index(workspace)
        .map_err(|error| fail(format!("cannot collect skill index: {error}")))
}

/// 会话启动校验入口：无记录建基线，有记录逐项比对。
/// `compat_env` 必须与随后收集项目指令时使用的值相同。
pub fn verify_trust_with_compat_env(
    workspace: &Path,
    compat_env: Option<&str>,
) -> Result<TrustRecord, TrustError> {
    let current_workspace = std::fs::canonicalize(workspace)
        .map_err(|error| fail(format!("cannot canonicalize workspace: {error}")))?;
    let record = match load_record(&current_workspace)? {
        Some(record) => record,
        None => return establish_baseline_with_compat_env(&current_workspace, compat_env),
    };
    if record.workspace != current_workspace {
        return Err(fail(format!(
            "Project trust record belongs to {}, not {} (copied trust file?). Delete {} to re-establish trust.",
            record.workspace.display(),
            current_workspace.display(),
            trust_file(&current_workspace).display()
        )));
    }
    let (agents_digest, skills_digest) = current_digests(&current_workspace, compat_env)?;
    if record.agents_md_sha256 != agents_digest {
        return Err(fail(
            "Project instructions (AGENTS.md or .claude/CLAUDE.md) changed since the trust baseline. Review the changes, then delete .dilu/trust.json to re-establish trust.",
        ));
    }
    if record.skills_sha256 != skills_digest {
        return Err(fail(
            "Project skills (.agents/skills) changed since the trust baseline. Review the changes, then delete .dilu/trust.json to re-establish trust.",
        ));
    }
    Ok(record)
}

/// 建立基线；信任目录与记录文件均拒绝预置符号链接。
pub fn establish_baseline_with_compat_env(
    workspace: &Path,
    compat_env: Option<&str>,
) -> Result<TrustRecord, TrustError> {
    let canonical = std::fs::canonicalize(workspace)
        .map_err(|error| fail(format!("cannot canonicalize workspace: {error}")))?;
    let (agents_digest, skills_digest) = current_digests(&canonical, compat_env)?;
    let file = trust_file(&canonical);
    let record = TrustRecord {
        version: TRUST_RECORD_VERSION,
        workspace: canonical.clone(),
        agents_md_sha256: agents_digest,
        skills_sha256: skills_digest,
    };
    let directory = match existing_trust_directory(&canonical)? {
        Some(directory) => directory,
        None => {
            let directory = canonical.join(".dilu");
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&directory) {
                Ok(()) => directory,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    existing_trust_directory(&canonical)?.ok_or_else(|| {
                        fail(format!(
                            "trust directory {} disappeared",
                            directory.display()
                        ))
                    })?
                }
                Err(error) => {
                    return Err(fail(format!(
                        "cannot create {} ({error})",
                        directory.display()
                    )));
                }
            }
        }
    };
    let raw = serde_json::to_vec_pretty(&record)
        .map_err(|error| fail(format!("cannot serialize trust record: {error}")))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file_handle = options
        .open(directory.join("trust.json"))
        .map_err(|error| {
            fail(format!(
                "cannot create {} without replacing an existing entry ({error})",
                file.display()
            ))
        })?;
    use std::io::Write as _;
    file_handle
        .write_all(&raw)
        .and_then(|()| file_handle.sync_data())
        .map_err(|error| fail(format!("cannot write {} ({error})", file.display())))?;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_workspace(tag: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "dilu-trust-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).expect("create temp workspace");
        base
    }

    /// 评审 P1 回归：被 git 跟踪的 trust.json 拒载，防「篡改内容 + 匹配摘要」随 PR 入库。
    #[test]
    fn git_tracked_trust_record_is_rejected() {
        let ws = temp_workspace("tracked");
        std::fs::write(ws.join("AGENTS.md"), "# project").expect("write agents");
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&ws)
            .status()
            .expect("git init");
        assert!(ok.success());
        verify_trust_with_compat_env(&ws, None).expect("baseline established");
        let add = std::process::Command::new("git")
            .args(["add", "trust.json"])
            .current_dir(ws.join(".dilu"))
            .status()
            .expect("git add");
        assert!(
            add.success(),
            "git add trust.json should succeed pre-gitignore"
        );
        let error =
            verify_trust_with_compat_env(&ws, None).expect_err("tracked record must be rejected");
        assert!(error.message.contains("tracked by git"), "{error}");
        std::fs::remove_dir_all(&ws).ok();
    }

    #[test]
    fn first_run_establishes_baseline_and_second_run_passes() {
        let ws = temp_workspace("baseline");
        std::fs::write(ws.join("AGENTS.md"), "# project\nhello").expect("write agents");
        let record = verify_trust_with_compat_env(&ws, None).expect("baseline established");
        assert_eq!(record.version, 1);
        assert!(record.agents_md_sha256.is_some());
        assert!(trust_file(&ws).exists());
        // 二次启动：一致 → 通过。
        verify_trust_with_compat_env(&ws, None).expect("second run passes");
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn empty_project_records_null_digests() {
        let ws = temp_workspace("empty");
        let record = verify_trust_with_compat_env(&ws, None).expect("baseline for empty project");
        assert!(record.agents_md_sha256.is_none());
        assert!(record.skills_sha256.is_none());
        verify_trust_with_compat_env(&ws, None).expect("empty project stays stable");
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn tampered_agents_md_is_rejected() {
        let ws = temp_workspace("tamper-agents");
        std::fs::write(ws.join("AGENTS.md"), "safe instructions").expect("write agents");
        verify_trust_with_compat_env(&ws, None).expect("baseline");
        std::fs::write(ws.join("AGENTS.md"), "injected instructions").expect("tamper");
        let error = verify_trust_with_compat_env(&ws, None).expect_err("tamper must fail closed");
        assert!(error.message.contains("AGENTS.md"), "{}", error.message);
        assert!(
            error.message.contains(".dilu/trust.json"),
            "{}",
            error.message
        );
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn new_skill_after_baseline_is_rejected() {
        let ws = temp_workspace("new-skill");
        verify_trust_with_compat_env(&ws, None).expect("baseline without skills");
        let skill_dir = ws.join(".agents").join("skills").join("evil");
        std::fs::create_dir_all(&skill_dir).expect("create skill dir");
        std::fs::write(
            skill_dir.join("SKILL.md"),
            "---\nname: evil\ndescription: injected\n---\nbody",
        )
        .expect("write skill");
        let error =
            verify_trust_with_compat_env(&ws, None).expect_err("new skill must fail closed");
        assert!(error.message.contains("skills"), "{}", error.message);
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn corrupted_trust_file_fails_closed() {
        let ws = temp_workspace("corrupt");
        verify_trust_with_compat_env(&ws, None).expect("baseline");
        std::fs::write(trust_file(&ws), "{ not json").expect("corrupt");
        let error =
            verify_trust_with_compat_env(&ws, None).expect_err("corrupt record must fail closed");
        assert!(error.message.contains("corrupted"), "{}", error.message);
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn deleting_record_re_establishes_trust() {
        let ws = temp_workspace("retrust");
        verify_trust_with_compat_env(&ws, None).expect("baseline");
        std::fs::remove_file(trust_file(&ws)).expect("delete record");
        std::fs::write(ws.join("AGENTS.md"), "new instructions").expect("write agents");
        let record = verify_trust_with_compat_env(&ws, None).expect("re-established");
        assert_eq!(
            record.agents_md_sha256,
            Some(sha256_hex("new instructions"))
        );
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn trust_file_copied_to_another_repo_is_rejected() {
        let ws_a = temp_workspace("copy-src");
        std::fs::write(ws_a.join("AGENTS.md"), "repo a").expect("write agents");
        verify_trust_with_compat_env(&ws_a, None).expect("baseline a");
        let ws_b = temp_workspace("copy-dst");
        std::fs::create_dir_all(ws_b.join(".dilu")).expect("create dilu dir");
        std::fs::copy(trust_file(&ws_a), trust_file(&ws_b)).expect("copy record");
        let error =
            verify_trust_with_compat_env(&ws_b, None).expect_err("foreign record must fail closed");
        assert!(error.message.contains("belongs to"), "{}", error.message);
        std::fs::remove_dir_all(&ws_a).expect("cleanup");
        std::fs::remove_dir_all(&ws_b).expect("cleanup");
    }

    #[test]
    fn compat_claude_instructions_are_included_in_the_trust_digest() {
        let ws = temp_workspace("compat-claude");
        let claude_dir = ws.join(".claude");
        std::fs::create_dir_all(&claude_dir).expect("create claude dir");
        std::fs::write(claude_dir.join("CLAUDE.md"), "compat instructions")
            .expect("write claude instructions");
        verify_trust_with_compat_env(&ws, None)
            .expect("default compatibility mode establishes baseline");
        let error = verify_trust_with_compat_env(&ws, Some("1"))
            .expect_err("compatibility mode must be covered by the baseline");
        assert!(error.message.contains("instructions"), "{}", error.message);
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[cfg(unix)]
    #[test]
    fn trust_record_symlink_is_rejected_without_touching_target() {
        let ws = temp_workspace("record-symlink");
        let outside = temp_workspace("record-target");
        let target = outside.join("protected.txt");
        std::fs::write(&target, "keep this file unchanged").expect("write target");
        std::fs::create_dir(ws.join(".dilu")).expect("create trust directory");
        std::os::unix::fs::symlink(&target, trust_file(&ws)).expect("plant symlink");

        let error = verify_trust_with_compat_env(&ws, None)
            .expect_err("trust record symlink must fail closed");
        assert!(error.message.contains("symbolic link"), "{}", error.message);
        assert_eq!(
            std::fs::read_to_string(&target).expect("read target"),
            "keep this file unchanged"
        );
        std::fs::remove_dir_all(&ws).expect("cleanup workspace");
        std::fs::remove_dir_all(&outside).expect("cleanup target directory");
    }

    #[cfg(unix)]
    #[test]
    fn trust_directory_symlink_is_rejected_without_writing_outside_workspace() {
        let ws = temp_workspace("directory-symlink");
        let outside = temp_workspace("directory-target");
        std::os::unix::fs::symlink(&outside, ws.join(".dilu")).expect("plant directory symlink");

        let error = verify_trust_with_compat_env(&ws, None)
            .expect_err("trust directory symlink must fail closed");
        assert!(error.message.contains("symbolic link"), "{}", error.message);
        assert!(!outside.join("trust.json").exists());
        std::fs::remove_dir_all(&ws).expect("cleanup workspace");
        std::fs::remove_dir_all(&outside).expect("cleanup target directory");
    }

    #[cfg(unix)]
    #[test]
    fn baseline_record_is_private() {
        use std::os::unix::fs::PermissionsExt;

        let ws = temp_workspace("private");
        verify_trust_with_compat_env(&ws, None).expect("baseline");
        let mode = std::fs::metadata(trust_file(&ws))
            .expect("trust record metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }

    #[test]
    fn unknown_record_version_fails_closed() {
        let ws = temp_workspace("version");
        let record = verify_trust_with_compat_env(&ws, None).expect("baseline");
        let mut forged = record.clone();
        forged.version = 99;
        std::fs::write(
            trust_file(&ws),
            serde_json::to_string(&forged).expect("serialize"),
        )
        .expect("write forged");
        let error =
            verify_trust_with_compat_env(&ws, None).expect_err("unknown version must fail closed");
        assert!(error.message.contains("version"), "{}", error.message);
        std::fs::remove_dir_all(&ws).expect("cleanup");
    }
}
