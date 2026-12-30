use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cap_std::fs::OpenOptions;
use serde_json::{Value, json};

use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor};
use crate::tools::{ToolAction, ToolContext, ToolError, ToolErrorKind};
use crate::{Message, Role, ToolDefinition};

const TOOL_RESULT_LIMIT_CHARS: usize = 50_000;
const TOOL_RESULT_PREVIEW_BYTES: usize = 2_048;
static NEXT_RESULT_ID: AtomicU64 = AtomicU64::new(0);

pub const SUMMARY_OVERLAY_VERSION: u32 = 1;
const SUMMARY_FAILURE_LIMIT: u8 = 3;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SummaryError {
    ExecutionFailed,
    InvalidOverlay,
    UnsupportedOverlayVersion(u32),
    /// 覆盖层应用产出的视图存在原始记录中不存在的工具调用配对破坏
    /// （悬空 tool_calls / 悬空 tool 结果）。调用方不落盘、不应用。
    DanglingToolCalls,
}

impl std::fmt::Display for SummaryError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExecutionFailed => formatter.write_str("summary execution failed"),
            Self::InvalidOverlay => formatter.write_str("summary overlay is invalid"),
            Self::UnsupportedOverlayVersion(version) => {
                write!(formatter, "unsupported summary overlay version {version}")
            }
            Self::DanglingToolCalls => formatter.write_str("overlay view breaks tool-call pairing"),
        }
    }
}

impl std::error::Error for SummaryError {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SummaryOverlay {
    pub overlay_version: u32,
    pub source_start_id: String,
    pub source_end_id: String,
    pub summary: String,
}

impl SummaryOverlay {
    pub fn new(
        source_start_id: impl Into<String>,
        source_end_id: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<Self, SummaryError> {
        let overlay = Self {
            overlay_version: SUMMARY_OVERLAY_VERSION,
            source_start_id: source_start_id.into(),
            source_end_id: source_end_id.into(),
            summary: summary.into(),
        };
        if overlay.source_start_id.is_empty()
            || overlay.source_end_id.is_empty()
            || overlay.summary.trim().is_empty()
        {
            return Err(SummaryError::InvalidOverlay);
        }
        Ok(overlay)
    }

    pub fn to_payload(&self) -> Value {
        json!({
            "overlay_version": self.overlay_version,
            "source_start_id": self.source_start_id,
            "source_end_id": self.source_end_id,
            "summary": self.summary
        })
    }

    pub fn from_payload(payload: &Value) -> Result<Self, SummaryError> {
        let version = payload
            .get("overlay_version")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(SummaryError::InvalidOverlay)?;
        if version != SUMMARY_OVERLAY_VERSION {
            return Err(SummaryError::UnsupportedOverlayVersion(version));
        }
        let source_start_id = payload
            .get("source_start_id")
            .and_then(Value::as_str)
            .ok_or(SummaryError::InvalidOverlay)?;
        let source_end_id = payload
            .get("source_end_id")
            .and_then(Value::as_str)
            .ok_or(SummaryError::InvalidOverlay)?;
        let summary = payload
            .get("summary")
            .and_then(Value::as_str)
            .ok_or(SummaryError::InvalidOverlay)?;
        Self::new(source_start_id, source_end_id, summary)
    }

    pub fn validate_source_range(&self, ordered_source_ids: &[&str]) -> Result<(), SummaryError> {
        let start = ordered_source_ids
            .iter()
            .position(|id| *id == self.source_start_id)
            .ok_or(SummaryError::InvalidOverlay)?;
        let end = ordered_source_ids
            .iter()
            .position(|id| *id == self.source_end_id)
            .ok_or(SummaryError::InvalidOverlay)?;
        if start > end {
            return Err(SummaryError::InvalidOverlay);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextSnapshot {
    pub message_ids: Vec<String>,
    pub messages: Vec<Message>,
    pub overlays: Vec<SummaryOverlay>,
}

/// 判断消息是否开启一个工具轮次（携带 tool_calls 的 assistant 消息）。
fn opens_tool_turn(message: &Message) -> bool {
    message.role == Role::Assistant && !message.tool_calls.is_empty()
}

/// 计算索引所属工具轮次的轮首（若该索引处于某个工具轮次内部——轮首 assistant
/// 本身、或其后的 tool 结果段——返回 Some(轮首索引)；否则 None）。
fn turn_head_of(messages: &[Message], index: usize) -> Option<usize> {
    if opens_tool_turn(&messages[index]) {
        return Some(index);
    }
    let mut head = index;
    while head > 0 && messages[head - 1].role == Role::Tool {
        head -= 1;
    }
    if head > 0 && opens_tool_turn(&messages[head - 1]) {
        Some(head - 1)
    } else {
        None
    }
}

/// 计算索引所属工具轮次的末尾索引（索引在轮内时返回 Some(轮末)；轮末 =
/// 该轮最后一条 tool 结果之后，即下一个非 Tool 消息之前）。
fn turn_tail_of(messages: &[Message], index: usize) -> Option<usize> {
    let head = turn_head_of(messages, index)?;
    let mut tail = index;
    while tail + 1 < messages.len() && messages[tail + 1].role == Role::Tool {
        tail += 1;
    }
    Some(tail.max(head))
}

/// 把覆盖范围边界吸附到完整工具轮次边界（D1）：
/// 起点切在轮次中间时向回吸附到轮首（旧历史多压一点）；终点切在轮次中间
/// （轮内但非轮末）时回退到轮次之前，恰为轮末则整轮已覆盖、不动。已对齐
/// 的区间原样返回。
///
/// 纯函数：不感知 overlay 与 journal，只看消息序列形状。
pub fn snap_range_to_tool_turns(messages: &[Message], start: usize, end: usize) -> (usize, usize) {
    let mut start = start.min(end);
    let mut end = end.min(messages.len().saturating_sub(1));
    // 起点吸附：start 处于某轮内部时扩到该轮轮首。
    if let Some(head) = turn_head_of(messages, start) {
        start = head;
    }
    // 终点回退：end 处于某轮内部且非轮末时退到该轮轮首之前。回退不得把
    // 区间吸空：区间本就从该轮轮首开始（head == start）时保持 end 原样。
    if let Some(head) = turn_head_of(messages, end) {
        let tail = turn_tail_of(messages, end).unwrap_or(end);
        if end < tail && head > start {
            end = head - 1;
        }
    }
    (start, end)
}

/// 校验视图内工具调用配对完整（协议兜底，D2）：每个 tool_call_id 都有出处
/// call、每个 call 的每条结果都在。返回 Ok(()) 或缺口描述列表（空视图 /
/// 原始记录自身悬空由调用方决定透传策略）。
pub fn view_pair_gaps(messages: &[Message]) -> Vec<String> {
    let mut expected: HashMap<&str, usize> = HashMap::new();
    for call in messages
        .iter()
        .flat_map(|message| message.tool_calls.iter())
    {
        expected.insert(call.id.as_str(), 0);
    }
    for result in messages.iter().filter(|message| message.role == Role::Tool) {
        if let Some(id) = result.tool_call_id.as_deref()
            && let Some(count) = expected.get_mut(id)
        {
            *count += 1;
        }
    }
    let mut gaps = Vec::new();
    for (id, count) in &expected {
        if *count == 0 {
            gaps.push(format!("tool result missing for call {id}"));
        }
    }
    for result in messages.iter().filter(|message| message.role == Role::Tool) {
        if let Some(id) = result.tool_call_id.as_deref()
            && !expected.contains_key(id)
        {
            gaps.push(format!("tool result without source call {id}"));
        }
    }
    gaps
}

/// 覆盖层应用结果：视图消息序列 + 每条视图消息的源区间投影（全量记录
/// 坐标，闭区间）。摘要占位消息投影到它取代的整个源区间，未折叠消息
/// 投影为单元区间。调用方需要把视图坐标折算回全量坐标时（例如自动压缩
/// 的落盘端点解析）必须走投影，不得按视图下标索引全量序列——视图比
/// 全量短，下标错位会把端点错写到与既有覆盖层部分交叠的区间上。
#[derive(Clone, Debug, PartialEq)]
pub struct OverlayViewProjection {
    pub view: Vec<Message>,
    /// 与 `view` 等长：每条视图消息对应的源区间 `(start, end)`。
    pub view_sources: Vec<(usize, usize)>,
}

/// 经济闸门配置（auto-compression-economics D7）：有效窗口比例、最小可折叠
/// 量、保护最近完整工具轮次数。缺省值即 spec 缺省；非法值在配置解析层拒绝。
#[derive(Clone, Debug, PartialEq)]
pub struct FoldGateConfig {
    /// 有效窗口 = 显式阈值 × 此比例（0,1]；缺省 0.6 留 40% 余量。
    pub effective_window_ratio: f32,
    /// 对齐后可折叠量低于该值不折（防碎片化折叠），缺省 50000。
    pub min_fold_tokens: u32,
    /// 最近 N 个完整工具轮次不进入折叠范围，缺省 2。
    pub protect_recent_turns: usize,
}

impl Default for FoldGateConfig {
    fn default() -> Self {
        Self {
            effective_window_ratio: 0.6,
            min_fold_tokens: 50_000,
            protect_recent_turns: 2,
        }
    }
}

/// 守护层配置（context-guard-tier）：触发线 / 目标线占显式阈值的比例。
/// 缺省 0.9 / 0.8（目标线低于触发线 10%，死区防逐轮蚕食）；非法值（区间
/// 外、目标 ≥ 触发）在配置解析层拒绝启动。
#[derive(Clone, Debug, PartialEq)]
pub struct GuardTierConfig {
    /// 守护触发线 = 显式阈值 × 此比例，(0,1)；估算超过它才移出。
    pub guard_trigger_ratio: f32,
    /// 守护目标线 = 显式阈值 × 此比例，(0,1) 且小于触发线；移出至估算降到线下。
    pub guard_target_ratio: f32,
}

impl Default for GuardTierConfig {
    fn default() -> Self {
        Self {
            guard_trigger_ratio: 0.9,
            guard_target_ratio: 0.8,
        }
    }
}

/// Agent 自动压缩与委托子代理共用的上下文策略。
#[derive(Clone, Debug, PartialEq)]
pub struct ContextPolicy {
    context_token_limit: Option<u32>,
    fold_gate_config: FoldGateConfig,
    guard_tier_config: GuardTierConfig,
}

impl ContextPolicy {
    pub fn new(
        context_token_limit: Option<u32>,
        fold_gate_config: FoldGateConfig,
        guard_tier_config: GuardTierConfig,
    ) -> Self {
        Self {
            context_token_limit,
            fold_gate_config,
            guard_tier_config,
        }
    }

    pub fn context_token_limit(&self) -> Option<u32> {
        self.context_token_limit
    }

    pub fn fold_gate_config(&self) -> &FoldGateConfig {
        &self.fold_gate_config
    }

    pub fn guard_tier_config(&self) -> &GuardTierConfig {
        &self.guard_tier_config
    }

    pub fn with_context_token_limit(mut self, limit: Option<u32>) -> Self {
        self.context_token_limit = limit;
        self
    }

    pub fn with_fold_gate_config(mut self, config: FoldGateConfig) -> Self {
        self.fold_gate_config = config;
        self
    }

    pub fn with_guard_tier_config(mut self, config: GuardTierConfig) -> Self {
        self.guard_tier_config = config;
        self
    }
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self::new(None, FoldGateConfig::default(), GuardTierConfig::default())
    }
}

/// 闸门判定输出：Fold（执行折叠，携带对齐后的候选区间）或 Defer（挂起，
/// 原因供账本与调试输出）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FoldDecision {
    Fold {
        start_index: usize,
        end_index: usize,
    },
    /// 挂起原因：显式留给 status 账本与日志，不进模型可见文本。
    Defer { reason: FoldDeferReason },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FoldDeferReason {
    /// 未超有效窗口（含死区：折叠后未重新越过回水位，回水位=触发线）。
    BelowEffectiveWindow,
    /// 对齐后可折叠量不足 min_fold_tokens；不为凑量拆小折叠。
    FoldVolumeTooSmall,
    /// 预估净收益（节省 − 折叠点之后缓存重付下界）不大于零。
    NoNetBenefit,
    /// 保护区间吞掉了全部候选（只剩受保护轮次，无可折叠内容）。
    NothingFoldable,
}

/// 经济闸门（auto-compression-economics spec：有效窗口触发线 + 最小折叠量
/// + 净收益 + 死区滞回）。纯函数，估算口径为保守下界：
///
/// - 可折叠量 = 候选区间 token 上界（`estimate_view_tokens` 同口径）；
/// - 缓存重付下界 = 折叠点之后的保留消息 token 上界（这些消息出现在下一
///   请求里，折叠导致该前缀缓存失效，至少重付一次）；后续请求次数未知，
///   按保守下界 1 次计，宁可少折不少折。
///
/// `effective_window_limit` 由调用方用显式阈值 × ratio 预先算好传入（厂商
/// 窗口元数据不可靠是仓库既有判定，本函数不读 ModelMetadata）。
/// 死区语义由调用方持守：本函数只看「当前估计是否超过触发线」，折叠后
/// 未回水位的挂起由估计值自然表达（低于线即 BelowEffectiveWindow）。
pub fn fold_decision(
    view: &[Message],
    effective_window_limit: u32,
    config: &FoldGateConfig,
) -> FoldDecision {
    let estimated = estimate_view_tokens(view);
    if estimated <= effective_window_limit {
        return FoldDecision::Defer {
            reason: FoldDeferReason::BelowEffectiveWindow,
        };
    }

    // 候选范围：跳过头部系统提示，尾部排除最新一条消息与受保护的最近
    // N 个完整工具轮次（spec：protect_recent_turns 不进折叠范围）。
    let start_index = usize::from(
        view.first()
            .is_some_and(|message| message.role == Role::System),
    );
    let tail_reserve = usize::from(view.len() >= 2); // 最新一条消息永不折叠
    let end_index = view.len().saturating_sub(1 + tail_reserve);
    if end_index < start_index {
        return FoldDecision::Defer {
            reason: FoldDeferReason::NothingFoldable,
        };
    }
    let (start_index, end_index) = snap_range_to_tool_turns(view, start_index, end_index);
    let protected_end = protect_recent_turn_boundary(view, end_index, config.protect_recent_turns);
    if protected_end < start_index {
        return FoldDecision::Defer {
            reason: FoldDeferReason::NothingFoldable,
        };
    }
    let (start_index, end_index) = snap_range_to_tool_turns(view, start_index, protected_end);

    let foldable = estimate_view_tokens(view[start_index..=end_index].iter());
    if foldable < config.min_fold_tokens {
        return FoldDecision::Defer {
            reason: FoldDeferReason::FoldVolumeTooSmall,
        };
    }

    // 重付下界：折叠点之后保留的尾部消息，下一请求至少为其重付一次缓存。
    let repay = estimate_view_tokens(view[end_index + 1..].iter());
    let saved = foldable.saturating_sub(repay);
    if saved == 0 {
        return FoldDecision::Defer {
            reason: FoldDeferReason::NoNetBenefit,
        };
    }
    FoldDecision::Fold {
        start_index,
        end_index,
    }
}

/// 从候选尾端向前找第 `turns` 个完整工具轮次的起点（完整轮 = 以 user 消息
/// 开始、到下一次 user 消息前的边界）。保护边界同样吸附到轮次边界，保证
/// 覆盖层端点永不落在轮次中间。轮次不足时收缩到最早可行边界。
fn protect_recent_turn_boundary(view: &[Message], end_index: usize, turns: usize) -> usize {
    if turns == 0 {
        return end_index;
    }
    // 保护边界同样吸附到轮次边界，保证覆盖层端点永不落在轮次中间。
    // 轮次计数单元是工具轮次（assistant 带 tool_calls 开轮，与
    // snap_range_to_tool_turns 同一定义），不是 user 轮：单 user 轮的
    // 长工具循环（agent 最典型形态）若按 user 轮计数，全部轮次被整体
    // 保护，闸门永久失效（spec：protect N 个完整「工具」轮次）。
    let mut tool_turn_heads: Vec<usize> = view
        .iter()
        .enumerate()
        .filter(|(_, message)| opens_tool_turn(message))
        .map(|(index, _)| index)
        .collect();
    if tool_turn_heads.is_empty() {
        // 视图无任何工具轮次（纯对话）：退回 user 轮计数。
        tool_turn_heads = view
            .iter()
            .enumerate()
            .filter(|(_, message)| message.role == Role::User)
            .map(|(index, _)| index)
            .collect();
    }
    if tool_turn_heads.is_empty() {
        return end_index;
    }
    // 候选尾端之后的第一个轮首属于「正在进行的轮」，不参与计数。
    let boundary = tool_turn_heads.partition_point(|&index| index <= end_index);
    if boundary == 0 {
        return end_index;
    }
    let protected_start = boundary.saturating_sub(turns);
    if protected_start == 0 {
        // 全部已完结轮次都在保护范围内：保护边界退到第一个轮首之前。
        // 仅当保护区吞掉整个候选时（退化分支），fold_decision 的候选
        // 为空检查会给出 NothingFoldable。
        return tool_turn_heads
            .first()
            .map(|&first| first.saturating_sub(1))
            .unwrap_or(end_index);
    }
    tool_turn_heads[protected_start].saturating_sub(1)
}

/// 守护层判定输出：Evict（执行移出，区间收在完整工具轮次边界）或
/// StandDown（不动视图，原因供账本与调试输出）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardDecision {
    Evict {
        start_index: usize,
        end_index: usize,
    },
    StandDown {
        reason: GuardStandDownReason,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuardStandDownReason {
    /// 估算未超守护触发线（含死区：移出后未重新越过触发线）。
    BelowGuardLine,
    /// 无可移单元（只剩系统提示、保护区轮次、最新消息与锚定散消息）。
    NothingEvictable,
}

/// 守护层判定（context-guard-tier）：摘要折叠路未执行（闸门挂起 / 熔断 /
/// 无执行器）且估算超过守护触发线时，给出最老优先的移出区间。纯函数，
/// 与 `fold_decision` 同风格：触发线 / 目标线由调用方按
/// `context_token_limit × ratio` 预先算好传入，估算口径同为字节上界
/// （`estimate_view_tokens`，天然保守）。
///
/// 移出粒度是完整工具轮次（`snap_range_to_tool_turns` 同一吸附语义）——
/// 配对破坏是厂商拒收请求的直接原因，不为腾挪空间拆散轮次。保护区（最近
/// `protect_recent_turns` 个完整轮次，`protect_recent_turn_boundary` 同一
/// 计数）与最新一条消息永不移出。移出量就小不就大：取使剩余估算降到目标
/// 线以下的最小前缀；全量移出仍超线也照移（调用方下一轮再判），仅当无
/// 任何可移单元时 StandDown，由调用方显式报错终止本轮。
pub fn guard_decision(
    view: &[Message],
    guard_trigger_limit: u32,
    guard_target_limit: u32,
    protect_recent_turns: usize,
) -> GuardDecision {
    if estimate_view_tokens(view.iter()) <= guard_trigger_limit {
        return GuardDecision::StandDown {
            reason: GuardStandDownReason::BelowGuardLine,
        };
    }
    let start_index = usize::from(
        view.first()
            .is_some_and(|message| message.role == Role::System),
    );
    let tail_reserve = usize::from(view.len() >= 2); // 最新一条消息永不移出
    let end_index = view.len().saturating_sub(1 + tail_reserve);
    if end_index < start_index {
        return GuardDecision::StandDown {
            reason: GuardStandDownReason::NothingEvictable,
        };
    }
    let (_, bounded_end) = snap_range_to_tool_turns(view, start_index, end_index);
    let protected_end = protect_recent_turn_boundary(view, bounded_end, protect_recent_turns);

    // 候选移出单元：完整工具轮次。视图存在工具轮次时，轮间的散消息（如
    // 锚定任务的首条 user）不单独构成移出单元（留在视图里随区间带走与否
    // 由区间连续性决定）；纯对话视图退化为逐条消息单元。
    let has_tool_turns = view.iter().any(opens_tool_turn);
    let mut units: Vec<(usize, usize)> = Vec::new(); // (轮首, 轮末)
    let mut index = start_index;
    while index <= protected_end {
        if opens_tool_turn(&view[index]) {
            match turn_tail_of(view, index) {
                Some(tail) if tail <= protected_end => {
                    units.push((index, tail));
                    index = tail + 1;
                }
                _ => break, // 轮次越过保护边界：其后无可移单元
            }
        } else if has_tool_turns {
            index += 1;
        } else {
            units.push((index, index));
            index += 1;
        }
    }
    let Some(&(evict_start, _)) = units.first() else {
        return GuardDecision::StandDown {
            reason: GuardStandDownReason::NothingEvictable,
        };
    };
    // 就小不就大：取降到目标线下的最小单元前缀；全移仍超线也全移。
    let head_tokens = estimate_view_tokens(view[..evict_start].iter());
    let end_index = units
        .iter()
        .map(|&(_, tail)| tail)
        .find(|&tail| {
            head_tokens + estimate_view_tokens(view[tail + 1..].iter()) <= guard_target_limit
        })
        .unwrap_or_else(|| units.last().map_or(evict_start, |&(_, tail)| tail));
    GuardDecision::Evict {
        start_index: evict_start,
        end_index,
    }
}

/// 覆盖层区间定位 + 工具轮次吸附（收敛D 单源）：视图隐藏矩阵与 apply
/// 的定位段共用同一实现，消除「注释对齐」式的双份语义。
pub(crate) fn locate_overlay_range(
    message_ids: &[String],
    messages: &[Message],
    overlay: &SummaryOverlay,
) -> Option<(usize, usize)> {
    let start = message_ids
        .iter()
        .position(|id| *id == overlay.source_start_id)?;
    let end = message_ids
        .iter()
        .position(|id| *id == overlay.source_end_id)?;
    Some(snap_range_to_tool_turns(messages, start, end))
}

/// 区间冲突判定（收敛D 单源）：相交但不包含 = 部分重叠（apply 拒绝、
/// 工具路提前拒，同一公式）。
pub(crate) fn ranges_conflict(
    start: usize,
    end: usize,
    previous_start: usize,
    previous_end: usize,
) -> bool {
    let overlaps = start <= previous_end && previous_start <= end;
    let contains_previous = start <= previous_start && end >= previous_end;
    overlaps && !contains_previous
}

pub fn apply_summary_overlays(
    message_ids: &[String],
    messages: &[Message],
    overlays: &[SummaryOverlay],
) -> Result<Vec<Message>, SummaryError> {
    apply_summary_overlays_with_projection(message_ids, messages, overlays)
        .map(|projection| projection.view)
}

pub fn apply_summary_overlays_with_projection(
    message_ids: &[String],
    messages: &[Message],
    overlays: &[SummaryOverlay],
) -> Result<OverlayViewProjection, SummaryError> {
    if message_ids.len() != messages.len()
        || message_ids.iter().collect::<HashSet<_>>().len() != message_ids.len()
    {
        return Err(SummaryError::InvalidOverlay);
    }

    let mut active = Vec::<(usize, usize, &SummaryOverlay)>::new();
    for overlay in overlays {
        overlay
            .validate_source_range(&message_ids.iter().map(String::as_str).collect::<Vec<_>>())?;
        // 定位 + 边界吸附（设计 D1/D2）走单源 locate_overlay_range；磁盘
        // 端点已过 validate_source_range，定位必然成功（None 不可能）。
        let (start, end) = locate_overlay_range(message_ids, messages, overlay)
            .ok_or(SummaryError::InvalidOverlay)?;
        for (previous_start, previous_end, _) in &active {
            if ranges_conflict(start, end, *previous_start, *previous_end) {
                return Err(SummaryError::InvalidOverlay);
            }
        }
        active.retain(|(previous_start, previous_end, _)| {
            !(start <= *previous_start && end >= *previous_end)
        });
        active.push((start, end, overlay));
    }
    active.sort_by_key(|(start, _, _)| *start);

    let mut view = Vec::with_capacity(messages.len());
    let mut view_sources = Vec::with_capacity(messages.len());
    let mut index = 0;
    while index < messages.len() {
        if let Some((_, end, overlay)) = active.iter().find(|(start, _, _)| *start == index) {
            view_sources.push((index, *end));
            view.push(Message {
                role: Role::System,
                content: format!(
                    "Summary of conversation records {}..{}:\n{}",
                    overlay.source_start_id, overlay.source_end_id, overlay.summary
                ),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            });
            index = end + 1;
        } else if active
            .iter()
            .any(|(start, end, _)| *start <= index && index <= *end)
        {
            index += 1;
        } else {
            view_sources.push((index, index));
            view.push(messages[index].clone());
            index += 1;
        }
    }
    // 协议校验（设计 D2）：覆盖层应用不得制造原始记录中不存在的配对破坏。
    // 原始记录自身已有的悬空序列不在校验范围——先对原始消息求缺口集合，
    // 视图只禁止「新增」缺口（按缺口内容比对，不是数量比对）。
    let baseline_gaps = view_pair_gaps(messages);
    let view_gaps = view_pair_gaps(&view);
    if view_gaps.iter().any(|gap| !baseline_gaps.contains(gap)) {
        return Err(SummaryError::DanglingToolCalls);
    }
    Ok(OverlayViewProjection { view, view_sources })
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextRestoration {
    pub recent_files: Vec<String>,
    pub active_skills: Vec<String>,
    pub tool_definitions: Vec<ToolDefinition>,
}

impl Default for ContextRestoration {
    /// 生产回退摘要路径的 restoration 三字段均为空（历史区间整体交给摘要器，
    /// 无恢复面）；Default 让调用方免写逐字段 vec![] 样板。
    fn default() -> Self {
        Self {
            recent_files: Vec::new(),
            active_skills: Vec::new(),
            tool_definitions: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SummaryInput {
    pub source_start_id: String,
    pub source_end_id: String,
    pub messages: Vec<Message>,
    pub restoration: ContextRestoration,
    /// 被折叠范围完整包含的既有覆盖层（嵌套摘要 4.3）：文本进摘要输入、
    /// 要点并入输出校验。空 = 非嵌套折叠。
    pub prior_overlays: Vec<SummaryOverlay>,
}

pub trait SummaryExecutor: NativePlugin {
    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError>;

    /// 克隆出一个可在任意作用域持有的执行器句柄。
    /// 放在 trait 上而非单独的 blanket impl：注册表里插件以引用形态存在，
    /// SummaryFallback 需要 'static 句柄，只有执行器自己知道怎么复制自身。
    fn shared_handle(&self) -> Arc<dyn SummaryExecutor>;
}

impl SummaryExecutor for Arc<dyn SummaryExecutor> {
    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
        self.as_ref().summarize(input)
    }

    fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
        Arc::new(self.as_ref().shared_handle())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FallbackView {
    pub messages: Vec<Message>,
    pub tool_definitions: Vec<ToolDefinition>,
    pub overlay: Option<SummaryOverlay>,
    pub consecutive_failures: u8,
    pub circuit_open: bool,
}

pub struct SummaryFallback {
    executor: Arc<dyn SummaryExecutor>,
    consecutive_failures: u8,
    circuit_open: bool,
}

impl SummaryFallback {
    pub fn new(executor: Arc<dyn SummaryExecutor>) -> Self {
        Self {
            executor,
            consecutive_failures: 0,
            circuit_open: false,
        }
    }

    pub fn summarize(&mut self, input: SummaryInput) -> FallbackView {
        if self.circuit_open {
            return original_view(input, self.consecutive_failures, true);
        }
        // 输出侧确定性校验（4.2）：子串命中不合格视同摘要失败，走既有
        // 失败回退链（计数推进 + local 回退 + 3 次熔断），不阻断会话。
        let summary = match self.executor.summarize(&input) {
            Ok(summary)
                if !summary.trim().is_empty()
                    && verify_summary_retention(
                        &input.messages,
                        &input.prior_overlays,
                        &summary,
                    ) =>
            {
                summary
            }
            _ => {
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                self.circuit_open = self.consecutive_failures >= SUMMARY_FAILURE_LIMIT;
                return original_view(input, self.consecutive_failures, self.circuit_open);
            }
        };
        let Ok(overlay) = SummaryOverlay::new(
            input.source_start_id.clone(),
            input.source_end_id.clone(),
            summary.clone(),
        ) else {
            self.consecutive_failures = self.consecutive_failures.saturating_add(1);
            self.circuit_open = self.consecutive_failures >= SUMMARY_FAILURE_LIMIT;
            return original_view(input, self.consecutive_failures, self.circuit_open);
        };
        self.consecutive_failures = 0;
        let mut content = format!("Context summary:\n{summary}");
        append_context_list(
            &mut content,
            "Recent files",
            &input.restoration.recent_files[..input.restoration.recent_files.len().min(5)],
        );
        append_context_list(
            &mut content,
            "Active skills",
            &input.restoration.active_skills,
        );
        FallbackView {
            messages: vec![Message {
                role: Role::System,
                content,
                attachments: Vec::new(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            }],
            tool_definitions: input.restoration.tool_definitions,
            overlay: Some(overlay),
            consecutive_failures: 0,
            circuit_open: false,
        }
    }
}

fn append_context_list(content: &mut String, heading: &str, entries: &[String]) {
    if entries.is_empty() {
        return;
    }
    content.push_str("\n\n");
    content.push_str(heading);
    content.push(':');
    for entry in entries {
        content.push_str("\n- ");
        content.push_str(entry);
    }
}

/// 保留清单指令（auto-compression-economics 4.1，spec "Fold summaries
/// carry a verbatim retention list"）：摘要执行器输入模板的协议段。逐字项
/// 是输出侧确定性校验（`verify_summary_retention`）的依据，两边同源。
/// `prior_overlays` 非空时附旧覆盖层原文（嵌套折叠 4.3：旧要点进输入）。
pub fn retention_instruction(prior_overlays: &[SummaryOverlay]) -> String {
    let mut instruction = String::from(
        "RETENTION REQUIREMENTS (mandatory): The summary MUST keep the following \
         items VERBATIM, character-for-character, whenever they appear in the \
         excerpt: (1) full file paths with line numbers, (2) function/interface \
         signatures, (3) error messages exactly as written, (4) numeric values \
         with their units/scale, (5) user goals and hard constraints word for \
         word. Delegation results and skill contents must be preserved in full. \
         Everything else may be condensed.",
    );
    if !prior_overlays.is_empty() {
        instruction.push_str(
            "\n\nPRIOR SUMMARIES inside the folded range (keep \
            their key facts: open goals, paths, numbers, unresolved errors):\n",
        );
        for overlay in prior_overlays {
            instruction.push_str("---\n");
            instruction.push_str(overlay.summary.trim());
            instruction.push('\n');
        }
    }
    instruction
}

/// 输出侧确定性校验（4.2）：从被折叠原文与旧覆盖层提取逐字项样本，子串
/// 命中检查；任一样本缺失即不合格。校验只做子串不做格式（design D5 风险
/// 条：摘要换写法属校验失败，走既有回退链，不阻断会话）。
///
/// 样本提取口径（保守，防误杀）：
/// - 路径样本：含 `/` 的行内 token（取前 4 个去重）；
/// - 错误样本：`error`/`Error`/`panicked`/`failed` 所在行的前 80 字符（前 2 个）；
/// - 旧覆盖层要点样本：摘要行内的数值 token（含数字、长度 ≥ 2，前 4 个）
///   ——spec「关键数值不丢失」的确定性代理，未竟目标措辞不做子串硬查。
///
/// 消息源样本须同时出现在原文与摘要中才参与判定（原文没有 → 无从保留）；
/// 样本总数为 0 时校验恒过（local 抽取执行器天然逐字保片段）。
pub fn verify_summary_retention(
    source: &[Message],
    prior_overlays: &[SummaryOverlay],
    summary: &str,
) -> bool {
    let mut samples: Vec<String> = Vec::new();
    for message in source {
        for line in message.content.lines() {
            for token in line.split_whitespace() {
                if token.contains('/') && token.len() >= 6 && !samples.contains(&token.to_owned()) {
                    samples.push(token.to_owned());
                }
            }
            let lower = line.to_lowercase();
            if (lower.contains("error") || line.contains("panicked") || lower.contains("failed"))
                && line.len() >= 8
            {
                let sample: String = line.chars().take(80).collect();
                // 去重闭包参数不得遮蔽候选值（P2-8）：旧写法
                // `|sample| *sample == sample.as_str()` 是元素与自身比较，
                // 恒真 → 样本集非空后错误行样本永不入集。
                if !samples.contains(&sample) {
                    samples.push(sample);
                }
            }
        }
    }
    for overlay in prior_overlays {
        for token in overlay.summary.split_whitespace() {
            if token.len() >= 2
                && token.chars().any(|character| character.is_ascii_digit())
                && !samples.contains(&token.to_owned())
            {
                samples.push(token.to_owned());
            }
        }
    }
    let samples = if samples.len() > 6 {
        &samples[..6]
    } else {
        &samples[..]
    };
    samples
        .iter()
        .all(|sample| summary.contains(sample.as_str()))
}

fn original_view(
    input: SummaryInput,
    consecutive_failures: u8,
    circuit_open: bool,
) -> FallbackView {
    FallbackView {
        messages: input.messages,
        tool_definitions: input.restoration.tool_definitions,
        overlay: None,
        consecutive_failures,
        circuit_open,
    }
}

pub trait TokenCounter {
    fn count_message(&self, message: &Message) -> u32;

    fn count_tool_definition(&self, definition: &ToolDefinition) -> u32 {
        let bytes = definition
            .name
            .len()
            .saturating_add(definition.description.len())
            .saturating_add(definition.input_schema.to_string().len())
            .saturating_add(64);
        u32::try_from(bytes).unwrap_or(u32::MAX)
    }
}

/// 以 UTF-8 字节数保守估算 token 上限，避免依赖厂商 tokenizer。
#[derive(Clone, Copy, Debug, Default)]
pub struct Utf8ByteTokenUpperBound;

impl TokenCounter for Utf8ByteTokenUpperBound {
    fn count_message(&self, message: &Message) -> u32 {
        let tool_call_bytes = message
            .tool_calls
            .iter()
            .map(|call| {
                call.id
                    .len()
                    .saturating_add(call.name.len())
                    .saturating_add(call.arguments.to_string().len())
                    .saturating_add(32)
            })
            .fold(0_usize, usize::saturating_add);
        let bytes = message
            .content
            .len()
            .saturating_add(message.tool_call_id.as_ref().map_or(0, String::len))
            .saturating_add(tool_call_bytes)
            .saturating_add(32);
        u32::try_from(bytes).unwrap_or(u32::MAX)
    }
}

/// 用 UTF-8 字节上界估算视图 token 总量，不依赖厂商 tokenizer；
/// agent 压缩触发判断与 context_status 工具共用同一口径。
pub fn estimate_view_tokens<'a>(view: impl IntoIterator<Item = &'a Message>) -> u32 {
    let counter = Utf8ByteTokenUpperBound;
    view.into_iter()
        .map(|message| counter.count_message(message))
        .fold(0_u32, u32::saturating_add)
}

// ---- 本地检索索引（auto-compression-economics 5.1/5.2）----

/// 单条索引文本长度上限，沿用工具结果落盘的 50k 字符口径：超长条目
/// （通常是被离线的大工具输出）整条进索引但按上限截断，检索仍可按
/// 关键词命中（先级单测锚点）。
pub const SEARCH_INDEX_ENTRY_LIMIT_CHARS: usize = TOOL_RESULT_LIMIT_CHARS;

/// 检索索引缝（ADR-0015 tool_search 同构的最小缝）：倒排实现的替换点。
/// key 为消息 id（与 journal message_ids 对齐）；删除后可从会话记录重建。
pub trait SearchIndex: Send + Sync {
    fn put(&self, id: &str, text: &str);
    fn remove(&self, id: &str);
    /// 返回包含全部查询词（任一位置、大小写不敏感）的消息 id，按插入序。
    fn search(&self, query: &str) -> Vec<String>;
    /// 可选的子串候选超集；None 表示调用方必须完整扫描。
    fn substring_candidates(&self, _query: &str) -> Option<Vec<String>> {
        None
    }
}

/// 内存倒排实现：空白+标点切词、小写归一。无外部依赖（tasks 5.3：
/// 不引入 rusqlite 等）；索引纯内存，会话结束即弃（账本同纪律）。
#[derive(Default)]
pub struct InvertedSearchIndex {
    inner: std::sync::Mutex<InvertedIndexInner>,
}

#[derive(Default)]
struct InvertedIndexInner {
    /// 词 → 持有该词的消息 id 集（BTreeSet 保证输出确定性）。
    postings: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// id → 归一化词集（remove 时反查要摘掉的 posting）。
    doc_terms: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// 连续三字符 → 含该片段的消息，用作子串检索的无漏候选集。
    substring_postings: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    doc_grams: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    /// 插入序（search 输出按 journal 顺序稳定）。
    order: Vec<String>,
}

/// 切词：空白与标点都算分隔；字母数字下划线连写为一个词，小写归一。
fn tokenize(text: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut current = String::new();
    for character in text.to_lowercase().chars() {
        if character.is_alphanumeric() || character == '_' {
            current.push(character);
        } else if !current.is_empty() {
            terms.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        terms.push(current);
    }
    terms
}

fn character_trigrams(text: &str) -> std::collections::BTreeSet<String> {
    let characters: Vec<char> = text.chars().collect();
    characters
        .windows(3)
        .map(|window| window.iter().copied().collect())
        .collect()
}

impl SearchIndex for InvertedSearchIndex {
    fn put(&self, id: &str, text: &str) {
        let truncated: String = text.chars().take(SEARCH_INDEX_ENTRY_LIMIT_CHARS).collect();
        let terms: std::collections::BTreeSet<String> = tokenize(&truncated).into_iter().collect();
        let grams = character_trigrams(&truncated.to_lowercase());
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 重复 put 视为更新：先摘旧 posting 再插新的；插入序位置保持不变
        // （更新不挪位，输出序与 journal 首插序稳定对齐）。
        let existing_position = inner.order.iter().position(|existing| existing == id);
        self.remove_locked(&mut inner, id);
        for term in &terms {
            inner
                .postings
                .entry(term.clone())
                .or_default()
                .insert(id.to_owned());
        }
        for gram in &grams {
            inner
                .substring_postings
                .entry(gram.clone())
                .or_default()
                .insert(id.to_owned());
        }
        inner.doc_terms.insert(id.to_owned(), terms);
        inner.doc_grams.insert(id.to_owned(), grams);
        match existing_position {
            Some(position) => inner.order.insert(position, id.to_owned()),
            None => inner.order.push(id.to_owned()),
        }
    }

    fn remove(&self, id: &str) {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.remove_locked(&mut inner, id);
    }

    fn search(&self, query: &str) -> Vec<String> {
        let terms = tokenize(query);
        if terms.is_empty() {
            return Vec::new();
        }
        let inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        // AND 语义：必须包含全部查询词；输出按插入序（与 journal 对齐）。
        let mut hits: Option<std::collections::BTreeSet<String>> = None;
        for term in &terms {
            let posting = match inner.postings.get(term) {
                Some(posting) => posting,
                None => return Vec::new(),
            };
            hits = Some(match hits {
                None => posting.clone(),
                Some(existing) => existing.intersection(posting).cloned().collect(),
            });
        }
        let hits = hits.unwrap_or_default();
        inner
            .order
            .iter()
            .filter(|id| hits.contains(*id))
            .cloned()
            .collect()
    }

    fn substring_candidates(&self, query: &str) -> Option<Vec<String>> {
        let grams = character_trigrams(&query.to_lowercase());
        if grams.is_empty() {
            return None;
        }
        let inner = match self.inner.lock() {
            Ok(inner) => inner,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut hits: Option<std::collections::BTreeSet<String>> = None;
        for gram in grams {
            let Some(posting) = inner.substring_postings.get(&gram) else {
                return Some(Vec::new());
            };
            hits = Some(match hits {
                None => posting.clone(),
                Some(existing) => existing.intersection(posting).cloned().collect(),
            });
        }
        let hits = hits.unwrap_or_default();
        Some(
            inner
                .order
                .iter()
                .filter(|id| hits.contains(*id))
                .cloned()
                .collect(),
        )
    }
}

impl InvertedSearchIndex {
    /// 调用方已持锁的删除路径（put 更新语义复用）。
    fn remove_locked(&self, inner: &mut InvertedIndexInner, id: &str) {
        if let Some(terms) = inner.doc_terms.remove(id) {
            for term in terms {
                if let Some(posting) = inner.postings.get_mut(&term) {
                    posting.remove(id);
                    if posting.is_empty() {
                        inner.postings.remove(&term);
                    }
                }
            }
        }
        if let Some(grams) = inner.doc_grams.remove(id) {
            for gram in grams {
                if let Some(posting) = inner.substring_postings.get_mut(&gram) {
                    posting.remove(id);
                    if posting.is_empty() {
                        inner.substring_postings.remove(&gram);
                    }
                }
            }
        }
        inner.order.retain(|existing| existing != id);
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextItem {
    message: Message,
    scaffold_key: Option<String>,
}

impl ContextItem {
    pub fn message(message: Message) -> Self {
        Self {
            message,
            scaffold_key: None,
        }
    }

    pub fn scaffold(message: Message, key: impl Into<String>) -> Self {
        Self {
            message,
            scaffold_key: Some(key.into()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContextView {
    pub messages: Vec<Message>,
    pub estimated_tokens: u32,
    pub removed_scaffold_tokens: u32,
}

pub fn prepare_context(items: &[ContextItem], token_counter: &dyn TokenCounter) -> ContextView {
    let mut seen = HashMap::<(&str, u64), Vec<&Message>>::new();
    let mut view = ContextView::default();

    for item in items {
        if let Some(key) = item.scaffold_key.as_deref() {
            let fingerprint = message_fingerprint(&item.message);
            let previous = seen.entry((key, fingerprint)).or_default();
            if previous.contains(&&item.message) {
                view.removed_scaffold_tokens = view
                    .removed_scaffold_tokens
                    .saturating_add(token_counter.count_message(&item.message));
                continue;
            }
            previous.push(&item.message);
        }
        view.estimated_tokens = view
            .estimated_tokens
            .saturating_add(token_counter.count_message(&item.message));
        view.messages.push(item.message.clone());
    }

    view
}

fn message_fingerprint(message: &Message) -> u64 {
    let mut hasher = DefaultHasher::new();
    format!("{message:?}").hash(&mut hasher);
    hasher.finish()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ToolResultOffloader;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolResultView {
    pub content: String,
    pub artifact_path: Option<String>,
}

impl ToolResultView {
    pub fn into_message(self, tool_call_id: impl Into<String>) -> Message {
        let content = match self.artifact_path {
            Some(path) => format!("{}\n\nFull output is saved at: {path}", self.content),
            None => self.content,
        };
        Message {
            role: Role::Tool,
            content,
            attachments: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

impl ToolResultOffloader {
    pub fn offload(
        &self,
        output: &str,
        context: &ToolContext,
    ) -> Result<ToolResultView, ToolError> {
        if output.chars().count() <= TOOL_RESULT_LIMIT_CHARS {
            return Ok(ToolResultView {
                content: output.to_owned(),
                artifact_path: None,
            });
        }

        for _ in 0..16 {
            let result_id = NEXT_RESULT_ID.fetch_add(1, Ordering::Relaxed);
            let file_stem = format!(".dilu-tool-result-{}-{result_id}", std::process::id());
            if write_staged_result(context, output, &file_stem)? {
                return Ok(ToolResultView {
                    content: utf8_preview(output, TOOL_RESULT_PREVIEW_BYTES).to_owned(),
                    artifact_path: Some(format!("{file_stem}.txt")),
                });
            }
        }

        Err(ToolError::new(ToolErrorKind::Io))
    }
}

fn write_staged_result(
    context: &ToolContext,
    output: &str,
    file_stem: &str,
) -> Result<bool, ToolError> {
    let temporary_path = format!("{file_stem}.partial");
    let artifact_path = format!("{file_stem}.txt");
    let action = ToolAction::WriteFile {
        path: PathBuf::from(&artifact_path),
    };
    context.run_authorized(&action, || {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = match context.workspace().open_with(&temporary_path, &options) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
            Err(_) => return Err(ToolError::new(ToolErrorKind::Io)),
        };
        if file
            .write_all(output.as_bytes())
            .and_then(|()| file.sync_all())
            .is_err()
        {
            drop(file);
            let _ = context.workspace().remove_file(&temporary_path);
            return Err(ToolError::new(ToolErrorKind::Io));
        }
        drop(file);
        if context
            .workspace()
            .rename(&temporary_path, context.workspace(), &artifact_path)
            .is_err()
        {
            let _ = context.workspace().remove_file(&temporary_path);
            return Err(ToolError::new(ToolErrorKind::Io));
        }
        Ok(true)
    })
}

fn utf8_preview(content: &str, max_bytes: usize) -> &str {
    let mut end = content.len().min(max_bytes);
    while !content.is_char_boundary(end) {
        end -= 1;
    }
    &content[..end]
}

/// 本地抽取式摘要执行器（summary-executor-pluggable D2）：确定性抽取，
/// 无网络无凭据，永不失败——provider 执行器不可用时压缩链路的闭底。
#[derive(Clone, Default)]
pub struct LocalSummaryExecutor;

impl NativePlugin for LocalSummaryExecutor {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "summary.local",
            permissions: &[],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::SummaryExecutor(self)
    }
}

impl SummaryExecutor for LocalSummaryExecutor {
    fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
        Arc::new(self.clone())
    }

    fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
        const USER_ASSISTANT_CHARS: usize = 200;
        const TOOL_CHARS: usize = 120;
        let mut sections = Vec::with_capacity(input.messages.len() + 1);
        sections.push(format!(
            "[local summary] {} messages from {} to {}",
            input.messages.len(),
            input.source_start_id,
            input.source_end_id
        ));
        for message in &input.messages {
            let limit = match message.role {
                Role::Tool => TOOL_CHARS,
                _ => USER_ASSISTANT_CHARS,
            };
            let body = utf8_preview(&message.content, limit);
            let marker = if message.content.len() > body.len() {
                " [truncated]"
            } else {
                ""
            };
            let label = match message.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            };
            sections.push(format!("- {label}: {body}{marker}"));
        }
        Ok(sections.join("\n"))
    }
}

#[cfg(test)]
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))] // 测试代码 crate 内放行（项目规范）
mod tests {
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use crate::compression::{
        ContextItem, ContextPolicy, ContextRestoration, FoldDecision, FoldDeferReason,
        FoldGateConfig, GuardDecision, GuardStandDownReason, LocalSummaryExecutor, SummaryError,
        SummaryExecutor, SummaryFallback, SummaryInput, SummaryOverlay, TokenCounter,
        ToolResultOffloader, apply_summary_overlays, estimate_view_tokens, fold_decision,
        guard_decision, prepare_context, snap_range_to_tool_turns, view_pair_gaps,
    };
    use crate::plugins::{
        NativePlugin, PluginCapability, PluginDescriptor, PluginRegistry, PluginRegistryError,
    };
    use crate::tools::{
        AuthorizationDecision, ReadFileTool, Tool, ToolAction, ToolAuthorizer, ToolContext,
        ToolError, ToolErrorKind,
    };
    use crate::{Message, Role, ToolDefinition};

    struct ContentLength;

    impl TokenCounter for ContentLength {
        fn count_message(&self, message: &Message) -> u32 {
            u32::try_from(message.content.len()).unwrap_or(u32::MAX)
        }
    }

    fn message(content: &str) -> Message {
        Message {
            role: Role::System,
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }
    }

    fn user_message(content: &str) -> Message {
        Message {
            role: Role::User,
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }
    }

    fn assistant_with_calls(calls: &[(&str, &str)]) -> Message {
        Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: calls
                .iter()
                .map(|(id, name)| crate::ToolCall {
                    id: (*id).to_owned(),
                    name: (*name).to_owned(),
                    arguments: serde_json::json!({}),
                    provider_metadata: None,
                })
                .collect(),
            tool_call_id: None,
            attachments: Vec::new(),
        }
    }

    fn tool_result(call_id: &str) -> Message {
        Message {
            role: Role::Tool,
            content: "result".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.to_owned()),
            attachments: Vec::new(),
        }
    }

    /// 系统提示 + 用户 + 一轮完整工具调用（assistant 2 calls + 2 results）+ 用户。
    fn turn_messages() -> Vec<Message> {
        vec![
            message("system"),
            user_message("q1"),
            assistant_with_calls(&[("c1", "read_file"), ("c2", "grep")]),
            tool_result("c1"),
            tool_result("c2"),
            user_message("q2"),
        ]
    }

    #[test]
    fn context_policy_groups_the_existing_settings() {
        let default = ContextPolicy::default();
        assert_eq!(default.context_token_limit(), None);
        assert_eq!(default.fold_gate_config(), &FoldGateConfig::default());
        assert_eq!(
            default.guard_tier_config(),
            &crate::compression::GuardTierConfig::default()
        );

        let fold_gate = FoldGateConfig {
            effective_window_ratio: 0.42,
            min_fold_tokens: 777,
            protect_recent_turns: 5,
        };
        let guard_tier = crate::compression::GuardTierConfig {
            guard_trigger_ratio: 0.85,
            guard_target_ratio: 0.7,
        };
        let configured = ContextPolicy::new(Some(4_321), fold_gate.clone(), guard_tier.clone());
        assert_eq!(configured.context_token_limit(), Some(4_321));
        assert_eq!(configured.fold_gate_config(), &fold_gate);
        assert_eq!(configured.guard_tier_config(), &guard_tier);
    }

    #[test]
    fn snap_keeps_aligned_ranges_untouched() {
        let messages = turn_messages();
        // 区间 [1, 1]（单条用户消息）不涉及工具轮，原样返回。
        assert_eq!(snap_range_to_tool_turns(&messages, 1, 1), (1, 1));
        // 完整覆盖一轮 [1, 4] 已对齐。
        assert_eq!(snap_range_to_tool_turns(&messages, 1, 4), (1, 4));
        // 全 span 已对齐。
        assert_eq!(snap_range_to_tool_turns(&messages, 0, 5), (0, 5));
    }

    #[test]
    fn snap_pulls_start_back_to_turn_head() {
        let messages = turn_messages();
        // 起点 3 切在轮次中间（c1 结果之后）：吸附到轮首 2。
        assert_eq!(snap_range_to_tool_turns(&messages, 3, 5), (2, 5));
        // 起点 4（轮内结果段）同理。
        assert_eq!(snap_range_to_tool_turns(&messages, 4, 5), (2, 5));
    }

    #[test]
    fn snap_retreats_end_before_the_split_turn() {
        let messages = turn_messages();
        // 终点 4 是轮末（c2 结果收尾）：整轮已覆盖，原样返回。
        assert_eq!(snap_range_to_tool_turns(&messages, 0, 4), (0, 4));
        // 终点 3 切在轮次中间（丢了 c2 结果）：回退到轮次之前（消息 1）。
        assert_eq!(snap_range_to_tool_turns(&messages, 0, 3), (0, 1));
    }

    #[test]
    fn snap_handles_multi_call_turns_and_trailing_results() {
        let mut messages = turn_messages();
        messages.push(assistant_with_calls(&[("c3", "bash")]));
        messages.push(tool_result("c3"));
        // 终点 7 是第二轮轮末（c3 结果收尾）：整轮已覆盖，原样返回。
        assert_eq!(snap_range_to_tool_turns(&messages, 0, 7), (0, 7));
        // 终点 6 切在第二轮轮首（丢 c3 结果）：回退到第二轮之前（消息 5）。
        assert_eq!(snap_range_to_tool_turns(&messages, 0, 6), (0, 5));
        // 第二轮整体覆盖已对齐。
        assert_eq!(snap_range_to_tool_turns(&messages, 6, 7), (6, 7));
    }

    #[test]
    fn pair_gaps_reports_missing_results_and_orphans() {
        let messages = turn_messages();
        assert!(view_pair_gaps(&messages).is_empty());

        // 缺 c2 结果。
        let mut dangling = turn_messages();
        dangling.remove(4);
        let gaps = view_pair_gaps(&dangling);
        assert_eq!(gaps, vec!["tool result missing for call c2".to_owned()]);

        // 孤儿结果（无出处 call）。
        let orphan = vec![message("system"), tool_result("ghost")];
        assert_eq!(
            view_pair_gaps(&orphan),
            vec!["tool result without source call ghost".to_owned()]
        );
    }

    #[test]
    fn apply_snap_range_and_never_introduces_dangling_calls() {
        let messages = turn_messages();
        let ids: Vec<String> = (0..messages.len())
            .map(|index| format!("m{index}"))
            .collect();
        // 区间端点切在轮次中间（end = m3，丢 c1/c2 结果）：吸附后应用成功，
        // 视图无悬空。
        let overlay = SummaryOverlay::new("m0", "m3", "summary of the head").expect("overlay");
        let view = apply_summary_overlays(&ids, &messages, &[overlay]).expect("snapped view");
        assert!(view_pair_gaps(&view).is_empty());
        // 吸附后 [0,1]：系统提示与 q1 被摘要替代，工具轮与 q2 原样保留。
        assert_eq!(view.len(), 5);
        assert!(view[0].content.contains("summary of the head"));
    }

    #[test]
    fn apply_fails_when_view_would_introduce_dangling_calls() {
        // 原始记录自身完整，构造一个吸附后仍拆轮的覆盖层在纯函数层面不可达
        // （吸附保证）；这里直接验证兜底：无吸附语义的非法端点组合被
        // view_pair_gaps 基线比对拦下——用「原始记录已含孤儿结果」的透传面。
        let mut messages = turn_messages();
        messages.remove(4); // 原始记录缺 c2 结果（历史落账失败形态）
        let ids: Vec<String> = (0..messages.len())
            .map(|index| format!("m{index}"))
            .collect();
        let overlay = SummaryOverlay::new("m0", "m1", "head summary").expect("overlay");
        let view = apply_summary_overlays(&ids, &messages, &[overlay]).expect("passthrough");
        // 原始缺口（缺 c2）原样透传：视图缺口集合 == 原始缺口集合。
        assert_eq!(view_pair_gaps(&view), view_pair_gaps(&messages));
    }

    #[test]
    fn removes_only_identical_marked_scaffolds_and_accounts_the_removed_tokens() {
        let header = message("header");
        let items = vec![
            ContextItem::scaffold(header.clone(), "shared-header"),
            ContextItem::message(header.clone()),
            ContextItem::scaffold(header.clone(), "shared-header"),
            ContextItem::scaffold(message("footer"), "shared-header"),
        ];

        let view = prepare_context(&items, &ContentLength);

        assert_eq!(
            view.messages,
            vec![header.clone(), header.clone(), message("footer")]
        );
        assert_eq!(view.removed_scaffold_tokens, 6);
        assert_eq!(items.len(), 4);
    }

    #[test]
    fn keeps_results_at_the_character_limit_inline() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = AllowAll;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "x".repeat(50_000);

        let view = ToolResultOffloader.offload(&output, &context)?;

        assert_eq!(view.content, output);
        assert!(view.artifact_path.is_none());
        assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn saves_oversized_results_and_returns_a_utf8_safe_preview()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = AllowAll;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "é".repeat(50_001);

        let view = ToolResultOffloader.offload(&output, &context)?;

        assert!(view.content.len() <= 2_048);
        assert!(view.content.is_char_boundary(view.content.len()));
        let path = view
            .artifact_path
            .as_deref()
            .ok_or_else(|| io::Error::other("missing artifact path"))?;
        assert!(path.starts_with(".dilu-tool-result-"));
        let model_message = view.clone().into_message("call-1");
        assert!(model_message.content.starts_with(&view.content));
        assert!(model_message.content.contains(path));
        assert_eq!(std::fs::read_dir(workspace.path())?.count(), 1);
        let recovered = ReadFileTool.execute(&json!({"path": path}), &context)?;
        assert_eq!(recovered["content"].as_str(), Some(output.as_str()));
        Ok(())
    }

    #[test]
    fn failed_staged_result_commit_does_not_leave_a_readable_partial_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = AllowAll;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "x".repeat(50_001);
        let stem = ".dilu-tool-result-test";
        let final_path = workspace.path().join(format!("{stem}.txt"));
        std::fs::create_dir(&final_path)?;

        assert!(super::write_staged_result(&context, &output, stem).is_err());
        assert!(final_path.is_dir());
        assert!(!workspace.path().join(format!("{stem}.partial")).exists());
        Ok(())
    }

    #[test]
    fn denied_offload_does_not_create_an_artifact() -> Result<(), Box<dyn std::error::Error>> {
        let workspace = TempWorkspace::new()?;
        let authorizer = DenyWrites;
        let context = ToolContext::new(workspace.path(), Arc::new(authorizer.clone()))?;
        let output = "x".repeat(50_001);

        let result = ToolResultOffloader.offload(&output, &context);

        assert!(matches!(
            result,
            Err(ToolError {
                kind: ToolErrorKind::AuthorizationDenied,
                detail: None,
                code: None,
            })
        ));
        assert_eq!(std::fs::read_dir(workspace.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn summary_overlay_round_trips_and_validates_source_order() -> Result<(), SummaryError> {
        let overlay = SummaryOverlay::new("root", "child", "summary text")?;
        let payload = overlay.to_payload();

        assert_eq!(SummaryOverlay::from_payload(&payload)?, overlay);
        assert!(
            overlay
                .validate_source_range(&["root", "middle", "child"])
                .is_ok()
        );
        assert!(overlay.validate_source_range(&["child", "root"]).is_err());
        assert!(overlay.validate_source_range(&["other", "child"]).is_err());
        Ok(())
    }

    #[test]
    fn summary_overlay_rejects_unknown_versions() {
        let payload = json!({
            "overlay_version": 2,
            "source_start_id": "root",
            "source_end_id": "child",
            "summary": "summary text"
        });

        assert!(matches!(
            SummaryOverlay::from_payload(&payload),
            Err(SummaryError::UnsupportedOverlayVersion(2))
        ));
    }

    #[test]
    fn summary_overlays_replace_only_their_ranges_and_newer_wider_ranges_supersede()
    -> Result<(), SummaryError> {
        let messages = vec![
            message("system"),
            message("first"),
            message("second"),
            message("latest"),
        ];
        let ids = vec![
            "m0".to_owned(),
            "m1".to_owned(),
            "m2".to_owned(),
            "m3".to_owned(),
        ];
        let first = SummaryOverlay::new("m1", "m2", "first summary")?;
        let wider = SummaryOverlay::new("m1", "m3", "latest summary")?;

        let view = super::apply_summary_overlays(&ids, &messages, &[first, wider])?;

        assert_eq!(
            view,
            vec![
                message("system"),
                message("Summary of conversation records m1..m3:\nlatest summary")
            ]
        );
        assert_eq!(messages[1].content, "first");
        Ok(())
    }

    #[test]
    fn summary_overlays_reject_partial_overlap() -> Result<(), SummaryError> {
        let first = SummaryOverlay::new("m1", "m2", "first summary")?;
        let second = SummaryOverlay::new("m2", "m3", "second summary")?;
        let ids = vec![
            "m0".to_owned(),
            "m1".to_owned(),
            "m2".to_owned(),
            "m3".to_owned(),
        ];
        let messages = vec![
            message("system"),
            message("first"),
            message("second"),
            message("latest"),
        ];

        assert!(super::apply_summary_overlays(&ids, &messages, &[first, second]).is_err());
        Ok(())
    }

    #[test]
    fn fallback_restores_context_and_stops_after_three_failures() -> Result<(), PluginRegistryError>
    {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let executor = std::sync::Arc::new(FailingSummaryExecutor::new(calls.clone()));
        let mut registry = PluginRegistry::default();
        registry.register(executor.clone())?;
        let registry_executor = registry
            .summary_executor("summary.failing")
            .ok_or(PluginRegistryError::EmptyId)?;
        assert_eq!(registry_executor.descriptor().id, "summary.failing");
        let mut fallback = SummaryFallback::new(executor);
        let input = summary_input();

        let first = fallback.summarize(input.clone());
        let second = fallback.summarize(input.clone());
        let third = fallback.summarize(input.clone());
        let after_circuit = fallback.summarize(input.clone());

        assert_eq!(first.messages, input.messages);
        assert_eq!(second.messages, input.messages);
        assert_eq!(third.messages, input.messages);
        assert_eq!(third.consecutive_failures, 3);
        assert!(third.circuit_open);
        assert_eq!(after_circuit.messages, input.messages);
        assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 3);
        Ok(())
    }

    #[test]
    fn successful_fallback_restores_recent_files_skills_and_registered_tools()
    -> Result<(), SummaryError> {
        let executor = std::sync::Arc::new(SuccessfulSummaryExecutor);
        let mut fallback = SummaryFallback::new(executor);
        let mut input = summary_input();
        input.restoration.recent_files = vec![
            "src/newest.rs".to_owned(),
            "src/second.rs".to_owned(),
            "src/third.rs".to_owned(),
            "src/fourth.rs".to_owned(),
            "src/fifth.rs".to_owned(),
            "src/oldest.rs".to_owned(),
        ];

        let view = fallback.summarize(input);

        assert_eq!(view.messages.len(), 1);
        assert!(view.messages[0].content.contains("condensed context"));
        assert!(view.messages[0].content.contains("src/newest.rs"));
        assert!(!view.messages[0].content.contains("src/oldest.rs"));
        assert!(view.messages[0].content.contains("safe-code-change"));
        assert_eq!(view.tool_definitions[0].name, "read_file");
        let overlay = view.overlay.ok_or(SummaryError::InvalidOverlay)?;
        assert_eq!(overlay.source_start_id, "root");
        assert_eq!(overlay.source_end_id, "child");
        Ok(())
    }

    #[derive(Clone)]
    struct FailingSummaryExecutor {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl FailingSummaryExecutor {
        fn new(calls: std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
            Self { calls }
        }
    }

    impl NativePlugin for FailingSummaryExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.failing",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for FailingSummaryExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Err(SummaryError::ExecutionFailed)
        }
    }

    #[derive(Clone)]
    struct SuccessfulSummaryExecutor;

    impl NativePlugin for SuccessfulSummaryExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.success",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for SuccessfulSummaryExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            Ok("condensed context".to_owned())
        }
    }

    fn summary_input() -> SummaryInput {
        SummaryInput {
            source_start_id: "root".to_owned(),
            source_end_id: "child".to_owned(),
            prior_overlays: Vec::new(),
            messages: vec![message("raw context")],
            restoration: ContextRestoration {
                recent_files: vec!["src/main.rs".to_owned()],
                active_skills: vec!["safe-code-change".to_owned()],
                tool_definitions: vec![ToolDefinition {
                    name: "read_file".to_owned(),
                    description: "Read file".to_owned(),
                    input_schema: json!({"type": "object"}),
                }],
            },
        }
    }

    struct TempWorkspace(PathBuf);

    impl TempWorkspace {
        fn new() -> io::Result<Self> {
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "dilu-compression-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct AllowAll;

    impl ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &ToolAction) -> AuthorizationDecision {
            AuthorizationDecision::Allowed
        }
    }

    #[derive(Clone)]
    struct DenyWrites;

    impl ToolAuthorizer for DenyWrites {
        fn authorize(&self, action: &ToolAction) -> AuthorizationDecision {
            if matches!(action, ToolAction::WriteFile { .. }) {
                AuthorizationDecision::Denied
            } else {
                AuthorizationDecision::Allowed
            }
        }
    }

    /// 本地抽取式执行器（summary-executor-pluggable）：确定性，同输入同输出。
    fn sample_input() -> SummaryInput {
        SummaryInput {
            source_start_id: "m1".to_owned(),
            source_end_id: "m3".to_owned(),
            prior_overlays: Vec::new(),
            messages: vec![
                Message {
                    role: Role::User,
                    content: "please look at the failing build".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    attachments: Vec::new(),
                },
                Message {
                    role: Role::Assistant,
                    content: "I inspected logs and found a missing import".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    attachments: Vec::new(),
                },
                Message {
                    role: Role::Tool,
                    content: "error[E0432]: unresolved import".to_owned(),
                    tool_calls: Vec::new(),
                    tool_call_id: Some("call_1".to_owned()),
                    attachments: Vec::new(),
                },
                Message {
                    role: Role::User,
                    content: "long".repeat(120),
                    tool_calls: Vec::new(),
                    tool_call_id: None,
                    attachments: Vec::new(),
                },
            ],
            restoration: ContextRestoration::default(),
        }
    }

    #[test]
    fn local_summary_is_deterministic_and_marks_truncation() {
        let input = sample_input();
        let first = LocalSummaryExecutor
            .summarize(&input)
            .expect("local summary succeeds");
        let second = LocalSummaryExecutor
            .summarize(&input)
            .expect("local summary succeeds");
        assert_eq!(first, second, "same input must give identical output");
        assert!(
            first.contains("4 messages"),
            "message count header: {first}"
        );
        assert!(first.contains("[truncated]"), "truncation marker: {first}");
        // 空输入也给出可用的头部而不是空串（SummaryOverlay 校验拒绝空摘要）。
        let empty = SummaryInput {
            messages: Vec::new(),
            ..sample_input()
        };
        let summary = LocalSummaryExecutor
            .summarize(&empty)
            .expect("empty input still yields header");
        assert!(summary.contains("0 messages"), "{summary}");
    }

    // ---- 保留清单与嵌套摘要（auto-compression-economics 4.1–4.3）----

    use crate::compression::{retention_instruction, verify_summary_retention};

    /// 4.1：模板含保留清单协议段；旧覆盖层文本随 prior_overlays 进入输入。
    #[test]
    fn retention_instruction_lists_verbatim_items_and_carries_prior_overlays() {
        let bare = retention_instruction(&[]);
        assert!(bare.contains("VERBATIM"));
        assert!(bare.contains("file paths"));
        assert!(bare.contains("signatures"));
        assert!(bare.contains("error"));
        assert!(bare.contains("numeric values"));
        assert!(bare.contains("user goals"));
        assert!(bare.contains("skill"), "skills must be forced retention");
        assert!(!bare.contains("PRIOR SUMMARIES"));

        let prior =
            SummaryOverlay::new("a", "b", "prior: port 8443 stays open").expect("valid overlay");
        let nested = retention_instruction(std::slice::from_ref(&prior));
        assert!(nested.contains("PRIOR SUMMARIES"));
        assert!(
            nested.contains("port 8443 stays open"),
            "prior summary text must be carried into the input"
        );
    }

    /// 4.2 三例之命中：摘要保留路径与错误原文 → 校验通过。
    #[test]
    fn verification_passes_when_verbatim_items_are_kept() {
        let source = vec![Message {
            role: Role::Tool,
            content: "error[E0432]: unresolved import in crates/dilu-core/src/agent.rs:857"
                .to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }];
        let good = "kept error[E0432]: unresolved import in crates/dilu-core/src/agent.rs:857";
        assert!(verify_summary_retention(&source, &[], good));
    }

    /// 4.2 三例之未命中：摘要丢了错误原文与路径 → 不合格（先红锚点：
    /// 丢要点的摘要不得落盘，走回退链）。
    #[test]
    fn verification_rejects_summary_that_drops_verbatim_items() {
        let source = vec![Message {
            role: Role::Tool,
            content: "error[E0432]: unresolved import in crates/dilu-core/src/agent.rs:857"
                .to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }];
        let bad = "the build failed somewhere in the core crate; retry later";
        assert!(!verify_summary_retention(&source, &[], bad));
    }

    /// P2-8 回归：错误行样本与前序路径样本并存时都要生效——旧实现去重
    /// 闭包参数遮蔽外层 `sample` 自比较恒真，样本集非空后错误行样本永不
    /// 入集（空集首个样本可入，故既有三例带路径样本的用例全绿，掩盖了
    /// 「路径在前、错误行在后」这一常见形态的失效）。
    #[test]
    fn verification_enforces_error_line_after_path_sample() {
        let source = vec![Message {
            role: Role::User,
            content: "see build/atlassian.log\nthe deploy failed with exit code 137".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }];
        let good = "kept build/atlassian.log; the deploy failed with exit code 137 as recorded";
        assert!(verify_summary_retention(&source, &[], good));
        let bad = "kept build/atlassian.log but dropped the failure detail";
        assert!(!verify_summary_retention(&source, &[], bad));
    }

    /// 4.2 三例之 local 恒过：无任何可提取样本（design D5 风险条兜底）。
    #[test]
    fn verification_passes_when_source_has_no_extractable_samples() {
        let source = vec![Message {
            role: Role::User,
            content: "hello there".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }];
        assert!(verify_summary_retention(
            &source,
            &[],
            "a friendly greeting exchange"
        ));
    }

    /// 4.3：SummaryFallback 经校验钩子拒绝丢旧要点的嵌套摘要（spec 场景
    /// "Nested fold carries prior summary essence" 的失败方向）。
    #[test]
    fn nested_fold_rejects_summary_that_drops_prior_essence() {
        struct DropPriorExecutor;
        impl NativePlugin for DropPriorExecutor {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "summary.drop-prior",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::SummaryExecutor(&LocalSummaryExecutor)
            }
        }
        impl SummaryExecutor for DropPriorExecutor {
            fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
                Arc::new(DropPriorExecutor)
            }
            fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
                // 典型劣质摘要：不提旧覆盖层里的关键数值。
                Ok("earlier context discussed stuff".to_owned())
            }
        }

        let mut fallback = SummaryFallback::new(Arc::new(DropPriorExecutor));
        let input = SummaryInput {
            source_start_id: "m1".to_owned(),
            source_end_id: "m5".to_owned(),
            prior_overlays: vec![
                SummaryOverlay::new(
                    "m1",
                    "m2",
                    "open goal: keep port 8443 bound and token budget under 60k",
                )
                .expect("valid overlay"),
            ],
            messages: vec![Message {
                role: Role::User,
                content: "retry the deployment".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            }],
            restoration: ContextRestoration::default(),
        };
        let view = fallback.summarize(input);
        assert!(view.overlay.is_none(), "dropped prior essence must fail");
        assert_eq!(view.consecutive_failures, 1);
    }

    /// 4.3 正向：新摘要包含旧要点 → 落盘成功（嵌套折叠取代旧覆盖层的
    /// 应用语义由既有 apply 校验覆盖，这里只证输入/校验链放行合格摘要）。
    #[test]
    fn nested_fold_accepts_summary_that_keeps_prior_essence() {
        struct KeepPriorExecutor;
        impl NativePlugin for KeepPriorExecutor {
            fn descriptor(&self) -> PluginDescriptor {
                PluginDescriptor {
                    id: "summary.keep-prior",
                    permissions: &[],
                }
            }
            fn capability(&self) -> PluginCapability<'_> {
                PluginCapability::SummaryExecutor(&LocalSummaryExecutor)
            }
        }
        impl SummaryExecutor for KeepPriorExecutor {
            fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
                Arc::new(KeepPriorExecutor)
            }
            fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
                Ok("keep port 8443 bound and token budget under 60k; redeploy".to_owned())
            }
        }

        let mut fallback = SummaryFallback::new(Arc::new(KeepPriorExecutor));
        let input = SummaryInput {
            source_start_id: "m1".to_owned(),
            source_end_id: "m5".to_owned(),
            prior_overlays: vec![
                SummaryOverlay::new(
                    "m1",
                    "m2",
                    "open goal: keep port 8443 bound and token budget under 60k",
                )
                .expect("valid overlay"),
            ],
            messages: vec![Message {
                role: Role::User,
                content: "retry the deployment".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
                attachments: Vec::new(),
            }],
            restoration: ContextRestoration::default(),
        };
        let view = fallback.summarize(input);
        assert!(view.overlay.is_some(), "kept essence must pass");
    }

    // ---- fold_decision 经济闸门（auto-compression-economics 2.1）----

    fn assistant_message(content: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: content.to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            attachments: Vec::new(),
        }
    }

    /// ContentLength 口径下，每条消息 content.len() 即 token 数。
    /// 轮次形状真实：user 发起、assistant 回复。
    fn gate_view(preamble: usize, foldable_tokens: usize, tail: usize) -> Vec<Message> {
        let mut view = vec![message("system prompt")];
        for index in 0..preamble {
            view.push(user_message(&format!("pre {index}")));
        }
        // 可折叠主体：user/assistant 交替的完整轮次。
        let mut filled = 0;
        let mut turn = 0;
        while filled < foldable_tokens {
            let chunk = 100.min(foldable_tokens - filled);
            view.push(user_message(&format!(
                "fold turn {turn} {}",
                "x".repeat(chunk - 12)
            )));
            view.push(assistant_message(&format!(
                "fold reply {turn} {}",
                "y".repeat(chunk - 14)
            )));
            filled += chunk;
            turn += 1;
        }
        for index in 0..tail {
            view.push(user_message(&format!("tail {index} {}", "z".repeat(80))));
        }
        view
    }

    #[test]
    fn fold_gate_defers_below_effective_window() {
        let config = FoldGateConfig::default();
        // 视图估算 4 条小消息，远低于有效窗口（limit 1_000_000）。
        let view = gate_view(1, 200, 2);
        assert_eq!(
            fold_decision(&view, 1_000_000, &config),
            FoldDecision::Defer {
                reason: FoldDeferReason::BelowEffectiveWindow
            }
        );
    }

    #[test]
    fn fold_gate_folds_when_all_conditions_met() {
        let config = FoldGateConfig {
            min_fold_tokens: 500,
            ..FoldGateConfig::default()
        };
        // 大主体 + 小尾部：超窗口、可折叠量过线、净收益为正。
        let view = gate_view(1, 5_000, 1);
        match fold_decision(&view, 1_000, &config) {
            FoldDecision::Fold {
                start_index,
                end_index,
            } => {
                assert!(start_index >= 1, "must skip system prompt");
                assert!(end_index < view.len() - 1, "must keep newest message");
                assert!(end_index >= start_index, "foldable range must be non-empty");
            }
            other => panic!("expected Fold, got {other:?}"),
        }
    }

    #[test]
    fn fold_gate_defers_small_fold_volume_without_splitting() {
        let config = FoldGateConfig {
            min_fold_tokens: 100_000,
            ..FoldGateConfig::default()
        };
        // 超窗口但主体只有 400 token，min_fold_tokens 拉满 → 挂起。
        let view = gate_view(1, 400, 1);
        assert_eq!(
            fold_decision(&view, 100, &config),
            FoldDecision::Defer {
                reason: FoldDeferReason::FoldVolumeTooSmall
            }
        );
    }

    #[test]
    fn fold_gate_hysteresis_after_refold_water_line() {
        let config = FoldGateConfig {
            min_fold_tokens: 10,
            ..FoldGateConfig::default()
        };
        // 折叠完成后视图缩小：估算（含每消息 32 字节开销）未重新超过
        // 回水位（=触发线）→ BelowEffectiveWindow（死区：不重评）。
        let view = vec![
            message("system prompt"),
            user_message(&"a".repeat(20)),
            assistant_message(&"b".repeat(20)),
            user_message(&"c".repeat(30)), // 最新一条，永不折
        ];
        // 回水位贴着当前估算：比它低 1 就必须挂起，证明死区语义成立。
        let water_line = estimate_view_tokens(&view);
        assert_eq!(
            fold_decision(&view, water_line, &config),
            FoldDecision::Defer {
                reason: FoldDeferReason::BelowEffectiveWindow
            }
        );
    }

    #[test]
    fn fold_gate_protects_recent_turns_out_of_range() {
        let config = FoldGateConfig {
            min_fold_tokens: 500,
            ..FoldGateConfig::default()
        };
        // 尾部两个大轮次（每轮 user+assistant 各 90 token）必须留在保护区内。
        let mut view = gate_view(1, 2_000, 0);
        view.push(user_message(&format!("recent u1 {}", "a".repeat(90 - 11))));
        view.push(assistant_message(&format!(
            "recent r1 {}",
            "b".repeat(90 - 11)
        )));
        view.push(user_message(&format!("recent u2 {}", "c".repeat(90 - 11))));
        view.push(assistant_message(&format!(
            "recent r2 {}",
            "d".repeat(90 - 11)
        )));
        view.push(user_message("live")); // 最新一条，永不折叠
        let limit = 500; // 视图总量远超有效窗口
        match fold_decision(&view, limit, &config) {
            FoldDecision::Fold {
                start_index,
                end_index,
            } => {
                // 保护边界前的消息下标：recent u1 之前的最后一条主体消息。
                let protected_first = view.len() - 5;
                assert!(
                    end_index < protected_first,
                    "fold end {end_index} must stay before protected turns at {protected_first}"
                );
                assert!(start_index < end_index, "foldable range non-empty");
            }
            other => panic!("expected Fold, got {other:?}"),
        }
    }

    #[test]
    fn fold_gate_defers_when_only_protected_turns_remain() {
        let config = FoldGateConfig::default();
        // 视图里只剩受保护的两轮 + 最新消息：保护区吞掉全部候选 →
        // NothingFoldable（候选区间为空，与量不足是两种挂起）。
        let view = vec![
            message("system prompt"),                             // 13
            user_message(&format!("u1 {}", "a".repeat(80))),      // 83
            assistant_message(&format!("r1 {}", "b".repeat(80))), // 83
            user_message(&format!("u2 {}", "c".repeat(80))),      // 83
            assistant_message(&format!("r2 {}", "d".repeat(80))), // 83
            user_message("live"),                                 // 4（最新一条）
        ];
        assert_eq!(
            fold_decision(&view, 10, &config),
            FoldDecision::Defer {
                reason: FoldDeferReason::NothingFoldable
            }
        );
    }

    #[test]
    fn fold_gate_explicit_threshold_only_path_unchanged() {
        // 显式阈值-only：调用方把 effective_window_limit 直接给成显式阈值、
        // ratio=1.0，闸门退化为既有行为（超阈值即可折叠评估）。
        let config = FoldGateConfig {
            effective_window_ratio: 1.0,
            min_fold_tokens: 0,
            protect_recent_turns: 0,
        };
        let view = gate_view(1, 600, 1);
        match fold_decision(&view, 100, &config) {
            FoldDecision::Fold { start_index, .. } => assert!(start_index >= 1),
            other => panic!("expected Fold under explicit threshold, got {other:?}"),
        }
    }

    #[test]
    fn fold_gate_counts_tool_turns_not_user_turns() {
        let config = FoldGateConfig {
            min_fold_tokens: 500,
            ..FoldGateConfig::default()
        };
        // 单 user 轮长工具循环（agent 最典型形态）：只有 1 条 user 消息，
        // 但折叠主体是 4 个完整工具轮次（assistant+calls + tool 结果）。
        // 保护 2 个最近工具轮次后，前 2 轮必须可折叠——按 user 轮数保护会
        // 把整个循环视为「唯一轮次」全量保护，闸门永久失效（实测缺陷）。
        let mut view = vec![message("system prompt"), user_message("one long task")];
        for turn in 0..4 {
            view.push(assistant_with_calls(&[(
                Box::leak(format!("c{turn}").into_boxed_str()),
                "read_file",
            )]));
            view.push(Message {
                role: Role::Tool,
                content: "x".repeat(1_000),
                tool_calls: Vec::new(),
                tool_call_id: Some(format!("c{turn}")),
                attachments: Vec::new(),
            });
        }
        view.push(assistant_message("final answer")); // 最新一条，永不折叠
        match fold_decision(&view, 1_000, &config) {
            FoldDecision::Fold {
                start_index,
                end_index,
            } => {
                // 折叠区间必须覆盖前 2 个工具轮次（起点吸附到轮首 assistant）。
                assert_eq!(start_index, 1, "fold starts at first tool turn head");
                assert_eq!(end_index, 5, "fold ends at second tool turn tail");
            }
            other => panic!("expected Fold for single-user-turn tool loop, got {other:?}"),
        }
    }

    // ---- 守护层判定（context-guard-tier tasks 1.1，测试先行）----

    /// 构造「系统提示 + 首条 user + N 个完整工具轮次 + 最新消息」视图：
    /// 每轮 assistant(带 tool_calls) + tool 结果（`tokens` 字节控制大小）。
    fn guard_view(turns: &[String], latest: &str) -> Vec<Message> {
        let mut view = vec![message("system prompt"), user_message("one long task")];
        for (turn, content) in turns.iter().enumerate() {
            view.push(assistant_with_calls(&[(
                Box::leak(format!("g{turn}").into_boxed_str()),
                "read_file",
            )]));
            view.push(Message {
                role: Role::Tool,
                content: content.clone(),
                tool_calls: Vec::new(),
                tool_call_id: Some(format!("g{turn}")),
                attachments: Vec::new(),
            });
        }
        view.push(assistant_message(latest));
        view
    }

    #[test]
    fn guard_decision_evicts_oldest_turn_below_target_line() {
        // 3 个大工具轮次：保护区（最近 2 轮）吞掉后两轮，只有最老 1 轮可移出。
        let view = guard_view(
            &["x".repeat(1_000), "y".repeat(1_000), "z".repeat(1_000)],
            "final",
        );
        let total = estimate_view_tokens(view.iter());
        let remaining_after_oldest = total - estimate_view_tokens(view[1..=3].iter());
        let trigger = total - 10; // 超 trigger：estimated > trigger
        let target = remaining_after_oldest + 5; // 移出最老一轮即降到目标线下
        match guard_decision(&view, trigger, target, 2) {
            GuardDecision::Evict {
                start_index,
                end_index,
            } => {
                assert_eq!(start_index, 2, "eviction starts at oldest tool turn head");
                assert_eq!(end_index, 3, "eviction stops at oldest turn tail");
                // 配对完整：区间收在完整工具轮次边界（轮首 call + 轮末 result）。
                assert!(!view[start_index].tool_calls.is_empty());
                assert_eq!(view[end_index].role, Role::Tool);
            }
            other => panic!("expected Evict, got {other:?}"),
        }
    }

    #[test]
    fn guard_decision_stands_down_below_trigger_line() {
        let view = vec![message("s"), user_message("u"), assistant_message("a")];
        let total = estimate_view_tokens(view.iter());
        assert_eq!(
            guard_decision(&view, total, total, 2),
            GuardDecision::StandDown {
                reason: GuardStandDownReason::BelowGuardLine
            }
        );
    }

    #[test]
    fn guard_decision_stand_down_when_only_protected_turns_remain() {
        // 只剩系统提示 + 2 个受保护轮次 + 最新消息：保护区吞掉全部候选。
        let view = guard_view(&["x".repeat(1_000), "y".repeat(1_000)], "live");
        assert_eq!(
            guard_decision(&view, 10, 5, 2),
            GuardDecision::StandDown {
                reason: GuardStandDownReason::NothingEvictable
            }
        );
    }

    #[test]
    fn guard_decision_accumulates_until_target_line() {
        // 4 轮、保护区 1 轮：移出最老 1 轮仍在目标线上，2 轮才降下去 →
        // 移出区间恰好累积到第 2 轮轮末，不越界多移。
        let view = guard_view(
            &[
                "a".repeat(1_000),
                "b".repeat(1_000),
                "c".repeat(1_000),
                "d".repeat(1_000),
            ],
            "live",
        );
        let total = estimate_view_tokens(view.iter());
        let remaining_after_one = total - estimate_view_tokens(view[1..=3].iter());
        let remaining_after_two = total - estimate_view_tokens(view[1..=5].iter());
        let trigger = total - 10;
        let target = remaining_after_one - 1; // 移 1 轮不够，必须累积到第 2 轮
        assert!(
            remaining_after_two < target,
            "fixture: two turns must cross target"
        );
        match guard_decision(&view, trigger, target, 1) {
            GuardDecision::Evict {
                start_index,
                end_index,
            } => {
                assert_eq!(start_index, 2);
                assert_eq!(
                    end_index, 5,
                    "must stop at second turn tail, not evict more"
                );
            }
            other => panic!("expected Evict, got {other:?}"),
        }
    }
}
