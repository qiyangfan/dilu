//! 读禁区策略（read-zones）：通用读路径的默认禁区、项目级追加禁区与
//! 损坏即全拒语义（design D1–D6）。纯路径形态判定，不读内容嗅探。

use std::path::Path;

use cap_std::fs::Dir;
use cap_std::time::SystemTime;
use serde::Deserialize;

/// 策略文件在保留区内的固定位置。
const POLICY_REL: (&str, &str) = (".dilu", "read-policy.json");
const MAX_POLICY_BYTES: u64 = 64 * 1024;

/// 单条策略判定结果：Allowed 之外一律拒（Poisoned 优先，fail closed）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DenyDecision {
    Allowed,
    /// 命中默认/追加清单。
    Denied,
    /// 策略文件损坏：所有通用读全拒（design D4）。
    Poisoned,
}

/// 读禁区清单（design D2）：凭据形态 ∪ `.dilu/**` ∪ 项目追加项。
/// `poisoned` 为真时 `is_denied` 恒返回 Poisoned（损坏即全拒）。
pub(crate) struct ReadPolicy {
    additional_denied: Vec<String>,
    poisoned: bool,
    /// 装载时的策略文件 mtime（无文件 = None）；仅测试热生效比对用（生产
    /// 每回合重装不需要，字段在非 test 编译下不读，故加 allow）。
    #[cfg_attr(not(test), allow(dead_code))]
    loaded_mtime: Option<SystemTime>,
}

#[derive(Deserialize)]
struct PolicyFile {
    #[serde(default)]
    additional_denied: Vec<String>,
}

impl ReadPolicy {
    /// 构造期装载一次：ToolContext 实际随每次工具调用重建（tools.rs 字段
    /// 注释同口径），装载即最新（design D6 的
    /// mtime 热生效由此天然成立；运行期无跨回合缓存）。
    /// 磁盘读失败（非不存在）= Poisoned 全拒，不 panic。
    pub(crate) fn load(workspace: &Dir) -> Self {
        let path = Path::new(POLICY_REL.0).join(POLICY_REL.1);
        let metadata = match workspace.metadata(&path) {
            Ok(metadata) => metadata,
            // 不存在 = 默认清单（凭据 ∪ .dilu/**）；其他元数据错误 = 全拒。
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Self::defaults();
            }
            Err(_) => return Self::poisoned_with(None),
        };
        let mtime = metadata.modified().ok();
        if metadata.len() > MAX_POLICY_BYTES {
            return Self::poisoned_with(mtime);
        }
        let file = match workspace.open(&path) {
            Ok(file) => file,
            Err(_) => return Self::poisoned_with(mtime),
        };
        let mut text = String::new();
        use std::io::Read as _;
        if file
            .take(MAX_POLICY_BYTES + 1)
            .read_to_string(&mut text)
            .is_err()
            || text.len() as u64 > MAX_POLICY_BYTES
        {
            return Self::poisoned_with(mtime);
        }
        match serde_json::from_str::<PolicyFile>(&text) {
            Ok(policy) if policy.additional_denied.iter().all(|p| is_valid_pattern(p)) => Self {
                additional_denied: policy.additional_denied,
                poisoned: false,
                loaded_mtime: mtime,
            },
            // 解析失败或含非法 pattern = 全拒（design D4）。
            _ => Self::poisoned_with(mtime),
        }
    }

    fn defaults() -> Self {
        Self {
            additional_denied: Vec::new(),
            poisoned: false,
            loaded_mtime: None,
        }
    }

    fn poisoned_with(mtime: Option<SystemTime>) -> Self {
        Self {
            additional_denied: Vec::new(),
            poisoned: true,
            loaded_mtime: mtime,
        }
    }

    /// 装载后策略文件是否又变过（测试热生效用；生产每回合重装不需要）。
    #[cfg(test)]
    pub(crate) fn stale(&self, workspace: &Dir) -> bool {
        let path = Path::new(POLICY_REL.0).join(POLICY_REL.1);
        let current = workspace
            .metadata(&path)
            .ok()
            .and_then(|metadata| metadata.modified().ok());
        current != self.loaded_mtime
    }

    pub(crate) fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// 按工作区内解析后的目标检查策略，防止工作区符号链接别名绕过禁区。
    pub(crate) fn is_denied_in_workspace(&self, workspace: &Dir, path: &Path) -> DenyDecision {
        match workspace.canonicalize(path) {
            Ok(resolved) => self.is_denied(&resolved),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => self.is_denied(path),
            Err(_) => self.is_denied(path),
        }
    }

    /// 纯路径形态判定：Poisoned 优先；随后默认清单（凭据形态 + `.dilu`
    /// 首段，大小写不敏感）；最后项目追加 glob（并集，只增不减，design D3）。
    pub(crate) fn is_denied(&self, path: &Path) -> DenyDecision {
        if self.poisoned {
            return DenyDecision::Poisoned;
        }
        if crate::tools::file::is_credential_like_path(path) {
            return DenyDecision::Denied;
        }
        // 归一化后再判保留区（review P0-1，单源 normalized_path_segments）：
        // `./.dilu/x`、`a/../.dilu/x` 的原始首段不是 `.dilu`，不过滤 CurDir、
        // 不解析 ParentDir 就判首段会被绕过；cap-std 打开时这些形态在
        // workspace 内照常落到保留区。
        let segments = normalized_path_segments(path);
        if first_segment_is_dilu(&segments) {
            return DenyDecision::Denied;
        }
        for pattern in &self.additional_denied {
            let pattern_segments: Vec<&str> = pattern.split('/').collect();
            if glob_match_optional(&pattern_segments, &segments) {
                return DenyDecision::Denied;
            }
        }
        DenyDecision::Allowed
    }
}

/// 路径段归一化（保留区判定的单源纯函数，file.rs 守卫与 ReadPolicy 共用）：
/// 过滤 CurDir（`./` 合法且落点不变）；`..` 弹上一段（弹空后仍拒弹，`..`
/// 出 workspace 由 Io 层拦截，这里只需保证归一后首段判定不被骗过）；
/// RootDir/Prefix 记 None（非工作区相对形态，非 UTF-8 段同为 None）。
/// 只做纯形态归一，不触文件系统。
pub(crate) fn normalized_path_segments(path: &Path) -> Vec<Option<&str>> {
    let mut segments: Vec<Option<&str>> = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => segments.push(part.to_str()),
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                segments.pop();
            }
            _ => segments.push(None),
        }
    }
    segments
}

/// 归一化后首段是否 `.dilu`（大小写不敏感，OsStr 字节比对口径与文件系统
/// 一致）；入参取 `normalized_path_segments` 的产物。
pub(crate) fn first_segment_is_dilu(segments: &[Option<&str>]) -> bool {
    segments
        .first()
        .is_some_and(|segment| segment.is_some_and(|part| part.eq_ignore_ascii_case(".dilu")))
}

/// 策略文件损坏时的统一拒读文案（fail closed）：read/edit/search 三处共用。
pub(crate) const POISONED_POLICY_MESSAGE: &str =
    "read policy is corrupted; fix or remove .dilu/read-policy.json";

/// 通用读路径的读禁区统一判定：命中禁区按拒因落账并返回类型化错误，
/// 策略损坏返回统一文案。read_file / edit_file 的读半段共用同一执行链路，
/// 防止两份复制在新增分支时漂移。拒因判定与 is_denied 的清单顺序同构
/// （凭据形态先查），凭据命中以 credential_policy 口径落账（P2：旧实现
/// 把补记分支留在调用方 enforce 之后，形成永不可达的死分支）。
pub(crate) fn enforce_read_policy(
    context: &crate::tools::ToolContext,
    action: &crate::tools::ToolAction,
    path: &Path,
) -> Result<(), crate::tools::ToolError> {
    match context
        .read_policy()
        .is_denied_in_workspace(context.workspace(), path)
    {
        DenyDecision::Allowed => {}
        DenyDecision::Denied => {
            if crate::tools::file::is_credential_like_path(path) {
                context.emit_credential_denial(action);
            } else {
                context.emit_read_policy_denial(action);
            }
            return Err(
                crate::tools::ToolError::new(crate::tools::ToolErrorKind::InvalidInput)
                    .with_message(format!("path is denied by read policy: {}", path.display())),
            );
        }
        DenyDecision::Poisoned => {
            return Err(
                crate::tools::ToolError::new(crate::tools::ToolErrorKind::InvalidInput)
                    .with_message(POISONED_POLICY_MESSAGE.to_owned()),
            );
        }
    }
    Ok(())
}

/// pattern 合法性：非空且不含空段（`a//b`）或悬空通配歧义（`**/` 之外的
/// 空段都算非法）；字符层面只做结构检查，不做语义检查。
fn is_valid_pattern(pattern: &str) -> bool {
    !pattern.is_empty() && pattern.split('/').all(|segment| !segment.is_empty())
}

/// 段内匹配：`*` 通配（不跨 `/`），逐字符双指针；ASCII 大小写不敏感。
fn segment_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().flat_map(|c| c.to_lowercase()).collect();
    let text: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_text = 0usize;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '*' || pattern[p] == text[t]) {
            if pattern[p] == '*' {
                star = Some(p);
                star_text = t;
                p += 1;
            } else {
                p += 1;
                t += 1;
            }
        } else if let Some(star_p) = star {
            p = star_p + 1;
            star_text += 1;
            t = star_text;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

/// 可选段版 glob（design D1）：`**` 跨任意段（含零段），`*` 段内任意字符，
/// ASCII 大小写不敏感；路径段可能非 UTF-8（None）。None 段只被字面量否定，
/// `*` 仍通配（非 UTF-8 段不匹配字面 pattern 段，少匹配 = 少拒，安全方向；
/// 保留区首段判定在归一化循环内用 OsStr 原始字节完成，不经此处）。
fn glob_match_optional(pattern: &[&str], segments: &[Option<&str>]) -> bool {
    match pattern.split_first() {
        None => segments.is_empty(),
        Some((head, tail)) => {
            if *head == "**" {
                (0..=segments.len()).any(|skip| glob_match_optional(tail, &segments[skip..]))
            } else {
                let (first, rest) = match segments.split_first() {
                    Some(split) => split,
                    None => return false,
                };
                let matched = match first {
                    Some(text) => segment_match(head, text),
                    // 非 UTF-8 段：字面段不匹配，`*` 段仍通配。
                    None => *head == "*",
                };
                matched && glob_match_optional(tail, rest)
            }
        }
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used))]
mod tests {
    use super::*;

    fn policy(patterns: &[&str]) -> ReadPolicy {
        ReadPolicy {
            additional_denied: patterns.iter().map(|p| (*p).to_owned()).collect(),
            poisoned: false,
            loaded_mtime: None,
        }
    }

    fn denied(patterns: &[&str], path: &str) -> bool {
        policy(patterns).is_denied(Path::new(path)) == DenyDecision::Denied
    }

    #[test]
    fn default_list_denies_dilu_and_credentials() {
        assert!(denied(&[], ".dilu/trust.json"));
        assert!(denied(&[], ".DILU/memory/MEMORY.md"));
        assert!(denied(&[], ".dilu/trash/entry/x.bin"));
        assert!(denied(&[], ".env"));
        assert!(denied(&[], "config/id_rsa"));
        assert!(denied(&[], "certs/server.pem"));
    }

    /// 归一化后判保留区（review P0-1）：`./` 与 `..` 伪装首段的绕过形态
    /// 全拒——cap-std 打开时这些路径照常落到保留区，判定必须同口径。
    #[test]
    fn normalized_traversal_forms_cannot_reach_dilu_zone() {
        assert!(denied(&[], "./.dilu/trust.json"));
        assert!(denied(&[], "././.dilu/trust.json"));
        assert!(denied(&[], "a/../.dilu/trust.json"));
        assert!(denied(&[], "x/../../.dilu/trust.json"));
        assert!(denied(&[], "src/../.DILU/memory/MEMORY.md"));
        // 归一化后首段不是 .dilu 的正常穿越仍放行。
        assert!(!denied(&[], "a/../src/main.rs"));
        assert!(!denied(&[], "./src/main.rs"));
    }

    /// 非 UTF-8 段与字面 pattern 段不匹配、`*` 段仍通配（review P2-3）。
    #[test]
    fn non_utf8_segment_matches_only_wildcard() {
        let raw: &[u8] = &[0xFF, b'x'];
        let os: &std::ffi::OsStr =
            <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(raw);
        let path = std::path::Path::new(os);
        let mut segments: Vec<Option<&str>> = Vec::new();
        for component in path.components() {
            if let std::path::Component::Normal(part) = component {
                segments.push(part.to_str());
            }
        }
        assert!(segments.contains(&None), "non-UTF-8 segment maps to None");
        // 字面 pattern 段不匹配非 UTF-8 段。
        assert!(!glob_match_optional(&["x"], &segments));
        // `*` 段仍通配。
        assert!(glob_match_optional(&["*"], &segments));
    }

    /// 非 ASCII pattern：Unicode 小写比对（中文/重音字母段名）。
    #[test]
    fn non_ascii_pattern_matches_case_insensitively() {
        assert!(denied(&["文档/**"], "文档/内部.md"));
        assert!(!denied(&["文档/**"], "src/main.rs"));
    }

    #[test]
    fn default_list_allows_normal_paths() {
        assert_eq!(
            policy(&[]).is_denied(Path::new("src/main.rs")),
            DenyDecision::Allowed
        );
        assert_eq!(
            policy(&[]).is_denied(Path::new(".dilu-tool-result-1-2.txt")),
            DenyDecision::Allowed
        );
    }

    #[test]
    fn additional_denied_single_star_within_segment() {
        assert!(denied(&["secrets/*"], "secrets/key.txt"));
        assert!(denied(&["secrets/*"], "secrets/KEY.TXT"));
        assert!(!denied(&["secrets/*"], "secrets/nested/key.txt"));
        assert!(!denied(&["secrets/*"], "src/secrets/key.txt"));
    }

    #[test]
    fn additional_denied_double_star_across_segments() {
        assert!(denied(&["vendor-secret/**"], "vendor-secret/key.txt"));
        assert!(denied(&["vendor-secret/**"], "vendor-secret/a/b/key.txt"));
        // `**` 零段匹配：目录本身也拒。
        assert!(denied(&["vendor-secret/**"], "vendor-secret"));
        assert!(!denied(&["vendor-secret/**"], "src/vendor-secret-safe/x"));
    }

    #[test]
    fn additional_denied_mixed_pattern() {
        assert!(denied(&["docs/**/internal-*"], "docs/a/b/internal-memo.md"));
        assert!(denied(&["docs/**/internal-*"], "docs/INTERNAL-MEMO.md"));
        assert!(!denied(&["docs/**/internal-*"], "docs/public.md"));
    }

    #[test]
    fn poisoned_denies_everything() {
        let mut poisoned = policy(&[]);
        poisoned.poisoned = true;
        assert_eq!(
            poisoned.is_denied(Path::new(" totally/normal.txt ")),
            DenyDecision::Poisoned
        );
    }

    #[test]
    fn pattern_validation_rejects_empty_segments() {
        assert!(is_valid_pattern("secrets/*"));
        assert!(is_valid_pattern("**"));
        assert!(!is_valid_pattern(""));
        assert!(!is_valid_pattern("a//b"));
        // 含空格的段是非空普通字符，合法。
        assert!(is_valid_pattern("a/ b"));
    }

    #[test]
    fn load_missing_file_is_defaults() {
        let temp = tempfile_dir();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();
        let policy = ReadPolicy::load(&dir);
        assert!(!policy.is_poisoned());
        assert_eq!(policy.is_denied(Path::new(".dilu/x")), DenyDecision::Denied);
    }

    #[test]
    fn load_policy_with_non_directory_parent_is_poisoned() {
        let temp = tempfile_dir();
        std::fs::write(temp.join(".dilu"), "not a directory").unwrap();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();

        assert!(ReadPolicy::load(&dir).is_poisoned());
    }

    #[test]
    fn load_oversized_policy_is_poisoned() {
        const MAX_BYTES: usize = 64 * 1024;
        let temp = tempfile_dir();
        std::fs::create_dir_all(temp.join(".dilu")).unwrap();
        let policy = format!("{{\"additional_denied\": []}}{}", " ".repeat(MAX_BYTES));
        std::fs::write(temp.join(".dilu/read-policy.json"), policy).unwrap();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();

        assert!(ReadPolicy::load(&dir).is_poisoned());
    }

    #[test]
    fn load_valid_policy_extends_denials() {
        let temp = tempfile_dir();
        std::fs::create_dir_all(temp.join(".dilu")).unwrap();
        std::fs::write(
            temp.join(".dilu").join("read-policy.json"),
            r#"{"additional_denied": ["vendor-secret/**"]}"#,
        )
        .unwrap();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();
        let policy = ReadPolicy::load(&dir);
        assert!(!policy.is_poisoned());
        assert!(policy.is_denied(Path::new("vendor-secret/key.txt")) == DenyDecision::Denied);
        assert_eq!(
            policy.is_denied(Path::new("src/main.rs")),
            DenyDecision::Allowed
        );
    }

    #[test]
    fn load_malformed_json_is_poisoned() {
        let temp = tempfile_dir();
        std::fs::create_dir_all(temp.join(".dilu")).unwrap();
        std::fs::write(temp.join(".dilu").join("read-policy.json"), "{oops").unwrap();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();
        let policy = ReadPolicy::load(&dir);
        assert!(policy.is_poisoned());
        assert_eq!(
            policy.is_denied(Path::new("normal.txt")),
            DenyDecision::Poisoned
        );
    }

    #[test]
    fn load_invalid_pattern_is_poisoned() {
        let temp = tempfile_dir();
        std::fs::create_dir_all(temp.join(".dilu")).unwrap();
        std::fs::write(
            temp.join(".dilu").join("read-policy.json"),
            r#"{"additional_denied": ["a//b"]}"#,
        )
        .unwrap();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();
        assert!(ReadPolicy::load(&dir).is_poisoned());
    }

    #[test]
    fn mtime_hot_reload_detected_by_stale() {
        let temp = tempfile_dir();
        std::fs::create_dir_all(temp.join(".dilu")).unwrap();
        std::fs::write(
            temp.join(".dilu").join("read-policy.json"),
            r#"{"additional_denied": []}"#,
        )
        .unwrap();
        let dir = Dir::open_ambient_dir(&temp, cap_std::ambient_authority()).unwrap();
        let policy = ReadPolicy::load(&dir);
        assert!(!policy.stale(&dir));
        // 修正文件后 mtime 变化 → 新一次 load 拿到新清单（热生效 = 每回合
        // 重新构造即最新；stale 只用于测试证明 mtime 可比）。
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(
            temp.join(".dilu").join("read-policy.json"),
            r#"{"additional_denied": ["x/**"]}"#,
        )
        .unwrap();
        assert!(policy.stale(&dir));
        assert!(ReadPolicy::load(&dir).is_denied(Path::new("x/y.txt")) == DenyDecision::Denied);
    }

    // 临时目录桩：不用 tempfile crate（依赖纪律），手搓唯一目录。
    fn tempfile_dir() -> std::path::PathBuf {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dilu-read-policy-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
