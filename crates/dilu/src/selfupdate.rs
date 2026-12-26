//! 自升级（release-selfupdate change）：`dilu update` 从 GitHub Releases
//! 下载对应平台产物，SHA-256 校验通过后原子替换当前可执行文件。
//!
//! 安全口径（design D2/D3）：目标 URL 只来自 GitHub API 的 release JSON 且必须命中
//! Releases 域名前缀（无用户可控输入）；校验不过/network 失败一律不动现有二进制
//! （fail closed）；下载限读上限防内存放大；凭据零需求（宪法 Article 3）。

use std::fs;
use std::io::Read;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

/// GitHub API 与 Releases 下载域（design D2：目标域锁定）。
/// owner/repo 内联在 URL 常量里；拆开会成为从未被引用的死常量。
const API_LATEST_URL: &str = "https://api.github.com/repos/longzhong/dilu/releases/latest";
const DOWNLOAD_URL_PREFIX: &str = "https://github.com/longzhong/dilu/releases/download/";

/// 下载限读上限：128 MiB，单二进制 release 产物的现实上界（design D1）。
const MAX_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;

/// 自升级错误（用户可见文本英文；无凭据/URL 等敏感信息回显）。
#[derive(Debug, PartialEq, Eq)]
pub enum UpdateError {
    /// GitHub API 不可达、限流或响应不可解析。
    ReleaseLookupFailed,
    /// 当前平台没有对应产物，或资产 URL 不在 Releases 域内。
    ArtifactNotFound,
    /// 下载失败（网络/超时/超限）。
    DownloadFailed,
    /// 校验和不匹配。
    ChecksumMismatch,
    /// 文件系统操作失败（临时文件/替换）。
    FileSystem(String),
}

impl std::fmt::Display for UpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReleaseLookupFailed => {
                write!(
                    formatter,
                    "failed to look up the latest release (rate limit or network); try again later"
                )
            }
            Self::ArtifactNotFound => {
                write!(
                    formatter,
                    "no release artifact matches this platform ({})",
                    platform_triple()
                )
            }
            Self::DownloadFailed => write!(formatter, "failed to download the update"),
            Self::ChecksumMismatch => write!(
                formatter,
                "checksum mismatch; the downloaded update was discarded and your current binary is untouched"
            ),
            Self::FileSystem(detail) => write!(formatter, "file system error: {detail}"),
        }
    }
}

impl std::error::Error for UpdateError {}

/// 当前平台三元组（design D4：常量组装，与 CI 产物命名约定一致）。
#[must_use]
pub fn platform_triple() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "macos" => format!("{arch}-apple-darwin"),
        "linux" => format!("{arch}-unknown-linux-gnu"),
        "windows" => format!("{arch}-pc-windows-msvc"),
        other => format!("{arch}-unknown-{other}"),
    }
}

/// 期望的产物资产名（Windows 带 .exe）。
#[must_use]
pub fn artifact_name(version: &str) -> String {
    if std::env::consts::OS == "windows" {
        format!("dilu-{version}-{}.exe", platform_triple())
    } else {
        format!("dilu-{version}-{}", platform_triple())
    }
}

/// 从 release JSON 提取目标资产的下载 URL（design D2：域名锁定）。
/// 返回 None 表示：无匹配资产、URL 不在 Releases 域内、或缺版本号。
#[must_use]
pub fn select_asset_url(release_json: &serde_json::Value) -> Option<(String, String)> {
    let version = release_json.get("tag_name")?.as_str()?.strip_prefix('v')?;
    let wanted = artifact_name(version);
    for asset in release_json.get("assets")?.as_array()? {
        let name = asset.get("name")?.as_str()?;
        if name != wanted {
            continue;
        }
        let url = asset.get("browser_download_url")?.as_str()?;
        if url.starts_with(DOWNLOAD_URL_PREFIX) {
            return Some((version.to_owned(), url.to_owned()));
        }
        return None;
    }
    None
}

/// 从校验和文本（`<sha256>  <文件名>` 两列格式）里取目标资产行的小写十六进制摘要。
/// 坏行（空行/残缺行/非摘要行）跳过而非整体失败（评审 F3）；找齐合法行仍找不到才算缺失。
#[must_use]
pub fn expected_checksum(checksum_text: &str, asset: &str) -> Option<String> {
    for line in checksum_text.lines() {
        let mut parts = line.split_whitespace();
        let Some(digest) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        if name == asset && digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

/// 字节流 SHA-256 小写十六进制摘要。
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 执行自升级；成功返回新版本号。
///
/// `runner` 抽象了下载通道（生产传 ureq 实现；测试传本地实现），
/// 使校验与替换逻辑不依赖真实网络即可测试。
pub fn run_update(
    runner: &dyn Fn(&str) -> Result<Vec<u8>, UpdateError>,
    current_exe: &std::path::Path,
) -> Result<String, UpdateError> {
    let release_bytes = runner(API_LATEST_URL).map_err(|_| UpdateError::ReleaseLookupFailed)?;
    let release_json: serde_json::Value =
        serde_json::from_slice(&release_bytes).map_err(|_| UpdateError::ReleaseLookupFailed)?;
    let (version, artifact_url) =
        select_asset_url(&release_json).ok_or(UpdateError::ArtifactNotFound)?;
    let asset = artifact_name(&version);

    let checksum_asset = format!("{asset}.sha256");
    let checksum_url = format!("{DOWNLOAD_URL_PREFIX}{version}/{checksum_asset}");
    let checksum_bytes = runner(&checksum_url).map_err(|_| UpdateError::DownloadFailed)?;
    let checksum_text =
        String::from_utf8(checksum_bytes).map_err(|_| UpdateError::DownloadFailed)?;
    let expected = expected_checksum(&checksum_text, &asset).ok_or(UpdateError::DownloadFailed)?;

    let artifact_bytes = runner(&artifact_url).map_err(|_| UpdateError::DownloadFailed)?;
    if artifact_bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(UpdateError::DownloadFailed);
    }
    if sha256_hex(&artifact_bytes) != expected {
        return Err(UpdateError::ChecksumMismatch);
    }

    replace_binary(current_exe, &artifact_bytes)?;
    Ok(version)
}

/// 原子替换（design D3）：写临时 → 旧文件 rename 为 .bak → 临时 rename 就位。
/// 任一步失败即中止；`.bak` 已生成时现状仍可手动回退。
fn replace_binary(current_exe: &std::path::Path, bytes: &[u8]) -> Result<(), UpdateError> {
    let directory = current_exe.parent().ok_or_else(|| {
        UpdateError::FileSystem("current executable has no parent directory".into())
    })?;
    let file_name = current_exe
        .file_name()
        .ok_or_else(|| UpdateError::FileSystem("current executable has no file name".into()))?;
    let temporary = directory.join(format!("{}.update-tmp", file_name.to_string_lossy()));
    let backup = directory.join(format!("{}.bak", file_name.to_string_lossy()));

    fs::write(&temporary, bytes).map_err(|error| {
        UpdateError::FileSystem(format!("cannot write temporary file: {error}"))
    })?;
    // Unix 必须继承现有二进制的权限（含执行位），否则自升级后不可跑（评审 F1）。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = fs::metadata(current_exe).map_err(|error| {
            UpdateError::FileSystem(format!("cannot read current binary mode: {error}"))
        })?;
        fs::set_permissions(
            &temporary,
            fs::Permissions::from_mode(metadata.permissions().mode()),
        )
        .map_err(|error| {
            UpdateError::FileSystem(format!("cannot set permissions on update: {error}"))
        })?;
    }
    if backup.exists() {
        let _ = fs::remove_file(&backup);
    }
    fs::rename(current_exe, &backup).map_err(|error| {
        UpdateError::FileSystem(format!("cannot back up current binary: {error}"))
    })?;
    if let Err(error) = fs::rename(&temporary, current_exe) {
        // 就位失败：回退备份，保持现状可用（fail closed 的最后一道）；
        // 回滚也失败时至少告知 .bak 位置（评审 F2）。
        let rollback = fs::rename(&backup, current_exe);
        let hint = match rollback {
            Ok(()) => String::new(),
            Err(_) => format!("; previous binary preserved at {}", backup.display()),
        };
        return Err(UpdateError::FileSystem(format!(
            "cannot install update: {error}{hint}"
        )));
    }
    Ok(())
}

/// 生产下载通道：ureq 同步 GET，限读上限（design D1）。
pub fn ureq_runner() -> impl Fn(&str) -> Result<Vec<u8>, UpdateError> {
    // ureq 3 的 native-tls 从不自动启用，必须显式配在 agent 上，
    // 否则 https 下载在运行时才失败；根证书用系统证书库（同 ADR-0011 口径）。
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent = ureq::config::Config::builder()
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .tls_config(tls)
        .build()
        .new_agent();
    move |url| {
        let response = agent
            .get(url)
            .call()
            .map_err(|_| UpdateError::DownloadFailed)?;
        let mut body = Vec::new();
        let mut reader = response
            .into_parts()
            .1
            .into_reader()
            .take((MAX_ARTIFACT_BYTES + 1) as u64);
        std::io::Read::read_to_end(&mut reader, &mut body)
            .map_err(|_| UpdateError::DownloadFailed)?;
        if body.len() > MAX_ARTIFACT_BYTES {
            return Err(UpdateError::DownloadFailed);
        }
        Ok(body)
    }
}

/// 当前可执行文件路径；更新入口用。
pub fn current_exe_path() -> Result<PathBuf, UpdateError> {
    std::env::current_exe().map_err(|error| {
        UpdateError::FileSystem(format!("cannot locate current executable: {error}"))
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn platform_triple_matches_release_convention() {
        let triple = platform_triple();
        match std::env::consts::OS {
            "macos" => assert!(triple.ends_with("-apple-darwin")),
            "linux" => assert!(triple.ends_with("-unknown-linux-gnu")),
            "windows" => assert!(triple.ends_with("-pc-windows-msvc")),
            _ => {}
        }
        assert!(triple.starts_with(std::env::consts::ARCH));
    }

    #[test]
    fn artifact_name_carries_version_and_platform() {
        let name = artifact_name("0.1.0");
        assert!(name.starts_with("dilu-0.1.0-"));
        if std::env::consts::OS == "windows" {
            assert!(name.ends_with(".exe"));
        }
    }

    #[test]
    fn select_asset_url_accepts_only_release_domain() {
        let release = json!({
            "tag_name": "v0.1.0",
            "assets": [
                {"name": artifact_name("0.1.0"),
                 "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.1.0/{}", artifact_name("0.1.0"))},
                {"name": format!("{}.sha256", artifact_name("0.1.0")),
                 "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.1.0/{}.sha256", artifact_name("0.1.0"))}
            ]
        });
        let (version, url) = select_asset_url(&release).expect("asset selected");
        assert_eq!(version, "0.1.0");
        assert!(url.starts_with(DOWNLOAD_URL_PREFIX));
    }

    #[test]
    fn select_asset_url_rejects_foreign_domain_and_missing_asset() {
        // 同名资产但 URL 不在 Releases 域内 → 拒绝（design D2）。
        let foreign = json!({
            "tag_name": "v0.1.0",
            "assets": [
                {"name": artifact_name("0.1.0"),
                 "browser_download_url": "https://evil.example.com/dilu-0.1.0.bin"}
            ]
        });
        assert_eq!(select_asset_url(&foreign), None);
        // 没有匹配平台的资产 → None。
        let missing = json!({
            "tag_name": "v0.1.0",
            "assets": [
                {"name": "dilu-9.9.9-unknown-unknown",
                 "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}9.9.9/dilu-9.9.9-unknown-unknown")}
            ]
        });
        assert_eq!(select_asset_url(&missing), None);
    }

    #[test]
    fn expected_checksum_parses_two_column_format() {
        let asset = artifact_name("0.1.0");
        let digest = "a".repeat(64);
        let text = format!("{digest}  {asset}\nother-deadbeef  other-file\n");
        assert_eq!(
            expected_checksum(&text, &asset).as_deref(),
            Some(digest.as_str())
        );
        // 大写摘要归一为小写。
        let upper = format!("{}\n", digest.to_uppercase());
        let upper_line = format!("{}  {asset}\n", digest.to_uppercase());
        let _ = upper;
        assert_eq!(
            expected_checksum(&upper_line, &asset).as_deref(),
            Some(digest.as_str())
        );
        // 非法摘要（长度/字符）与缺失行 → None。
        assert_eq!(expected_checksum("short  file\n", &asset), None);
        assert_eq!(expected_checksum(&format!("zz  {asset}\n"), &asset), None);
        assert_eq!(
            expected_checksum(&format!("{digest}  other\n"), &asset),
            None
        );
    }

    #[test]
    fn checksum_mismatch_aborts_without_replacing() {
        // 负向验收：校验和不匹配 → ChecksumMismatch，现有文件字节不变。
        let workspace = tempfile::tempdir().expect("tempdir");
        let exe = workspace.path().join("dilu");
        std::fs::write(&exe, b"original-binary").expect("write original");
        let good = "a".repeat(64);
        let asset = artifact_name("0.1.2");
        let responses: std::collections::HashMap<String, Vec<u8>> = [
            (
                API_LATEST_URL.to_owned(),
                json!({
                    "tag_name": "v0.1.2",
                    "assets": [
                        {"name": asset.clone(), "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.1.2/{asset}")},
                        {"name": format!("{asset}.sha256"), "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.1.2/{asset}.sha256")}
                    ]
                })
                .to_string()
                .into_bytes(),
            ),
            (format!("{DOWNLOAD_URL_PREFIX}0.1.2/{asset}.sha256"), format!("{good}  {asset}\n").into_bytes()),
            (format!("{DOWNLOAD_URL_PREFIX}0.1.2/{asset}"), b"tampered-payload".to_vec()),
        ]
        .into_iter()
        .collect();
        let runner = move |url: &str| {
            responses
                .get(url)
                .cloned()
                .ok_or(UpdateError::DownloadFailed)
        };

        let error = run_update(&runner, &exe).expect_err("mismatch must abort");
        assert_eq!(error, UpdateError::ChecksumMismatch);
        assert_eq!(std::fs::read(&exe).expect("read back"), b"original-binary");
        assert!(!workspace.path().join("dilu.update-tmp").exists());
    }

    #[test]
    fn successful_update_replaces_and_keeps_backup() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let exe = workspace.path().join("dilu");
        std::fs::write(&exe, b"original-binary").expect("write original");
        let payload = b"new-binary-payload".to_vec();
        let digest = sha256_hex(&payload);
        let version = "0.2.0";
        let asset = artifact_name(version);
        let responses: std::collections::HashMap<String, Vec<u8>> = [
            (
                API_LATEST_URL.to_owned(),
                json!({
                    "tag_name": "v0.2.0",
                    "assets": [
                        {"name": asset.clone(), "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.2.0/{asset}")},
                        {"name": format!("{asset}.sha256"), "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.2.0/{asset}.sha256")}
                    ]
                })
                .to_string()
                .into_bytes(),
            ),
            (format!("{DOWNLOAD_URL_PREFIX}0.2.0/{asset}.sha256"), format!("{digest}  {asset}\n").into_bytes()),
            (format!("{DOWNLOAD_URL_PREFIX}0.2.0/{asset}"), payload),
        ]
        .into_iter()
        .collect();
        let runner = move |url: &str| {
            responses
                .get(url)
                .cloned()
                .ok_or(UpdateError::DownloadFailed)
        };

        let updated = run_update(&runner, &exe).expect("update succeeds");
        assert_eq!(updated, "0.2.0");
        assert_eq!(
            std::fs::read(&exe).expect("read new"),
            b"new-binary-payload"
        );
        assert_eq!(
            std::fs::read(workspace.path().join("dilu.bak")).expect("read backup"),
            b"original-binary"
        );
        assert!(!workspace.path().join("dilu.update-tmp").exists());
    }

    #[test]
    fn expected_checksum_skips_blank_and_broken_lines() {
        let asset = artifact_name("0.1.0");
        let digest = "b".repeat(64);
        let text = format!("\n{digest}  {asset}\n\nshort-line\n\n");
        assert_eq!(
            expected_checksum(&text, &asset).as_deref(),
            Some(digest.as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn successful_update_preserves_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let workspace = tempfile::tempdir().expect("tempdir");
        let exe = workspace.path().join("dilu");
        std::fs::write(&exe, b"original-binary").expect("write original");
        std::fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).expect("chmod");
        let payload = b"new-binary".to_vec();
        let digest = sha256_hex(&payload);
        let asset = artifact_name("0.9.9");
        let responses: std::collections::HashMap<String, Vec<u8>> = [
            (
                API_LATEST_URL.to_owned(),
                json!({
                    "tag_name": "v0.9.9",
                    "assets": [
                        {"name": asset.clone(), "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.9.9/{asset}")},
                        {"name": format!("{asset}.sha256"), "browser_download_url": format!("{DOWNLOAD_URL_PREFIX}0.9.9/{asset}.sha256")}
                    ]
                })
                .to_string()
                .into_bytes(),
            ),
            (format!("{DOWNLOAD_URL_PREFIX}0.9.9/{asset}.sha256"), format!("{digest}  {asset}\n").into_bytes()),
            (format!("{DOWNLOAD_URL_PREFIX}0.9.9/{asset}"), payload),
        ]
        .into_iter()
        .collect();
        let runner = move |url: &str| {
            responses
                .get(url)
                .cloned()
                .ok_or(UpdateError::DownloadFailed)
        };
        run_update(&runner, &exe).expect("update succeeds");
        let mode = std::fs::metadata(&exe)
            .expect("metadata")
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "executable bit must survive the update");
    }

    #[test]
    fn platform_without_artifact_reports_not_found() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let exe = workspace.path().join("dilu");
        std::fs::write(&exe, b"original-binary").expect("write original");
        let responses: std::collections::HashMap<String, Vec<u8>> = [(
            API_LATEST_URL.to_owned(),
            json!({"tag_name": "v0.3.0", "assets": []})
                .to_string()
                .into_bytes(),
        )]
        .into_iter()
        .collect();
        let runner = move |url: &str| {
            responses
                .get(url)
                .cloned()
                .ok_or(UpdateError::DownloadFailed)
        };
        let error = run_update(&runner, &exe).expect_err("missing asset must fail");
        assert_eq!(error, UpdateError::ArtifactNotFound);
        assert_eq!(std::fs::read(&exe).expect("read back"), b"original-binary");
    }
}
