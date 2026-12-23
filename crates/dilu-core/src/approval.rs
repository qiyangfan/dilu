//! 审批引擎（approval-engine）：拦截器缝 + 授权缓存 + AI 代审建议。
//!
//! 三条硬语义（design D2/D4）：
//! - 拦截器只收紧：被档位拒绝的动作拦截器无权放行；
//! - fail closed：Ask 无 gateway、用户拒绝、超时、缓存损坏一律拒绝；
//! - 裁判建议永不直接放行或拦截：任何裁决结果都只用于组织询问文案，最终由用户定夺。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::events::EventBus;
use crate::tools::{PermissionTier, ToolAction};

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

/// 授权缓存状态：从 `<workspace>/.dilu/approvals.json` 装载。
/// 损坏（解析失败/版本不识别）→ 全部失效并标记 corrupted（调用方可审计）。
pub struct ApprovalCacheState {
    pub(crate) entries: Mutex<Vec<CacheEntry>>,
    corrupted: bool,
}

impl ApprovalCacheState {
    pub fn load(dir: &Path) -> Self {
        // 文件不存在 = 空缓存（首次使用），不算损坏。
        let Ok(text) = std::fs::read_to_string(dir.join(".dilu").join("approvals.json")) else {
            return Self {
                entries: Mutex::new(Vec::new()),
                corrupted: false,
            };
        };
        match serde_json::from_str::<CacheFile>(&text) {
            Ok(file) if file.version == CACHE_VERSION => Self {
                entries: Mutex::new(file.entries),
                corrupted: false,
            },
            _ => Self {
                entries: Mutex::new(Vec::new()),
                corrupted: true,
            },
        }
    }

    /// 命中条件：键一致且请求档 ≤ 记录档（rank 单向覆盖：执行 > 写 > 读）。
    pub fn satisfies(&self, key: &str, tier: PermissionTier) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|entry| entry.key == key && tier.rank() <= entry.tier.rank())
    }

    /// 缓存文件是否损坏（装载时发现）；宿主据此审计 approval_cache 失效。
    pub fn corrupted(&self) -> bool {
        self.corrupted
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
pub fn persist_cache(dir: &Path, entries: &[CacheEntry]) -> std::io::Result<()> {
    let file = CacheFile {
        version: CACHE_VERSION,
        entries: entries.to_vec(),
    };
    let text = serde_json::to_string(&file)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))?;
    let target = dir.join(".dilu");
    std::fs::create_dir_all(&target)?;
    std::fs::write(target.join("approvals.json"), text)
}

/// 便捷查询：装载即查（无进程内状态）。
pub fn cache_satisfies(dir: &Path, key: &str, tier: PermissionTier) -> bool {
    ApprovalCacheState::load(dir).satisfies(key, tier)
}

/// 动作类型与目标摘要（audit-action-stream 口径，tools.rs 审计与裁判面共用同一份）。
pub fn action_audit_fields(action: &ToolAction) -> (&'static str, Option<String>) {
    match action {
        ToolAction::ReadFile { path }
        | ToolAction::WriteFile { path }
        | ToolAction::EditFile { path } => {
            let name = match action {
                ToolAction::ReadFile { .. } => "read_file",
                ToolAction::WriteFile { .. } => "write_file",
                _ => "edit_file",
            };
            (
                name,
                Some(crate::events::digest_prefix(&path.to_string_lossy())),
            )
        }
        ToolAction::RunCommand { command, .. } => {
            ("run_command", Some(crate::events::digest_prefix(command)))
        }
        ToolAction::SearchFiles { query } => {
            ("search_files", Some(crate::events::digest_prefix(query)))
        }
        ToolAction::WebSearch { query } => {
            ("web_search", Some(crate::events::digest_prefix(query)))
        }
        ToolAction::ReadBackgroundTasks => ("read_background_tasks", None),
        ToolAction::Delegate { prompt, .. } => {
            ("delegate", Some(crate::events::digest_prefix(prompt)))
        }
        ToolAction::ReadContextControl => ("read_context_control", None),
        ToolAction::ManagePlugins => ("plugin_manager", None),
        ToolAction::McpCall { server, tool } => (
            "mcp_call",
            Some(crate::events::digest_prefix(&format!("{server}.{tool}"))),
        ),
    }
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
    if let Some(bus) = bus {
        let (kind, digest) = action_audit_fields(action);
        bus.emit(&crate::events::LifecycleEvent::authorization_decision(
            kind, digest, decision, source,
        ));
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

    /// 当前生效缓存：优先共享代，否则从盘装载。
    fn cache(&self) -> ApprovalCacheState {
        match self.shared_cache.as_ref() {
            Some(cache) => ApprovalCacheState {
                entries: std::sync::Mutex::new(cache.entries()),
                corrupted: cache.corrupted(),
            },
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
    /// 落盘失败只影响下次命中（会再问一次），方向安全。
    fn note_approval(&self, action: &ToolAction, tier: PermissionTier) {
        let (kind, digest) = action_audit_fields(action);
        let key = format!("{kind}|{}", digest.as_deref().unwrap_or("none"));
        let entry = || CacheEntry {
            key: key.clone(),
            tier,
            approved_at: now_epoch_secs(),
        };
        if let Some(cache) = self.shared_cache.as_ref() {
            let mut entries = cache.entries();
            entries.push(entry());
            *cache
                .entries
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = entries;
        }
        let cache = ApprovalCacheState::load(&self.dir);
        let mut entries = cache.entries();
        entries.push(entry());
        let _ = persist_cache(&self.dir, &entries);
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
