//! 审批引擎（approval-engine）：拦截器缝 + 授权缓存 + AI 代审建议。
//!
//! 三条硬语义（design D2/D4）：
//! - 拦截器只收紧：被档位拒绝的动作拦截器无权放行；
//! - fail closed：Ask 无 gateway、用户拒绝、超时、缓存损坏一律拒绝；
//! - 裁判建议永不直接放行或拦截：任何裁决结果都只用于组织询问文案，最终由用户定夺。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::events::{EventBus, emit_authorization_decision};
use crate::tools::{PermissionTier, ToolAction, ToolError, ToolErrorKind};

/// 拦截器裁决：放行 / 拒绝（带理由，理由会进工具错误的 detail）/ 升级询问。
/// Ask 可携带询问文案（如 AI 裁判理由）；最终放行与否仍由用户定夺。
#[derive(Clone)]
pub enum ApprovalDecision {
    Allow,
    Deny(String),
    Ask(Option<String>),
}

/// 用户询问结局；超时视同拒绝（fail closed）。
#[derive(Clone)]
pub enum PromptOutcome {
    Approved,
    Declined,
    TimedOut,
}

/// 询问请求：只带动作类型 + 目标摘要 + 文案，不含命令原文与凭据（裁判面/网关面最小化）。
pub struct PromptRequest {
    pub action_kind: String,
    pub target_digest: Option<String>,
    pub summary: String,
    /// AI 裁判给出的建议文案（仅文案，永不改变流程）。
    pub rationale: Option<String>,
}

/// 审批拦截器：在档位判定放行之后、工具执行之前被咨询，只能收紧。
pub trait ApprovalInterceptor: Send + Sync {
    fn decide(&self, action: &ToolAction, tier: PermissionTier) -> ApprovalDecision;

    /// Ask 被网关批准后回调（缓存拦截器借此记账）；Allow/Deny 路径不回调。
    fn note_approval(&self, _action: &ToolAction, _tier: PermissionTier) {}
}

/// Arc 共享形态的 blanket 转发（宿主 Arc<ApprovalGate> 直接入缝）。
impl<T: ApprovalInterceptor + ?Sized> ApprovalInterceptor for Arc<T> {
    fn decide(&self, action: &ToolAction, tier: PermissionTier) -> ApprovalDecision {
        (**self).decide(action, tier)
    }

    fn note_approval(&self, action: &ToolAction, tier: PermissionTier) {
        (**self).note_approval(action, tier);
    }
}

impl<T: ApprovalGateway + ?Sized> ApprovalGateway for Arc<T> {
    fn prompt(&self, request: PromptRequest) -> PromptOutcome {
        (**self).prompt(request)
    }
}

/// 用户询问网关（TUI 等）：headless 缺失时由宿主直接拒绝。
pub trait ApprovalGateway: Send + Sync {
    fn prompt(&self, request: PromptRequest) -> PromptOutcome;
}

/// 授权缓存条目：键 + 批准时档位 + 批准时间（epoch 秒）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheEntry {
    pub key: String,
    pub tier: PermissionTier,
    pub approved_at: String,
}

#[derive(Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    entries: Vec<CacheEntry>,
}

/// 缓存文件格式版本；不识别的版本整份失效（fail closed）。
const CACHE_VERSION: u32 = 1;

/// 缓存文件字节上限：超过按损坏处理，不整份读入内存。
const MAX_CACHE_FILE_BYTES: u64 = 1024 * 1024;

/// 授权缓存状态：从 `<workspace>/.dilu/approvals.json` 装载。
/// 损坏（解析失败/版本不识别）→ 全部失效并标记 corrupted（调用方可审计）。
pub struct ApprovalCacheState {
    pub(crate) entries: Mutex<Vec<CacheEntry>>,
    corrupted: AtomicBool,
    /// 装载时盘上文件的 mtime；热加载据此判断外部是否改过文件。
    /// Mutex 包住是因为 ApprovalCacheState 要跨线程共享（Arc），mtime 只是提示位，
    /// 竞态下多读一次盘无害。
    loaded_mtime: Mutex<Option<std::time::SystemTime>>,
}

impl ApprovalCacheState {
    /// 先 stat 后读：防止「读到旧内容却记下删除后的 None mtime」——
    /// 那会让下次 None==None 永不触发 refresh，旧批准滞留。
    /// stat 成功但读文本失败的竞态窗口方向安全：下次 mtime 不等再重读一次。
    pub fn load(dir: &Path) -> Self {
        let mtime = file_mtime(dir);
        Self::from_read_outcome(read_cache_text(dir), mtime)
    }

    /// 热加载检查：盘上 mtime 与装载时不一致 → 整份重读（外部编辑生效）。
    /// 文件已读不到（被删等）→ 清空 + corrupted 置位（fail closed：想保留缓存的
    /// 用户不该删文件，删了即全部重新询问且审计留痕）。
    /// 返回是否发生了重读（调用方据此审计）。
    pub fn refresh_from_disk(&self, dir: &Path) -> bool {
        let current = file_mtime(dir);
        if current == self.loaded_mtime() {
            return false;
        }
        let outcome = read_cache_text(dir);
        // 读不到 = 文件被删/不可达/越界：空缓存 + corrupted 置位（与 spec 口径一致）。
        let missing = !matches!(outcome, CacheText::Read(_));
        let reloaded = Self::from_read_outcome(outcome, current);
        if missing {
            reloaded.corrupted.store(true, Ordering::Release);
        }
        {
            let mut entries = self
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *entries = reloaded.entries();
        }
        self.corrupted.store(
            reloaded.corrupted.load(Ordering::Acquire),
            Ordering::Release,
        );
        *self
            .loaded_mtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = current;
        true
    }

    /// 装载/最近一次热重读时的盘上文件 mtime（热加载比对基准）。
    pub fn loaded_mtime(&self) -> Option<std::time::SystemTime> {
        *self
            .loaded_mtime
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 命中条件：键一致且请求档 ≤ 记录档（rank 单向覆盖：执行 > 写 > 读）。
    pub fn satisfies(&self, key: &str, tier: PermissionTier) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|entry| entry.key == key && tier.rank() <= entry.tier.rank())
    }

    /// 缓存文件是否损坏（装载/最近一次热重读时发现）；宿主据此审计 approval_cache 失效。
    pub fn corrupted(&self) -> bool {
        self.corrupted.load(Ordering::Acquire)
    }

    pub fn entries(&self) -> Vec<CacheEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 清空进程内条目（插件停用等场景）；持久文件由宿主决定是否重写。
    pub fn invalidate_all(&self) {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

/// 覆盖式持久化缓存条目到 `<workspace>/.dilu/approvals.json`。
/// 状态目录或缓存文件是符号链接/越界时直接拒绝，外部目标字节不变。
/// 原子写（guard-approval-integrity D1）：同目录独占临时文件 + rename 替换，
/// 中断不产生截断缓存；被替换目标若是目录/非空则 rename 失败并清理临时文件。
pub fn persist_cache(dir: &Path, entries: &[CacheEntry]) -> std::io::Result<()> {
    // 目录不存在交给下方 create_dir_all；存在但越界（符号链接/非目录/缓存文件异常）拒绝。
    let state_check = cache_state_dir(dir);
    if let Err(error) = state_check
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error);
    }
    let file = CacheFile {
        version: CACHE_VERSION,
        entries: entries.to_vec(),
    };
    let text = serde_json::to_string(&file)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    let target = dir.join(".dilu");
    std::fs::create_dir_all(&target)?;
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let mut temporary = None;
    for _ in 0..16 {
        let name = format!(
            ".approvals-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target.join(&name))
        {
            Ok(file) => {
                temporary = Some((name, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    let (temporary_name, mut file) = temporary.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temporary cache file collision",
        )
    })?;
    let result = (|| {
        use std::io::Write as _;
        file.write_all(text.as_bytes())?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = result {
        let _ = std::fs::remove_file(target.join(&temporary_name));
        return Err(error);
    }
    if let Err(error) = std::fs::rename(target.join(&temporary_name), target.join("approvals.json"))
    {
        let _ = std::fs::remove_file(target.join(&temporary_name));
        return Err(error);
    }
    Ok(())
}

/// 盘上缓存文件的 mtime（symlink 口径，与读路径一致）；读不到 = None。
fn file_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    std::fs::symlink_metadata(dir.join(".dilu").join("approvals.json"))
        .and_then(|metadata| metadata.modified())
        .ok()
}

/// 读缓存文本的三种结局。
enum CacheText {
    /// 正常读到文本。
    Read(String),
    /// 文件不存在（空缓存，不算损坏）。
    Missing,
    /// 不可读：越界/符号链接/超限/IO 失败，一律按损坏处理。
    Unreadable,
}

/// 校验缓存状态目录留在工作区内：`.dilu` 与其下的 `approvals.json`
/// 任一级是符号链接，或存在但不是目录/普通文件，即拒绝（fail closed）。
/// 返回状态目录路径供调用方继续访问。
fn cache_state_dir(workspace: &Path) -> std::io::Result<std::path::PathBuf> {
    let state = workspace.join(".dilu");
    let metadata = std::fs::symlink_metadata(&state)?;
    if !metadata.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "approval cache state directory is not a directory",
        ));
    }
    let cache = state.join("approvals.json");
    if let Ok(metadata) = std::fs::symlink_metadata(&cache)
        && (metadata.is_symlink() || !metadata.is_file())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "approval cache file is not a regular file",
        ));
    }
    Ok(state)
}

/// 读缓存文本：逐级符号链接/越界拒绝 + 1 MiB 限长（超限按损坏，不整份读入内存）。
fn read_cache_text(dir: &Path) -> CacheText {
    let state = match cache_state_dir(dir) {
        Ok(state) => state,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return CacheText::Missing,
        Err(_) => return CacheText::Unreadable,
    };
    let cache = state.join("approvals.json");
    let metadata = match std::fs::symlink_metadata(&cache) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return CacheText::Missing,
        Err(_) => return CacheText::Unreadable,
    };
    if metadata.len() > MAX_CACHE_FILE_BYTES {
        return CacheText::Unreadable;
    }
    match std::fs::File::open(&cache).and_then(|mut file| read_to_capped_string(&mut file)) {
        Ok(text) => CacheText::Read(text),
        Err(_) => CacheText::Unreadable,
    }
}

/// 限长读：超过 `MAX_CACHE_FILE_BYTES` 字节报错，避免无界拷贝。
fn read_to_capped_string(file: &mut std::fs::File) -> std::io::Result<String> {
    use std::io::Read;

    let mut buffer = Vec::new();
    file.take(MAX_CACHE_FILE_BYTES).read_to_end(&mut buffer)?;
    // 再读一字节仍有数据 = 超限（symlink_metadata 与读之间文件可被替换，以读到的为准）。
    if file.read(&mut [0u8; 1])? != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "approval cache file exceeds size cap",
        ));
    }
    String::from_utf8(buffer)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

impl ApprovalCacheState {
    /// 从读取结局构造；Unreadable/Missing 语义见 `read_cache_text`。
    fn from_read_outcome(outcome: CacheText, mtime: Option<std::time::SystemTime>) -> Self {
        let (entries, corrupted) = match outcome {
            CacheText::Missing => (Vec::new(), false),
            CacheText::Read(text) => match serde_json::from_str::<CacheFile>(&text) {
                Ok(file) if file.version == CACHE_VERSION => (file.entries, false),
                _ => (Vec::new(), true),
            },
            CacheText::Unreadable => (Vec::new(), true),
        };
        Self {
            entries: Mutex::new(entries),
            corrupted: AtomicBool::new(corrupted),
            loaded_mtime: Mutex::new(mtime),
        }
    }
}

/// 便捷查询：装载即查（无进程内状态）。
pub fn cache_satisfies(dir: &Path, key: &str, tier: PermissionTier) -> bool {
    ApprovalCacheState::load(dir).satisfies(key, tier)
}

/// 动作类型与目标摘要（audit-action-stream 口径，tools.rs 审计与裁判面共用同一份）。
pub fn action_audit_fields(action: &ToolAction) -> (&'static str, Option<String>) {
    // 单一口径委托：与 tools.rs 审计字段共用一份映射（recycle-bin-delete 接入时
    // 不再双写漏改；tools.rs::audit_action_fields 为 pub(crate) 单源）。
    crate::tools::audit_action_fields(action)
}

/// 询问摘要文案：只含动作类型与摘要，不含原文。
pub fn summarize_request(kind: &str, digest: Option<&str>) -> String {
    match digest {
        Some(digest) => format!("approve {kind} (target {digest})"),
        None => format!("approve {kind}"),
    }
}

/// 组装询问请求（tools.rs 宿主缝与复合拦截器共用）。
pub fn prompt_request(action: &ToolAction) -> PromptRequest {
    let (kind, digest) = action_audit_fields(action);
    PromptRequest {
        action_kind: kind.to_owned(),
        target_digest: digest.clone(),
        summary: summarize_request(kind, digest.as_deref()),
        rationale: None,
    }
}

/// 有总线才发射（None = 静默，测试构造零行为——仓内既有口径）。
fn emit_audit(
    bus: &Option<Arc<EventBus>>,
    action: &ToolAction,
    decision: &'static str,
    source: &'static str,
) {
    let (kind, digest) = action_audit_fields(action);
    emit_authorization_decision(bus.as_deref(), kind, digest.as_deref(), decision, source);
}

/// 审计落账的动作名：FromAction 按动作面映射（tools.rs 宿主缝口径）；
/// Fixed 用于动作名不由 ToolAction 决定的缝（如 plugin_manager 缝的
/// manage_plugins——历史账面如此，单源化必须逐字段保真）。
#[derive(Clone, Copy)]
pub(crate) enum ApprovalAuditName {
    FromAction,
    Fixed(&'static str),
}

impl ApprovalAuditName {
    /// 惰性取值：缝关闭（无拦截器）时不触碰动作面。
    fn resolve(self, action: &ToolAction) -> (&'static str, Option<String>) {
        match self {
            Self::FromAction => crate::tools::audit_action_fields(action),
            Self::Fixed(name) => (name, None),
        }
    }
}

/// 两缝审批树的保真差异（B3 单源化）：宿主工具缝与 plugin_manager 缝
/// 共用同一棵拦截决策树，历史偏差全部显式落在本结构，不靠注释对账。
#[derive(Clone, Copy)]
pub(crate) struct ApprovalSeamPolicy {
    /// 批准后是否调 note_approval（缓存记账）。plugin_manager 缝为 false：
    /// 动作面自身就是缓存控制面，批准不入缓存。
    pub note_approval: bool,
    /// Ask 询问是否透传拦截器的 rationale。宿主缝透传（AI 裁判文案进询问）；
    /// plugin_manager 缝固定 None。
    pub pass_rationale: bool,
    /// Some(source) = 询问结局（批准/拒绝/超时）补一条授权决策行；
    /// None = 不发。宿主缝为 Some("user_prompt")。
    pub prompt_outcome_source: Option<&'static str>,
    /// 询问被拒/超时是否补记 denied（source=approval_interceptor）。
    /// plugin_manager 缝为 true；宿主缝已有询问结局行，不再重复。
    pub decline_denial_audit: bool,
    /// Deny 错误文案前缀。plugin_manager 缝为 Some("approval denied")；
    /// 宿主缝裸文案（理由直接进错误 detail）。
    pub deny_prefix: Option<&'static str>,
}

/// 审批拦截决策树的唯一样本（approval-engine design D2）：两缝各带
/// policy 调用本函数，行为逐分支与原双实现等价：
/// 拦截器缺席 = 缝关闭直接放行；Deny 带理由进错误 detail 并补审计；
/// Ask 无网关（headless）fail closed；Ask 有网关按询问结局定夺。
pub(crate) fn enforce_action_approval(
    bus: Option<&EventBus>,
    interceptor: Option<&dyn ApprovalInterceptor>,
    gateway: Option<&dyn ApprovalGateway>,
    action: &ToolAction,
    tier: PermissionTier,
    audit_name: ApprovalAuditName,
    policy: ApprovalSeamPolicy,
) -> Result<(), ToolError> {
    let Some(interceptor) = interceptor else {
        return Ok(());
    };
    let emit_denied = |decision: &'static str, source: &'static str| {
        let (action_name, target_digest) = audit_name.resolve(action);
        emit_authorization_decision(bus, action_name, target_digest.as_deref(), decision, source);
    };
    match interceptor.decide(action, tier) {
        ApprovalDecision::Allow => Ok(()),
        ApprovalDecision::Deny(reason) => {
            // 审批面补记（宪法 Article 8）：档位事件已记 allowed，此处以
            // source=approval_interceptor 补一条 denied，账面与结果一致。
            emit_denied("denied", "approval_interceptor");
            let detail = match policy.deny_prefix {
                Some(prefix) => format!("{prefix}: {reason}"),
                None => reason,
            };
            Err(ToolError::new(ToolErrorKind::AuthorizationDenied).with_message(detail))
        }
        ApprovalDecision::Ask(rationale) => match gateway {
            Some(gateway) => {
                let mut request = prompt_request(action);
                if policy.pass_rationale {
                    request.rationale = rationale;
                }
                let outcome = gateway.prompt(request);
                if let Some(source) = policy.prompt_outcome_source {
                    let approved = matches!(outcome, PromptOutcome::Approved);
                    emit_denied(if approved { "allowed" } else { "denied" }, source);
                }
                match outcome {
                    PromptOutcome::Approved => {
                        if policy.note_approval {
                            interceptor.note_approval(action, tier);
                        }
                        Ok(())
                    }
                    PromptOutcome::Declined | PromptOutcome::TimedOut => {
                        if policy.decline_denial_audit {
                            emit_denied("denied", "approval_interceptor");
                        }
                        Err(ToolError::new(ToolErrorKind::AuthorizationDenied)
                            .with_message("approval prompt declined or timed out".to_owned()))
                    }
                }
            }
            None => {
                // Ask 无网关（headless）：fail closed 拒绝并补记 denied。
                emit_denied("denied", "approval_interceptor");
                Err(ToolError::new(ToolErrorKind::AuthorizationDenied)
                    .with_message("approval required but no prompt gateway available".to_owned()))
            }
        },
    }
}

// ---------------------------------------------------------------------------
// 授权缓存拦截器：命中免询问；未命中透传内层；批准后落盘。
// ---------------------------------------------------------------------------

/// 缓存前置拦截器：缓存命中直接放行（审计 approval_cache）；未命中透传内层
/// 裁决（Ask 升级由宿主网关接，批准后经 note_approval 记账落盘）。
pub struct CachingInterceptor {
    dir: PathBuf,
    inner: Box<dyn ApprovalInterceptor>,
    event_bus: Option<Arc<EventBus>>,
    /// 共享缓存代（approval-cache 场景 3）：宿主（或测试）持同一 Arc，
    /// 插件停用等场景清空后本拦截器立即不再命中；None = 每次从盘重读。
    shared_cache: Option<Arc<ApprovalCacheState>>,
}

impl CachingInterceptor {
    pub fn new(dir: PathBuf, inner: Box<dyn ApprovalInterceptor>) -> Self {
        Self {
            dir,
            inner,
            event_bus: None,
            shared_cache: None,
        }
    }

    /// 接共享缓存代：命中与记账都走这份进程内状态；宿主在插件停用时
    /// 调 `invalidate_all` 即可让全部已批准动作立即重新询问。
    pub fn with_shared_cache(
        dir: PathBuf,
        inner: Box<dyn ApprovalInterceptor>,
        cache: Arc<ApprovalCacheState>,
    ) -> Self {
        Self {
            dir,
            inner,
            event_bus: None,
            shared_cache: Some(cache),
        }
    }

    /// 当前生效缓存：优先共享代（先做热加载检查，外部变更即时生效），否则从盘装载。
    fn cache(&self) -> ApprovalCacheState {
        match self.shared_cache.as_ref() {
            Some(cache) => {
                if cache.refresh_from_disk(&self.dir) {
                    // 外部变更已生效（含损坏失效）：审计留痕（不含命令原文与凭据）。
                    if let Some(bus) = self.event_bus.as_ref() {
                        bus.emit(&crate::events::LifecycleEvent::authorization_decision(
                            "approval_cache",
                            None,
                            "reloaded",
                            "approval_cache",
                        ));
                    }
                }
                ApprovalCacheState {
                    entries: Mutex::new(cache.entries()),
                    corrupted: AtomicBool::new(cache.corrupted()),
                    loaded_mtime: Mutex::new(cache.loaded_mtime()),
                }
            }
            None => ApprovalCacheState::load(&self.dir),
        }
    }

    /// 宿主接线审计总线；不接则静默（同仓内 event_bus 口径）。
    pub fn with_event_bus(mut self, bus: Arc<EventBus>) -> Self {
        self.event_bus = Some(bus);
        self
    }
}

impl ApprovalInterceptor for CachingInterceptor {
    fn decide(&self, action: &ToolAction, tier: PermissionTier) -> ApprovalDecision {
        let (kind, digest) = action_audit_fields(action);
        let key = format!("{kind}|{}", digest.as_deref().unwrap_or("none"));
        let cache = self.cache();
        if cache.satisfies(&key, tier) {
            emit_audit(&self.event_bus, action, "allowed", "approval_cache");
            return ApprovalDecision::Allow;
        }
        if cache.corrupted() {
            // 损坏失效（fail closed）：不视作命中，照常走询问；失效已审计。
            emit_audit(&self.event_bus, action, "denied", "approval_cache");
        }
        self.inner.decide(action, tier)
    }

    /// 宿主网关批准后记账：按批准时档位写缓存并落盘。
    /// 落盘失败仅丢磁盘持久（重启后需重新批准），内存条目已先写入、命中保留。
    /// 共享代路径：persist 成功后顺带清 corrupted 位并刷新 mtime——修后「删文件→
    /// 重新批准」会让 corrupted 残留到下次外部变更，成功落盘即恢复正常状态。
    fn note_approval(&self, action: &ToolAction, tier: PermissionTier) {
        let (kind, digest) = action_audit_fields(action);
        let key = format!("{kind}|{}", digest.as_deref().unwrap_or("none"));
        let entry = || CacheEntry {
            key: key.clone(),
            tier,
            approved_at: now_epoch_secs(),
        };
        if let Some(cache) = self.shared_cache.as_ref() {
            // 锁内直接 push 单条（guard-approval-integrity D2）：clone 全量再整体
            // 替换会让并发批准互相覆盖丢条目。
            cache
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(entry());
        }
        let cache = ApprovalCacheState::load(&self.dir);
        let mut entries = cache.entries();
        entries.push(entry());
        if persist_cache(&self.dir, &entries).is_ok() {
            // 共享代同步刷新装载 mtime：自身写盘不该触发下次 decide 误重读；
            // 成功落盘代表文件已恢复正常，corrupted 位一并清除。
            if let Some(shared) = self.shared_cache.as_ref() {
                shared.corrupted.store(false, Ordering::Release);
                *shared
                    .loaded_mtime
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = file_mtime(&self.dir);
            }
        }
    }
}

/// 批准时间戳：epoch 秒字符串（不引入时间库依赖；格式对命中逻辑无影响）。
fn now_epoch_secs() -> String {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => duration.as_secs().to_string(),
        Err(_) => "0".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// AI 代审（裁判模型）：建议永不直接放行或拦截。
// ---------------------------------------------------------------------------

/// 裁判传输缝：宿主把 Provider::complete 适配进来；测试注入替身。
pub trait ReviewTransport: Send + Sync {
    fn review_completion(&self, prompt: &str) -> Result<String, String>;
}

/// 裁决解析结果。
#[derive(Debug)]
pub struct ReviewVerdict {
    pub verdict: String,
    pub reason: String,
}

/// 裁判调用/解析失败（不改变流程：一律回落为询问用户）。
#[derive(Debug)]
pub struct ReviewError(String);

impl std::fmt::Display for ReviewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ReviewError {}

/// AI 裁判：prompt 只含动作类型 + 目标摘要（不含命令原文与文件内容——裁判面最小化）。
pub struct AiReviewer<T> {
    transport: T,
}

impl<T: ReviewTransport> AiReviewer<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }

    fn review_inner(&self, action: &ToolAction) -> Result<ReviewVerdict, ReviewError> {
        let (kind, digest) = action_audit_fields(action);
        let prompt = format!(
            "You are a safety reviewer. Action kind: {kind}. Target digest: {}. \
             Reply with JSON only: {{\"verdict\":\"allow\"|\"deny\",\"reason\":\"...\"}}.",
            digest.as_deref().unwrap_or("none"),
        );
        let text = self
            .transport
            .review_completion(&prompt)
            .map_err(ReviewError)?;
        let value: serde_json::Value =
            serde_json::from_str(&text).map_err(|error| ReviewError(error.to_string()))?;
        let verdict = value
            .get("verdict")
            .and_then(|field| field.as_str())
            .ok_or_else(|| ReviewError("missing verdict field".to_owned()))?
            .to_owned();
        let reason = value
            .get("reason")
            .and_then(|field| field.as_str())
            .unwrap_or_default()
            .to_owned();
        Ok(ReviewVerdict { verdict, reason })
    }
}

impl<T: ReviewTransport + Send + Sync> ActionReviewer for AiReviewer<T> {
    fn review(&self, action: &ToolAction) -> Result<ReviewVerdict, ReviewError> {
        self.review_inner(action)
    }
}

/// 裁判抽象（供 ReviewingInterceptor 擦除泛型）。
pub trait ActionReviewer: Send + Sync {
    fn review(&self, action: &ToolAction) -> Result<ReviewVerdict, ReviewError>;
}

/// 裁判建议拦截器：无论裁判说什么（deny/allow/畸形/失败）都产出带理由的 Ask；
/// 放行与否交给外层（缓存命中/宿主网关/用户），裁判建议永不直接放行或拦截。
pub struct ReviewingInterceptor {
    reviewer: Box<dyn ActionReviewer>,
}

impl ReviewingInterceptor {
    pub fn new(reviewer: Box<dyn ActionReviewer>) -> Self {
        Self { reviewer }
    }
}

impl ApprovalInterceptor for ReviewingInterceptor {
    fn decide(&self, action: &ToolAction, _tier: PermissionTier) -> ApprovalDecision {
        let rationale = match self.reviewer.review(action) {
            Ok(verdict) => format!(
                "ai reviewer suggests `{}` ({})",
                verdict.verdict, verdict.reason
            ),
            Err(error) => format!("ai reviewer unavailable: {error}"),
        };
        ApprovalDecision::Ask(Some(rationale))
    }
}

/// 恒问拦截器（always_ask 语义）：每个新动作都升级询问，缓存命中除外。
pub struct AlwaysAskInterceptor;

impl ApprovalInterceptor for AlwaysAskInterceptor {
    fn decide(&self, _action: &ToolAction, _tier: PermissionTier) -> ApprovalDecision {
        ApprovalDecision::Ask(None)
    }
}
