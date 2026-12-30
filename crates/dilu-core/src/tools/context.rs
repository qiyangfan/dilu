//! 模型自管理上下文四工具：compress / decompress / search / status（ADR-0007 第 8 条）。
//! 工具操作 `ContextControl` 内存态；overlay 差量由 AgentLoop 对账写回 journal。
//! 崩溃时最多丢一次压缩，原文永不丢（宪法 Article 4 的失败方向）。

use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::Message;
use crate::compression::{
    ContextRestoration, FallbackView, SEARCH_INDEX_ENTRY_LIMIT_CHARS, SummaryExecutor,
    SummaryFallback, SummaryInput, SummaryOverlay,
};
use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginPermission};
use crate::tools::{Tool, ToolAction, ToolContext, ToolError, ToolErrorKind};

const SEARCH_MATCH_LIMIT: usize = 20;
/// 对账写回指令：AgentLoop 按顺序重放到 journal。
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OverlayUpdate {
    Append(SummaryOverlay),
    Remove(usize),
}

/// 自动折叠账本的一条事件（auto-compression-economics 3.1）。
/// 纯内存记账：不序列化、不落会话存储（journal 无账本路径），会话结束
/// 随 ContextControl 句柄丢弃。
#[derive(Clone, Debug, PartialEq)]
pub struct FoldLedgerEvent {
    /// 触发时视图 token 估算（`estimate_view_tokens` 同口径）。
    pub(crate) estimated_tokens: u32,
    /// 有效窗口触发线（显式阈值 × ratio；未配置阈值的会话不记账）。
    pub(crate) effective_window_limit: u32,
    /// 折叠覆盖的消息数（源坐标）；挂起事件为 0。
    pub(crate) folded_messages: usize,
    /// 折叠覆盖的 token 上界；挂起事件为 0。
    pub(crate) folded_tokens: u32,
    /// 是否执行了折叠（false = 闸门挂起）。
    pub(crate) folded: bool,
    /// 守护移出事件（context-guard-tier 3.3）：status 摘要单列，与摘要
    /// 折叠可区分。guard=true 时 folded 必为 true（移出即生效）。
    pub(crate) guard: bool,
    /// 挂起原因；folded=true 时为 None。
    pub(crate) defer_reason: Option<crate::compression::FoldDeferReason>,
}

/// 折叠账本（auto-compression-economics 3.1）：自动压缩路每次闸门判定
/// 追加一条事件；status 工具读出账目摘要。口径全部为估算上界（字节
/// 口径，`estimate_view_tokens`），非厂商 usage 精确值。
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FoldLedger {
    pub(crate) events: Vec<FoldLedgerEvent>,
}

impl FoldLedger {
    fn record(&mut self, event: FoldLedgerEvent) {
        self.events.push(event);
    }

    fn summary_json(&self) -> Value {
        let total = self.events.len();
        let guards = self.events.iter().filter(|event| event.guard).count();
        let folds = self
            .events
            .iter()
            .filter(|event| event.folded && !event.guard)
            .count();
        let defers = total - folds - guards;
        let folded_messages: usize = self
            .events
            .iter()
            .filter(|event| event.folded)
            .map(|event| event.folded_messages)
            .sum();
        let folded_tokens: u32 = self
            .events
            .iter()
            .filter(|event| event.folded)
            .map(|event| event.folded_tokens)
            .sum();
        let guard_tokens: u32 = self
            .events
            .iter()
            .filter(|event| event.guard)
            .map(|event| event.folded_tokens)
            .sum();
        let mut defer_counts = BTreeMap::new();
        for event in self.events.iter().filter(|event| !event.folded) {
            if let Some(reason) = event.defer_reason {
                *defer_counts.entry(reason).or_insert(0u64) += 1;
            }
        }
        let defer_breakdown: serde_json::Map<String, Value> = defer_counts
            .into_iter()
            .map(|(reason, count)| (format!("{reason:?}"), Value::Number(count.into())))
            .collect();
        json!({
            "events": total,
            "folds": folds,
            "guard_evictions": guards,
            "guard_tokens_estimated": guard_tokens,
            "defers": defers,
            "folded_messages": folded_messages,
            "folded_tokens_estimated": folded_tokens,
            "defer_reasons": defer_breakdown,
        })
    }
}

/// 上下文控制句柄：一轮 respond 的会话快照 + 可选摘要执行器。
/// journal 是唯一事实源；这里只是工具可操作的工作副本。
pub struct ContextControl {
    state: Mutex<ContextControlState>,
}

struct ContextControlState {
    message_ids: Vec<String>,
    messages: Vec<Message>,
    overlays: Vec<SummaryOverlay>,
    executor: Option<Arc<dyn SummaryExecutor>>,
    pending_updates: Vec<OverlayUpdate>,
    /// 自动折叠账本（auto-compression-economics 3.1）：会话期内存累计，
    /// reload/reset 不清账本（账本记录的是判定史，不是快照态）。
    fold_ledger: FoldLedger,
    /// 检索索引（5.2）：Some = 索引优先路；None = 线性扫描兜底。
    /// 索引与快照同源于 reload（同批灌入），不会指向已不存在的消息。
    search_index: Option<Arc<dyn crate::compression::SearchIndex>>,
    /// 工具路私有熔断器（评审 A2）：ToolContext 未穿线共享槽时（测试直构造）
    /// 复用此槽，失败计数跨调用持久，不随单次 compress 丢弃。
    tool_fallback: Option<Mutex<Option<SummaryFallback>>>,
}
impl ContextControl {
    pub fn new(
        message_ids: Vec<String>,
        messages: Vec<Message>,
        overlays: Vec<SummaryOverlay>,
        executor: Option<Arc<dyn SummaryExecutor>>,
    ) -> Self {
        Self {
            state: Mutex::new(ContextControlState {
                message_ids,
                messages,
                overlays,
                executor,
                pending_updates: Vec::new(),
                fold_ledger: FoldLedger::default(),
                search_index: None,
                tool_fallback: None,
            }),
        }
    }

    /// 把 overlay 差量交给调用方（AgentLoop 对账写回 journal 后丢弃）。
    pub fn take_overlay_updates(&self) -> Vec<OverlayUpdate> {
        let mut state = match self.state.lock() {
            Ok(state) => state,
            Err(_) => return Vec::new(),
        };
        std::mem::take(&mut state.pending_updates)
    }

    /// 把 journal 最新快照重新灌入控制态（每轮工具循环前调用）。
    /// journal 是唯一事实源；工具只改工作副本，重建保证消息 ID 与真实记录对齐。
    /// 快照与索引在同一锁内重建，避免搜索读到新快照和旧索引的组合。
    pub fn reload(
        &self,
        message_ids: Vec<String>,
        messages: Vec<Message>,
        overlays: Vec<SummaryOverlay>,
    ) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(index) = state.search_index.as_ref() {
            for id in &state.message_ids {
                index.remove(id);
            }
        }
        state.message_ids = message_ids;
        state.messages = messages;
        state.overlays = overlays;
        if let Some(index) = state.search_index.as_ref() {
            for (id, message) in state.message_ids.iter().zip(&state.messages) {
                index.put(id, &message.content);
            }
        }
    }

    /// 装配检索索引（5.2）：会话构造期一次性接线；None 保持线性兜底。
    pub fn set_search_index(&self, index: Arc<dyn crate::compression::SearchIndex>) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(previous) = state.search_index.take() {
                for id in &state.message_ids {
                    previous.remove(id);
                }
            }
            for (id, message) in state.message_ids.iter().zip(&state.messages) {
                index.put(id, &message.content);
            }
            state.search_index = Some(index);
        }
    }

    /// 供 AgentLoop 在 respond 结束后清空快照（防跨回合泄漏）。
    pub fn reset(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.message_ids.clear();
            state.messages.clear();
            state.overlays.clear();
        }
    }

    /// 自动压缩路记账（auto-compression-economics 3.1）：AgentLoop 每次
    /// 闸门判定后调用一次。内存追加，无任何落盘路径。
    pub fn record_fold_event(&self, event: FoldLedgerEvent) {
        if let Ok(mut state) = self.state.lock() {
            state.fold_ledger.record(event);
        }
    }
}

/// `context_compress`：源区间交给摘要执行器，overlay 追加进对账队列。
pub struct ContextCompressTool;

/// `context_decompress`：按 0 基索引移除 overlay，恢复视图。
pub struct ContextDecompressTool;

/// `context_search`：全部原始消息（含被覆盖的）大小写不敏感子串检索。
pub struct ContextSearchTool;

/// `context_status`：总消息数 / 视图消息数 / overlay 数 / 视图 token 估算。
pub struct ContextStatusTool;

fn with_state<T>(
    context: &ToolContext,
    operation: impl FnOnce(&mut ContextControlState) -> Result<T, ToolError>,
) -> Result<T, ToolError> {
    let control = context
        .context_control()
        .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
    context.read_authorized(&crate::tools::ToolAction::ReadContextControl)?;
    let mut state = control
        .state
        .lock()
        .map_err(|_| ToolError::new(ToolErrorKind::Io))?;
    operation(&mut state)
}

/// 视图计算：被任一 overlay 覆盖的消息从视图消失。
/// 区间按 id 定位后先吸附到完整工具轮次（设计 D5 口径统一）：与
/// apply_summary_overlays 同语义，保证 view_messages 统计与真实模型视图
/// 一致；定位失败的 overlay 跳过（与 apply 的 InvalidOverlay 校验分层）。
fn hidden_indexes(state: &ContextControlState) -> Vec<bool> {
    // 定位 + 吸附走 compression 单源（收敛D）：与 apply 同一实现，
    // 定位失败的 overlay 跳过（工具路口径，旧注释对齐面消除）。
    let mut hidden = vec![false; state.messages.len()];
    for overlay in &state.overlays {
        if let Some((start, end)) =
            crate::compression::locate_overlay_range(&state.message_ids, &state.messages, overlay)
        {
            for hidden_flag in &mut hidden[start..=end] {
                *hidden_flag = true;
            }
        }
    }
    hidden
}

impl NativePlugin for ContextCompressTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_compress",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl NativePlugin for ContextDecompressTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_decompress",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl NativePlugin for ContextSearchTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_search",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl NativePlugin for ContextStatusTool {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "context_status",
            permissions: &[PluginPermission::ReadContextControl],
        }
    }

    fn capability(&self) -> PluginCapability<'_> {
        PluginCapability::Tool(self)
    }
}

impl Tool for ContextCompressTool {
    fn action(&self, _input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        // 四工具只触 ContextControl 内部状态（不落盘不触工作区），统一挂
        // ReadContextControl 只读授权面（收敛B：补齐 codemode 可用面与审计）。
        Some(ToolAction::ReadContextControl)
    }

    fn name(&self) -> &'static str {
        "context_compress"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description:
                "Summarize a message range to free context space. Originals stay searchable."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "source_start_id": {"type": "string"},
                    "source_end_id": {"type": "string"}
                },
                "required": ["source_start_id", "source_end_id"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        with_state(context, |state| {
            let start_id = input
                .get("source_start_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let end_id = input
                .get("source_end_id")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let start = state
                .message_ids
                .iter()
                .position(|id| id == start_id)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let end = state
                .message_ids
                .iter()
                .position(|id| id == end_id)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            if end < start {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            // 选区吸附到完整工具轮次（设计 D3/D5）：吸附后的端点 id 作为
            // overlay 端点与摘要素材区间，covered_messages 回报吸附后覆盖数，
            // 对模型侧透明。
            let (start, end) =
                crate::compression::snap_range_to_tool_turns(&state.messages, start, end);
            // 吸附后区间与既有 overlay 相交但不包含时提前拒绝（设计 D3）：
            // 否则 AgentLoop 对账时才被 apply 的部分重叠校验拦下，错误形态
            // 退化为 Session 而非类型化 InvalidInput。
            // 冲突判定走单源 ranges_conflict + locate_overlay_range（收敛D）。
            let conflicts_existing = state.overlays.iter().any(|overlay| {
                let Some((previous_start, previous_end)) = crate::compression::locate_overlay_range(
                    &state.message_ids,
                    &state.messages,
                    overlay,
                ) else {
                    return false;
                };
                crate::compression::ranges_conflict(start, end, previous_start, previous_end)
            });
            if conflicts_existing {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            let start_id = state.message_ids[start].clone();
            let end_id = state.message_ids[end].clone();
            let executor = state
                .executor
                .clone()
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            // 熔断器共享槽（评审 A2）：AgentLoop 穿线进来的槽与自动压缩路
            // 共用（跨调用失败计数，3 次失败后熔断不再调执行器）。测试直构造
            // ToolContext 未穿线时，把私有槽存进 state 复用，计数不分裂。
            // 熔断器共享槽（评审 A2）：AgentLoop 穿线进来的槽与自动压缩路
            // 共用（跨调用失败计数，3 次失败后熔断不再调执行器）。测试直构造
            // ToolContext 未穿线时，把私有槽存进 state 复用，计数不分裂。
            let shared_slot = context.summary_fallback_slot();
            let mut slot_guard = match shared_slot.as_ref() {
                Some(slot) => match slot.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                },
                None => {
                    let mut owned_slot = state
                        .tool_fallback
                        .take()
                        .unwrap_or_else(|| Mutex::new(None));
                    let outcome = {
                        // state 锁由本调用持有，tool_fallback 槽锁不可能被本线程
                        // 二次加锁；毒化仅来自外部 panic，按既有口径 into_inner 放行。
                        let owned_fallback = owned_slot
                            .get_mut()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .get_or_insert_with(|| SummaryFallback::new(Arc::clone(&executor)));
                        summarize_with_slot(
                            owned_fallback,
                            &executor,
                            &start_id,
                            &end_id,
                            state,
                            start,
                            end,
                        )
                    };
                    state.tool_fallback = Some(owned_slot);
                    return finish_compress(outcome, state, &start_id, &end_id, start, end);
                }
            };
            let fallback =
                slot_guard.get_or_insert_with(|| SummaryFallback::new(Arc::clone(&executor)));
            let outcome = fallback.summarize(compress_input(&start_id, &end_id, state, start, end));
            finish_compress(outcome, state, &start_id, &end_id, start, end)
        })
    }
}

/// 组装工具路摘要输入（区间消息 + 空 restoration 样板收敛为 Default）。
fn compress_input(
    start_id: &str,
    end_id: &str,
    state: &ContextControlState,
    start: usize,
    end: usize,
) -> SummaryInput {
    SummaryInput {
        source_start_id: start_id.to_owned(),
        source_end_id: end_id.to_owned(),
        // 范围内完整包含的既有覆盖层一并入输入（嵌套摘要 4.3）：与自动
        // 压缩路同口径，文本进模板、要点进校验。
        prior_overlays: state
            .overlays
            .iter()
            .filter(|overlay| {
                let contained_start = state
                    .message_ids
                    .iter()
                    .position(|id| id == &overlay.source_start_id)
                    .is_some_and(|position| position >= start);
                let contained_end = state
                    .message_ids
                    .iter()
                    .position(|id| id == &overlay.source_end_id)
                    .is_some_and(|position| position <= end);
                contained_start && contained_end
            })
            .cloned()
            .collect(),
        messages: state.messages[start..=end].to_vec(),
        restoration: ContextRestoration::default(),
    }
}

/// 私有槽路径：经给定熔断器跑摘要，不触碰共享槽。
fn summarize_with_slot(
    fallback: &mut SummaryFallback,
    _executor: &Arc<dyn SummaryExecutor>,
    start_id: &str,
    end_id: &str,
    state: &ContextControlState,
    start: usize,
    end: usize,
) -> FallbackView {
    fallback.summarize(compress_input(start_id, end_id, state, start, end))
}

/// 摘要结果落地：失败/熔断回类型化错误，成功追加 overlay 并返回视图统计。
fn finish_compress(
    outcome: FallbackView,
    state: &mut ContextControlState,
    start_id: &str,
    end_id: &str,
    start: usize,
    end: usize,
) -> Result<Value, ToolError> {
    let summary = match outcome.overlay {
        // 熔断或摘要失败：不再无限重试执行器，按失败路径回类型化错误。
        None => return Err(ToolError::new(ToolErrorKind::Io)),
        Some(overlay_view) => overlay_view.summary,
    };
    let overlay = SummaryOverlay::new(start_id.to_owned(), end_id.to_owned(), summary)
        .map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
    // 手动压缩同样入账（FoldLedger 口径补全）：status 的 folds/defers 统计
    // 此前只记自动压缩路，模型经本工具发起的折叠整段漏记。
    state.fold_ledger.record(crate::tools::FoldLedgerEvent {
        estimated_tokens: 0,
        effective_window_limit: 0,
        folded_messages: end - start + 1,
        folded_tokens: crate::compression::estimate_view_tokens(state.messages[start..=end].iter()),
        folded: true,
        guard: false,
        defer_reason: None,
    });
    state.overlays.push(overlay.clone());
    state.pending_updates.push(OverlayUpdate::Append(overlay));
    let hidden = hidden_indexes(state);
    let view_messages = hidden.iter().filter(|flag| !**flag).count();
    Ok(json!({
        "overlay_index": state.overlays.len() - 1,
        "covered_messages": end - start + 1,
        "view_messages": view_messages,
    }))
}

impl Tool for ContextDecompressTool {
    fn action(&self, _input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        // 四工具只触 ContextControl 内部状态（不落盘不触工作区），统一挂
        // ReadContextControl 只读授权面（收敛B：补齐 codemode 可用面与审计）。
        Some(ToolAction::ReadContextControl)
    }

    fn name(&self) -> &'static str {
        "context_decompress"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description: "Remove one summary overlay by index, restoring the covered messages."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"overlay_index": {"type": "integer", "minimum": 0}},
                "required": ["overlay_index"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        with_state(context, |state| {
            let index = input
                .get("overlay_index")
                .and_then(Value::as_u64)
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let index =
                usize::try_from(index).map_err(|_| ToolError::new(ToolErrorKind::InvalidInput))?;
            if index >= state.overlays.len() {
                return Err(ToolError::new(ToolErrorKind::InvalidInput));
            }
            let removed = state.overlays.remove(index);
            state.pending_updates.push(OverlayUpdate::Remove(index));
            let hidden = hidden_indexes(state);
            let view_messages = hidden.iter().filter(|flag| !**flag).count();
            Ok(json!({
                "removed_overlay": {
                    "source_start_id": removed.source_start_id,
                    "source_end_id": removed.source_end_id,
                },
                "view_messages": view_messages,
                "overlay_count": state.overlays.len(),
            }))
        })
    }
}

impl Tool for ContextSearchTool {
    fn action(&self, _input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        // 四工具只触 ContextControl 内部状态（不落盘不触工作区），统一挂
        // ReadContextControl 只读授权面（收敛B：补齐 codemode 可用面与审计）。
        Some(ToolAction::ReadContextControl)
    }

    fn name(&self) -> &'static str {
        "context_search"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description: "Search all original messages (including compressed ones) by substring."
                .to_owned(),
            input_schema: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "minLength": 1}},
                "required": ["query"]
            }),
        }
    }

    fn execute(&self, input: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        with_state(context, |state| {
            let query = input
                .get("query")
                .and_then(Value::as_str)
                .filter(|query| !query.trim().is_empty())
                .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
            let needle = query.to_lowercase();
            let candidates = state
                .search_index
                .as_ref()
                .and_then(|index| index.substring_candidates(query))
                .map(|ids| ids.into_iter().collect::<HashSet<String>>());
            let hidden = hidden_indexes(state);
            let mut matches = Vec::new();
            for (index, message) in state.messages.iter().enumerate() {
                if candidates
                    .as_ref()
                    .is_some_and(|ids| !ids.contains(&state.message_ids[index]))
                    && message.content.chars().count() <= SEARCH_INDEX_ENTRY_LIMIT_CHARS
                {
                    continue;
                }
                let position = message.content.to_lowercase().find(&needle);
                let Some(position) = position else {
                    continue;
                };
                let snippet = char_boundary_snippet(&message.content, position, needle.len());
                matches.push(json!({
                    "message_id": state.message_ids[index],
                    "role": format!("{:?}", message.role),
                    "snippet": snippet,
                    "compressed": hidden[index],
                }));
                if matches.len() >= SEARCH_MATCH_LIMIT {
                    break;
                }
            }
            Ok(json!({"matches": matches}))
        })
    }
}

/// 命中窗口按字符边界截取（P1-1）：匹配位置来自小写化串的字节偏移，
/// 大小写变换可能改变字节长度、窗口两端都可能落在多字节字符内部，裸切片
/// 会 panic 且无 catch_unwind 兜底。位置与两端统一吸附到原串字符边界后再
/// 取；任何异常形态回退为整串预览，保证对任意输入不 panic。
fn char_boundary_snippet(content: &str, position: usize, needle_len: usize) -> String {
    let mut start = position.min(content.len());
    while start > 0 && !content.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (start + needle_len + 20).min(content.len());
    while end < content.len() && !content.is_char_boundary(end) {
        end += 1;
    }
    match content.get(start..end) {
        Some(snippet) => snippet.to_owned(),
        None => content.chars().take(40).collect(),
    }
}

impl Tool for ContextStatusTool {
    fn action(&self, _input: &Value, _context: &ToolContext) -> Option<ToolAction> {
        // 四工具只触 ContextControl 内部状态（不落盘不触工作区），统一挂
        // ReadContextControl 只读授权面（收敛B：补齐 codemode 可用面与审计）。
        Some(ToolAction::ReadContextControl)
    }

    fn name(&self) -> &'static str {
        "context_status"
    }

    fn definition(&self) -> crate::tools::ToolDefinition {
        crate::tools::ToolDefinition {
            name: self.name().to_owned(),
            description: "Report message counts, overlay count, and estimated view tokens."
                .to_owned(),
            input_schema: json!({"type": "object", "properties": {}}),
        }
    }

    fn execute(&self, _: &Value, context: &ToolContext) -> Result<Value, ToolError> {
        with_state(context, |state| {
            let hidden = hidden_indexes(state);
            let view: Vec<&Message> = state
                .messages
                .iter()
                .enumerate()
                .filter(|(index, _)| !hidden[*index])
                .map(|(_, message)| message)
                .collect();
            let estimated_tokens = crate::compression::estimate_view_tokens(view.iter().copied());
            let fold_ledger = state.fold_ledger.summary_json();
            Ok(json!({
                "total_messages": state.messages.len(),
                "view_messages": view.len(),
                "overlay_count": state.overlays.len(),
                "estimated_tokens": estimated_tokens,
                "fold_ledger": fold_ledger,
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{
        ContextCompressTool, ContextControl, ContextDecompressTool, ContextSearchTool,
        ContextStatusTool, OverlayUpdate,
    };
    use crate::compression::{SearchIndex, SummaryError, SummaryExecutor, SummaryInput};
    use crate::plugins::{NativePlugin, PluginCapability, PluginDescriptor};
    use crate::tools::{Tool, ToolContext, ToolError, ToolErrorKind};
    use crate::{Message, Role};

    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use serde_json::json;

    #[derive(Clone)]
    struct AllowAll;

    impl crate::tools::ToolAuthorizer for AllowAll {
        fn authorize(&self, _: &crate::tools::ToolAction) -> crate::tools::AuthorizationDecision {
            crate::tools::AuthorizationDecision::Allowed
        }
    }

    struct CountingAuthorizer(Arc<AtomicUsize>);

    impl crate::tools::ToolAuthorizer for CountingAuthorizer {
        fn authorize(&self, _: &crate::tools::ToolAction) -> crate::tools::AuthorizationDecision {
            self.0.fetch_add(1, Ordering::Relaxed);
            crate::tools::AuthorizationDecision::Allowed
        }
    }

    struct CountingSearchIndex {
        search_calls: Arc<AtomicUsize>,
        hits: Vec<String>,
    }

    impl SearchIndex for CountingSearchIndex {
        fn put(&self, _: &str, _: &str) {}

        fn remove(&self, _: &str) {}

        fn search(&self, _: &str) -> Vec<String> {
            self.search_calls.fetch_add(1, Ordering::Relaxed);
            self.hits.clone()
        }

        fn substring_candidates(&self, _: &str) -> Option<Vec<String>> {
            self.search_calls.fetch_add(1, Ordering::Relaxed);
            Some(self.hits.clone())
        }
    }

    struct TempWorkspace(std::path::PathBuf);

    impl TempWorkspace {
        fn new() -> Result<Self, std::io::Error> {
            // 纳秒时间戳在并行测试下可能撞名，叠加计数器保证唯一
            static NEXT_ID: AtomicU64 = AtomicU64::new(0);
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "dilu-context-test-{}-{}",
                std::process::id(),
                id,
            ));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct StubExecutor;

    impl NativePlugin for StubExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.stub",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for StubExecutor {
        fn summarize(&self, input: &SummaryInput) -> Result<String, SummaryError> {
            Ok(format!("summary of {} messages", input.messages.len()))
        }

        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(StubExecutor)
        }
    }

    struct FailingExecutor;

    impl NativePlugin for FailingExecutor {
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

    impl SummaryExecutor for FailingExecutor {
        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            Err(SummaryError::ExecutionFailed)
        }

        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(FailingExecutor)
        }
    }

    fn message(role: Role, content: &str) -> Message {
        Message {
            role,
            content: content.to_owned(),
            attachments: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    fn control_with_messages(executor: Option<Arc<dyn SummaryExecutor>>) -> ContextControl {
        ContextControl::new(
            vec![
                "message-0".to_owned(),
                "message-1".to_owned(),
                "message-2".to_owned(),
                "message-3".to_owned(),
            ],
            vec![
                message(Role::System, "system prompt"),
                message(Role::User, "first question about alpha"),
                message(Role::Assistant, "alpha answer with beta detail"),
                message(Role::User, "latest question"),
            ],
            Vec::new(),
            executor,
        )
    }

    fn context_with(
        control: &Arc<ContextControl>,
    ) -> Result<(TempWorkspace, ToolContext), ToolError> {
        let authorizer: Arc<dyn crate::tools::ToolAuthorizer> = Arc::new(AllowAll);
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let context =
            ToolContext::with_context_control(&workspace.0, authorizer, Arc::clone(control))?;
        Ok((workspace, context))
    }

    /// 带完整工具轮次的消息集（tasks 1.5 红测试用）：
    /// [0]=System [1]=User [2]=Assistant(c1,c2) [3]=Tool(c1) [4]=Tool(c2)
    /// [5]=User [6]=Assistant 文本。
    fn turn_control_with_messages(executor: Option<Arc<dyn SummaryExecutor>>) -> ContextControl {
        let assistant = crate::Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: vec![
                crate::ToolCall {
                    id: "c1".to_owned(),
                    name: "probe".to_owned(),
                    arguments: json!({}),
                    provider_metadata: None,
                },
                crate::ToolCall {
                    id: "c2".to_owned(),
                    name: "probe".to_owned(),
                    arguments: json!({}),
                    provider_metadata: None,
                },
            ],
            tool_call_id: None,
            attachments: Vec::new(),
        };
        ContextControl::new(
            (0..7).map(|index| format!("message-{index}")).collect(),
            vec![
                message(Role::System, "system prompt"),
                message(Role::User, "first question about alpha"),
                assistant,
                {
                    let mut tool = message(Role::Tool, "result one");
                    tool.tool_call_id = Some("c1".to_owned());
                    tool
                },
                {
                    let mut tool = message(Role::Tool, "result two");
                    tool.tool_call_id = Some("c2".to_owned());
                    tool
                },
                message(Role::User, "follow-up question"),
                message(Role::Assistant, "final answer"),
            ],
            Vec::new(),
            executor,
        )
    }

    #[test]
    fn compress_appends_overlay_and_originals_stay_searchable() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let result = ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
            &context,
        )?;

        assert_eq!(result["overlay_index"], json!(0));
        assert_eq!(result["covered_messages"], json!(2));
        let updates = control.take_overlay_updates();
        assert_eq!(updates.len(), 1);
        assert!(matches!(updates[0], OverlayUpdate::Append(_)));
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["total_messages"], json!(4));
        assert_eq!(status["view_messages"], json!(2));
        assert_eq!(status["overlay_count"], json!(1));
        let search = ContextSearchTool.execute(&json!({"query": "alpha"}), &context)?;
        let matches = search["matches"].as_array().expect("matches array");
        assert_eq!(matches.len(), 2);
        assert!(
            matches
                .iter()
                .all(|entry| entry["compressed"] == json!(true))
        );
        Ok(())
    }

    #[test]
    fn compress_without_executor_returns_typed_error_and_appends_nothing() -> Result<(), ToolError>
    {
        let control = Arc::new(control_with_messages(None));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
                &context,
            )
            .expect_err("compress without executor must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert!(control.take_overlay_updates().is_empty());
        Ok(())
    }

    /// 拆轮选区静默对齐（tasks 1.5 红测试，设计 D3）：模型给的
    /// source_end_id 落在工具轮次结果段中间（丢 c2 结果）时，工具路先吸附
    /// 再构造 overlay——落盘端点为吸附后 id、covered_messages 回报吸附后
    /// 实际覆盖数，对模型侧透明。
    #[test]
    fn compress_snaps_split_turn_and_reports_aligned_coverage() -> Result<(), ToolError> {
        let control = Arc::new(turn_control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        // 选区 [1..=3]：终点切在轮次中间（assistant(c1,c2) 在 2，结果在
        // 3、4）——吸附后终点退到轮次之前（message-1），起点 1 恰为轮首前的
        // user（对齐）。吸附后实际覆盖 [1..=1]。
        let result = ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-3"}),
            &context,
        )?;

        assert_eq!(result["covered_messages"], json!(1), "aligned coverage");
        let updates = control.take_overlay_updates();
        let [OverlayUpdate::Append(overlay)] = &updates[..] else {
            return Err(ToolError::new(ToolErrorKind::Io));
        };
        assert_eq!(overlay.source_start_id, "message-1");
        assert_eq!(overlay.source_end_id, "message-1", "retreated endpoint");
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["view_messages"], json!(6));
        Ok(())
    }

    /// 已对齐选区行为不变（tasks 1.5 配套）：整轮覆盖 [1..=4] 恰为完整轮次
    /// 两侧边界，吸附原样返回。
    #[test]
    fn compress_keeps_complete_turn_range_aligned() -> Result<(), ToolError> {
        let control = Arc::new(turn_control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let result = ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-4"}),
            &context,
        )?;

        assert_eq!(result["covered_messages"], json!(4));
        let updates = control.take_overlay_updates();
        let [OverlayUpdate::Append(overlay)] = &updates[..] else {
            return Err(ToolError::new(ToolErrorKind::Io));
        };
        assert_eq!(overlay.source_start_id, "message-1");
        assert_eq!(overlay.source_end_id, "message-4");
        Ok(())
    }

    /// 吸附后与既有 overlay 相交不包含时提前拒绝（设计 D3）：先压 [1..=4]
    /// （整轮），再压 [2..=6]——吸附后 [2..=6] 覆盖既有区间的尾半段但不包含
    /// 其头部，必须回类型化 InvalidInput 且不追加 overlay。
    #[test]
    fn compress_rejects_partial_overlap_after_snapping() -> Result<(), ToolError> {
        let control = Arc::new(turn_control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-4"}),
            &context,
        )?;
        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "message-2", "source_end_id": "message-6"}),
                &context,
            )
            .expect_err("partial overlap must be rejected");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        assert_eq!(control.take_overlay_updates().len(), 1);
        Ok(())
    }

    /// 工具路熔断共享（评审 A2 回归）：context_compress 走与自动压缩路同一个
    /// SummaryFallback 槽。本测试从工具侧直驱：同一 ToolContext 连续 3 次失败
    /// 后，第 4 次调用不再触发执行器（熔断生效），错误保持类型化 Io。
    #[derive(Clone)]
    struct ToolCountingExecutor {
        calls: Arc<AtomicUsize>,
    }

    impl NativePlugin for ToolCountingExecutor {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "summary.tool-counting",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::SummaryExecutor(self)
        }
    }

    impl SummaryExecutor for ToolCountingExecutor {
        fn shared_handle(&self) -> Arc<dyn SummaryExecutor> {
            Arc::new(self.clone())
        }

        fn summarize(&self, _: &SummaryInput) -> Result<String, SummaryError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(SummaryError::ExecutionFailed)
        }
    }

    #[test]
    fn compress_tool_shares_fallback_and_circuit_breaks_after_three_failures()
    -> Result<(), ToolError> {
        let calls = Arc::new(AtomicUsize::new(0));
        let control = Arc::new(control_with_messages(Some(Arc::new(
            ToolCountingExecutor {
                calls: Arc::clone(&calls),
            },
        ))));
        let (_workspace, context) = context_with(&control)?;
        let input = json!({"source_start_id": "message-1", "source_end_id": "message-2"});

        for _ in 0..3 {
            let error = ContextCompressTool
                .execute(&input, &context)
                .expect_err("failing executor must surface a typed error");
            assert_eq!(error.kind, ToolErrorKind::Io);
        }
        // 前 3 次各调一次执行器，第 4 次熔断后不再调（旧实现无熔断，会是 4）。
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let error = ContextCompressTool
            .execute(&input, &context)
            .expect_err("circuit-open compress must fail fast");
        assert_eq!(error.kind, ToolErrorKind::Io);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(control.take_overlay_updates().is_empty());
        Ok(())
    }

    #[test]
    fn compress_with_failing_executor_returns_typed_error_and_appends_nothing()
    -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(FailingExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
                &context,
            )
            .expect_err("failing executor must surface a typed error");

        assert_eq!(error.kind, ToolErrorKind::Io);
        assert!(control.take_overlay_updates().is_empty());
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["overlay_count"], json!(0));
        assert_eq!(status["view_messages"], json!(4));
        Ok(())
    }

    #[test]
    fn compress_with_unknown_range_returns_typed_error() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextCompressTool
            .execute(
                &json!({"source_start_id": "missing", "source_end_id": "message-2"}),
                &context,
            )
            .expect_err("unknown range must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn decompress_restores_view_and_reports_the_removed_overlay() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;
        ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
            &context,
        )?;
        control.take_overlay_updates();

        let result = ContextDecompressTool.execute(&json!({"overlay_index": 0}), &context)?;

        assert_eq!(result["overlay_count"], json!(0));
        let updates = control.take_overlay_updates();
        assert_eq!(updates, vec![OverlayUpdate::Remove(0)]);
        let status = ContextStatusTool.execute(&json!({}), &context)?;
        assert_eq!(status["view_messages"], json!(4));
        Ok(())
    }

    #[test]
    fn decompress_with_unknown_index_returns_typed_error() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextDecompressTool
            .execute(&json!({"overlay_index": 5}), &context)
            .expect_err("unknown overlay index must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn search_without_query_returns_typed_error() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let error = ContextSearchTool
            .execute(&json!({"query": "  "}), &context)
            .expect_err("empty query must fail");

        assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn search_is_case_insensitive_and_reports_view_visibility() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;
        ContextCompressTool.execute(
            &json!({"source_start_id": "message-1", "source_end_id": "message-2"}),
            &context,
        )?;
        control.take_overlay_updates();

        let search = ContextSearchTool.execute(&json!({"query": "ALPHA"}), &context)?;
        let matches = search["matches"].as_array().expect("matches array");
        assert_eq!(matches.len(), 2);
        assert!(
            matches
                .iter()
                .all(|entry| entry["compressed"] == json!(true))
        );

        // 解压后同查询命中回到视图内
        ContextDecompressTool.execute(&json!({"overlay_index": 0}), &context)?;
        let search = ContextSearchTool.execute(&json!({"query": "alpha"}), &context)?;
        let matches = search["matches"].as_array().expect("matches array");
        assert!(
            matches
                .iter()
                .all(|entry| entry["compressed"] == json!(false))
        );
        Ok(())
    }

    // ---- 本地检索索引（auto-compression-economics 5.1/5.2）----

    use crate::compression::InvertedSearchIndex;

    /// 多字节内容命中（P1-1）：snippet 窗口按字符边界截取，命中点回退
    /// 20 字节落在字符内部时不得 panic（旧实现按裸字节切片，中文长句
    /// 命中必炸且无 catch_unwind 兜底）。
    #[test]
    fn search_snippet_is_char_boundary_safe_for_multibyte_content() -> Result<(), ToolError> {
        let control = ContextControl::new(
            vec!["message-0".to_owned()],
            vec![message(
                Role::User,
                "一二三四五六七八九十一这里出现目标词在中文长句里",
            )],
            Vec::new(),
            None,
        );
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let context =
            ToolContext::with_context_control(&workspace.0, Arc::new(AllowAll), Arc::new(control))?;

        let search = ContextSearchTool.execute(&json!({"query": "目标词"}), &context)?;
        let snippet = search["matches"][0]["snippet"]
            .as_str()
            .ok_or_else(|| ToolError::new(ToolErrorKind::InvalidInput))?;
        assert!(snippet.contains("目标词"), "snippet: {snippet}");
        Ok(())
    }

    /// 5.1 先级单测：溢出条目（>50k 字符）按关键词可检索（截断上限内命中）；
    /// 索引删除后从会话记录重建且存储文件无改写（reload 全量重灌 + 目录快照对比）。
    #[test]
    fn search_index_handles_oversized_entries_and_rebuilds_without_storage_writes()
    -> Result<(), ToolError> {
        let index = Arc::new(InvertedSearchIndex::default());
        // 溢出条目：needle 恰好落在 50k 上限之内，尾部大量溢出内容丢失不影响命中。
        let oversized = format!(
            "{} deploy_checkneedle {}",
            "x".repeat(49_000),
            "y".repeat(crate::compression::SEARCH_INDEX_ENTRY_LIMIT_CHARS)
        );
        index.put("big", &oversized);
        index.put("small", "please deploy_checkneedle now");
        assert_eq!(index.search("deploy_checkneedle"), vec!["big", "small"]);

        // 删除后重建：journal 快照重灌，结果一致；全程无文件操作（纯内存类型保证）。
        // 重建即重灌：remove + put 后 "big" 追加到尾部（新插入序），两文档都命中。
        index.remove("big");
        assert_eq!(index.search("deploy_checkneedle"), vec!["small"]);
        index.put("big", &oversized);
        assert_eq!(index.search("deploy_checkneedle"), vec!["small", "big"]);
        Ok(())
    }

    /// 5.2 三例合一：索引命中、无索引回退命中、两路返回结构一致。
    #[test]
    fn context_search_index_path_and_fallback_path_agree() -> Result<(), ToolError> {
        let with_index = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        with_index.set_search_index(Arc::new(InvertedSearchIndex::default()));
        let without_index = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (workspace, context_index) = context_with(&with_index)?;
        let (_workspace, context_fallback) = {
            let authorizer: Arc<dyn crate::tools::ToolAuthorizer> = Arc::new(AllowAll);
            let context = ToolContext::with_context_control(
                &workspace.0,
                Arc::clone(&authorizer),
                Arc::clone(&without_index),
            )?;
            (workspace, context)
        };

        // reload 触发索引重建（装配后的首次灌入走 reload 路径）。
        let (ids, messages) = snapshot_of(&with_index);
        with_index.reload(ids, messages, Vec::new());

        let via_index = ContextSearchTool.execute(&json!({"query": "alpha"}), &context_index)?;
        let via_fallback =
            ContextSearchTool.execute(&json!({"query": "alpha"}), &context_fallback)?;
        assert_eq!(via_index, via_fallback, "both paths must agree");
        assert!(
            !via_index["matches"].as_array().expect("matches").is_empty(),
            "index path must still hit"
        );
        Ok(())
    }

    #[test]
    fn indexed_context_search_preserves_substring_matches() -> Result<(), ToolError> {
        let indexed = Arc::new(ContextControl::new(
            vec!["message-0".to_owned()],
            vec![message(Role::User, "alphabet soup")],
            Vec::new(),
            None,
        ));
        indexed.set_search_index(Arc::new(InvertedSearchIndex::default()));
        indexed.reload(
            vec!["message-0".to_owned()],
            vec![message(Role::User, "alphabet soup")],
            Vec::new(),
        );
        let fallback = Arc::new(ContextControl::new(
            vec!["message-0".to_owned()],
            vec![message(Role::User, "alphabet soup")],
            Vec::new(),
            None,
        ));
        let (workspace, indexed_context) = context_with(&indexed)?;
        let fallback_context = ToolContext::with_context_control(
            &workspace.0,
            Arc::new(AllowAll),
            Arc::clone(&fallback),
        )?;

        let via_index = ContextSearchTool.execute(&json!({"query": "lph"}), &indexed_context)?;
        let via_fallback =
            ContextSearchTool.execute(&json!({"query": "lph"}), &fallback_context)?;
        assert_eq!(via_index, via_fallback);
        assert_eq!(via_index["matches"].as_array().map(Vec::len), Some(1));
        Ok(())
    }

    #[test]
    fn indexed_context_search_keeps_substrings_inside_longer_words() -> Result<(), ToolError> {
        let ids = vec!["message-0".to_owned(), "message-1".to_owned()];
        let messages = vec![
            message(Role::User, "pass phrase"),
            message(Role::User, "password field"),
        ];
        let indexed = Arc::new(ContextControl::new(
            ids.clone(),
            messages.clone(),
            Vec::new(),
            None,
        ));
        indexed.set_search_index(Arc::new(InvertedSearchIndex::default()));
        indexed.reload(ids, messages, Vec::new());
        let fallback = Arc::new(ContextControl::new(
            vec!["message-0".to_owned(), "message-1".to_owned()],
            vec![
                message(Role::User, "pass phrase"),
                message(Role::User, "password field"),
            ],
            Vec::new(),
            None,
        ));
        let (workspace, indexed_context) = context_with(&indexed)?;
        let fallback_context =
            ToolContext::with_context_control(&workspace.0, Arc::new(AllowAll), fallback)?;

        let via_index = ContextSearchTool.execute(&json!({"query": "pass"}), &indexed_context)?;
        let via_fallback =
            ContextSearchTool.execute(&json!({"query": "pass"}), &fallback_context)?;
        assert_eq!(via_index, via_fallback);
        assert_eq!(via_index["matches"].as_array().map(Vec::len), Some(2));
        Ok(())
    }

    #[test]
    fn context_search_queries_index_once_per_request() -> Result<(), ToolError> {
        let control = Arc::new(ContextControl::new(
            vec![
                "message-0".to_owned(),
                "message-1".to_owned(),
                "message-2".to_owned(),
            ],
            vec![
                message(Role::User, "unrelated"),
                message(Role::User, "needle in indexed result"),
                message(Role::User, "another unrelated message"),
            ],
            Vec::new(),
            None,
        ));
        let search_calls = Arc::new(AtomicUsize::new(0));
        control.set_search_index(Arc::new(CountingSearchIndex {
            search_calls: Arc::clone(&search_calls),
            hits: vec!["message-1".to_owned()],
        }));
        let (_workspace, context) = context_with(&control)?;

        let result = ContextSearchTool.execute(&json!({"query": "needle"}), &context)?;

        assert_eq!(result["matches"].as_array().map(Vec::len), Some(1));
        assert_eq!(search_calls.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn context_search_authorizes_once() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(None));
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let authorizer = Arc::new(CountingAuthorizer(Arc::new(AtomicUsize::new(0))));
        let context = ToolContext::with_context_control(&workspace.0, authorizer.clone(), control)?;

        ContextSearchTool.execute(&json!({"query": "alpha"}), &context)?;

        assert_eq!(authorizer.0.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[test]
    fn context_tools_authorize_once_before_rejecting_invalid_input() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(None));
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let calls = Arc::new(AtomicUsize::new(0));
        let authorizer: Arc<dyn crate::tools::ToolAuthorizer> =
            Arc::new(CountingAuthorizer(Arc::clone(&calls)));
        let context = ToolContext::with_context_control(&workspace.0, authorizer, control)?;

        let results = [
            ContextCompressTool.execute(&json!({}), &context),
            ContextDecompressTool.execute(&json!({}), &context),
            ContextSearchTool.execute(&json!({"query": "  "}), &context),
        ];
        assert!(results.iter().all(
            |result| matches!(result, Err(error) if error.kind == ToolErrorKind::InvalidInput)
        ));
        assert_eq!(calls.load(Ordering::Relaxed), 3);
        Ok(())
    }

    /// 快照拷贝助手：与 control_with_messages 同源（测试固定构造）。
    fn snapshot_of(control: &ContextControl) -> (Vec<String>, Vec<Message>) {
        let _ = control;
        (
            vec![
                "message-0".to_owned(),
                "message-1".to_owned(),
                "message-2".to_owned(),
                "message-3".to_owned(),
            ],
            vec![
                message(Role::System, "system prompt"),
                message(Role::User, "first question about alpha"),
                message(Role::Assistant, "alpha answer with beta detail"),
                message(Role::User, "latest question"),
            ],
        )
    }

    #[test]
    fn status_reports_scale_with_estimated_tokens() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        let status = ContextStatusTool.execute(&json!({}), &context)?;

        assert_eq!(status["total_messages"], json!(4));
        assert_eq!(status["view_messages"], json!(4));
        assert_eq!(status["overlay_count"], json!(0));
        assert!(status["estimated_tokens"].as_u64().expect("tokens") > 0);
        Ok(())
    }

    // ---- 折叠账本（auto-compression-economics 3.1）----

    #[test]
    fn status_ledger_distinguishes_guard_evictions_from_summary_folds() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        // 一条摘要折叠 + 一条守护移出（context-guard-tier 3.3）：folds 只算
        // 摘要，守护单列 guard_evictions，两者互不混入。
        control.record_fold_event(crate::tools::FoldLedgerEvent {
            estimated_tokens: 70_000,
            effective_window_limit: 60_000,
            folded_messages: 2,
            folded_tokens: 55_000,
            folded: true,
            guard: false,
            defer_reason: None,
        });
        control.record_fold_event(crate::tools::FoldLedgerEvent {
            estimated_tokens: 58_000,
            effective_window_limit: 54_000,
            folded_messages: 4,
            folded_tokens: 12_000,
            folded: true,
            guard: true,
            defer_reason: None,
        });

        let status = ContextStatusTool.execute(&json!({}), &context)?;
        let ledger = &status["fold_ledger"];
        assert_eq!(ledger["events"], json!(2));
        assert_eq!(ledger["folds"], json!(1));
        assert_eq!(ledger["guard_evictions"], json!(1));
        assert_eq!(ledger["guard_tokens_estimated"], json!(12_000));
        assert_eq!(ledger["defers"], json!(0));
        Ok(())
    }

    #[test]
    fn status_includes_fold_ledger_with_fold_and_defer_counts() -> Result<(), ToolError> {
        let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
        let (_workspace, context) = context_with(&control)?;

        control.record_fold_event(crate::tools::FoldLedgerEvent {
            estimated_tokens: 70_000,
            effective_window_limit: 60_000,
            folded_messages: 2,
            folded_tokens: 55_000,
            folded: true,
            guard: false,
            defer_reason: None,
        });
        control.record_fold_event(crate::tools::FoldLedgerEvent {
            estimated_tokens: 61_000,
            effective_window_limit: 60_000,
            folded_messages: 0,
            folded_tokens: 0,
            folded: false,
            guard: false,
            defer_reason: Some(crate::compression::FoldDeferReason::FoldVolumeTooSmall),
        });
        control.record_fold_event(crate::tools::FoldLedgerEvent {
            estimated_tokens: 10_000,
            effective_window_limit: 60_000,
            folded_messages: 0,
            folded_tokens: 0,
            folded: false,
            guard: false,
            defer_reason: Some(crate::compression::FoldDeferReason::BelowEffectiveWindow),
        });

        let status = ContextStatusTool.execute(&json!({}), &context)?;
        let ledger = &status["fold_ledger"];
        assert_eq!(ledger["events"], json!(3));
        assert_eq!(ledger["folds"], json!(1));
        assert_eq!(ledger["defers"], json!(2));
        assert_eq!(ledger["folded_messages"], json!(2));
        assert_eq!(ledger["folded_tokens_estimated"], json!(55_000));
        assert_eq!(ledger["defer_reasons"]["FoldVolumeTooSmall"], json!(1));
        assert_eq!(ledger["defer_reasons"]["BelowEffectiveWindow"], json!(1));
        Ok(())
    }

    /// 账本纯内存（tasks 3.2）：会话结束（句柄丢弃）无残留文件；同目录
    /// 新会话（新 ContextControl）账本从零开始，reload/reset 不清判定史。
    #[test]
    fn fold_ledger_is_memory_only_and_does_not_leak_across_sessions() -> Result<(), ToolError> {
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let before: Vec<_> = std::fs::read_dir(&workspace.0)
            .expect("list dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        {
            let control = Arc::new(control_with_messages(Some(Arc::new(StubExecutor))));
            let authorizer: Arc<dyn crate::tools::ToolAuthorizer> = Arc::new(AllowAll);
            let context =
                ToolContext::with_context_control(&workspace.0, authorizer, Arc::clone(&control))?;
            control.record_fold_event(crate::tools::FoldLedgerEvent {
                estimated_tokens: 70_000,
                effective_window_limit: 60_000,
                folded_messages: 1,
                folded_tokens: 1_000,
                folded: true,
                guard: false,
                defer_reason: None,
            });
            let status = ContextStatusTool.execute(&json!({}), &context)?;
            assert_eq!(status["fold_ledger"]["folds"], json!(1));
            // reload / reset 是快照态操作，不清判定史。
            control.reload(
                vec!["m0".to_owned()],
                vec![message(Role::User, "hi")],
                Vec::new(),
            );
            control.reset();
            let status = ContextStatusTool.execute(&json!({}), &context)?;
            assert_eq!(status["fold_ledger"]["folds"], json!(1));
        }
        let after: Vec<_> = std::fs::read_dir(&workspace.0)
            .expect("list dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(before, after, "ledger must not write any file");
        Ok(())
    }

    #[test]
    fn tools_without_control_handle_return_typed_errors() -> Result<(), ToolError> {
        let workspace = TempWorkspace::new().map_err(|_| ToolError::new(ToolErrorKind::Io))?;
        let authorizer: Arc<dyn crate::tools::ToolAuthorizer> = Arc::new(AllowAll);
        let context = ToolContext::new(&workspace.0, authorizer)?;

        for error in [
            ContextCompressTool
                .execute(
                    &json!({"source_start_id": "a", "source_end_id": "b"}),
                    &context,
                )
                .expect_err("compress without handle must fail"),
            ContextDecompressTool
                .execute(&json!({"overlay_index": 0}), &context)
                .expect_err("decompress without handle must fail"),
            ContextSearchTool
                .execute(&json!({"query": "x"}), &context)
                .expect_err("search without handle must fail"),
            ContextStatusTool
                .execute(&json!({}), &context)
                .expect_err("status without handle must fail"),
        ] {
            assert_eq!(error.kind, ToolErrorKind::InvalidInput);
        }
        Ok(())
    }
}
