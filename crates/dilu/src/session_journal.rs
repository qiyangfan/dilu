//! 会话日志持久层：journal 打开/分支/回溯/追加 + 消息记录的编解码与重放。
//! 记录格式 append-only（宪法 Article 4）：记录永不删，回溯只落分支标记。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use dilu_core::agent::{AgentError, AgentJournal};
use dilu_core::compression::{ContextSnapshot, SummaryOverlay, apply_summary_overlays};
use dilu_core::{
    ImageAttachment, Message, Role, ToolCall, base64_decode_image, base64_encode_image,
    validate_image_attachments,
};
use dilu_session::{SessionError, SessionRecord, SessionStore};
use serde_json::{Value, json};

/// 记录种类（journal 契约）：会话头 / 消息 / btw 交换 / 摘要覆盖及其撤销 / 分支标记。
pub(crate) const SESSION_KIND: &str = "agent.session";
pub(crate) const MESSAGE_KIND: &str = "agent.message";
pub(crate) const BTW_KIND: &str = "agent.btw";
pub(crate) const SUMMARY_OVERLAY_KIND: &str = "agent.summary_overlay";
pub(crate) const SUMMARY_OVERLAY_REMOVE_KIND: &str = "agent.summary_overlay_remove";
pub(crate) const BRANCH_KIND: &str = "agent.branch";

static NEXT_RECORD_ID: AtomicU64 = AtomicU64::new(0);

pub struct SessionJournal {
    pub(crate) store: SessionStore,
    last_record_id: Option<String>,
    messages: Vec<Message>,
    message_record_ids: Vec<String>,
    overlays: Vec<SummaryOverlay>,
    /// overlay 记录序位 → 内存 applied 下标的映射（设计 D4 跳过占位）：
    /// Some(i) = 该序位记录已应用且是 overlays[i]；None = 回放时跳过的
    /// 不可应用 overlay。remove 记录按记录序位落盘（与旧版写入侧的内存
    /// 序位一致），写侧经此映射翻译，重放按序位对账，两侧永不错位。
    overlay_slots: Vec<Option<usize>>,
    /// 活跃分支上最后一条 user 消息的记录 ID（分叉默认点；None = 尚无用户消息）。
    last_user_record_id: Option<String>,
}

impl SessionJournal {
    pub fn open(
        path: impl AsRef<std::path::Path>,
        provider_id: &str,
        model: &str,
    ) -> Result<Self, SessionError> {
        let mut store = SessionStore::open(path)?;
        let records = store.read_all()?.to_vec();
        if records.is_empty() {
            let root = SessionRecord::new(
                next_record_id(),
                None,
                SESSION_KIND.to_owned(),
                json!({"provider": provider_id, "model": model}),
            );
            store.append(root)?;
        } else if records.first().map(|record| record.kind.as_str()) != Some(SESSION_KIND) {
            return Err(SessionError::InvalidRecord { line: 1 });
        }

        let view = replay_records(&records)?;
        let ReplayedView {
            messages,
            message_record_ids,
            overlays,
            overlay_slots,
        } = view;
        // 经复核不收敛（评审小瑕误判）：records 是 store 初始读副本，open
        // 期可能 append 过 root，store 末记录 ≠ records.last()；语义必须
        // 以 store 实时态为准。
        let last_record_id = store.read_all()?.last().map(|record| record.id.clone());
        let last_user_record_id = message_record_ids
            .iter()
            .zip(&messages)
            .rev()
            .find(|(_, message)| message.role == Role::User)
            .map(|(id, _)| id.clone());
        let mut journal = Self {
            store,
            last_record_id,
            messages,
            message_record_ids,
            overlays,
            overlay_slots,
            last_user_record_id,
        };
        // 活跃分支还原（design D2 修订）：一律按「末记录祖先链」重建——分叉后
        // 续写记录接在分叉点（或 branch 标记）之下，末记录祖先链即活跃分支；
        // 未分叉时该链 == 整文件线性重放，视图不变。branch 标记承担 spec
        // 「活跃分支变化须留痕」的落盘义务，重开裁剪统一走末记录祖先链。
        if let Some(tip) = journal
            .store
            .read_all()?
            .last()
            .map(|record| record.id.clone())
        {
            journal.activate_branch(&tip)?;
        }
        Ok(journal)
    }

    /// 把内存面切换到 tip 所在分支（read_path 祖先链重建消息与 overlay 视图）。
    /// 存储不动，只裁剪内存视图；tip 不存在报错。
    fn activate_branch(&mut self, tip: &str) -> Result<(), SessionError> {
        let path = self.store.read_path(tip)?;
        let view = replay_records(&path)?;
        let ReplayedView {
            messages,
            message_record_ids,
            overlays,
            overlay_slots,
        } = view;
        self.last_record_id = Some(tip.to_owned());
        self.messages = messages;
        self.message_record_ids = message_record_ids;
        self.overlays = overlays;
        self.overlay_slots = overlay_slots;
        self.last_user_record_id = self
            .message_record_ids
            .iter()
            .zip(&self.messages)
            .rev()
            .find(|(_, message)| message.role == Role::User)
            .map(|(id, _)| id.clone());
        Ok(())
    }

    /// 从既有记录分叉（design D1/D3）：存储只加记录不改历史；内存面切到
    /// 分叉点所在分支，此后 append 逐条接在新分支上。
    pub fn fork_from(&mut self, record_id: &str) -> Result<(), SessionError> {
        // 校验分叉点存在且祖先链完整（不存在/环直接报错，不落盘）。
        self.store.read_path(record_id)?;
        self.activate_branch(record_id)
    }

    /// 显式标记活跃分支（append-only branch 记录；design D2）。
    pub fn mark_branch(&mut self) -> Result<(), SessionError> {
        let tip = self
            .last_record_id
            .clone()
            .ok_or(SessionError::EmptyField("tip"))?;
        let id = next_record_id();
        let record = SessionRecord::new(
            id.clone(),
            self.last_record_id.clone(),
            BRANCH_KIND.to_owned(),
            json!({"tip": tip}),
        );
        self.store.append(record)?;
        self.last_record_id = Some(id);
        Ok(())
    }

    /// 分叉默认点：活跃分支最后一条 user 消息的记录 ID。
    pub fn last_user_record_id(&self) -> Option<&str> {
        self.last_user_record_id.as_deref()
    }

    /// btw 旁路问答落盘（btw-side-channel design D2）：问/答两条 agent.btw
    /// 记录，parent 接当前活跃 tip；不产生 agent.message，消息面零变化。
    pub fn append_btw_exchange(
        &mut self,
        question: &str,
        answer: &str,
    ) -> Result<(), SessionError> {
        for (kind, text) in [("question", question), ("answer", answer)] {
            let id = next_record_id();
            let record = SessionRecord::new(
                id.clone(),
                self.last_record_id.clone(),
                BTW_KIND.to_owned(),
                json!({ kind: text }),
            );
            self.store.append(record)?;
            self.last_record_id = Some(id);
        }
        Ok(())
    }

    /// 文件序（树先序即追加序）的全部 btw 问答对；重建 bring-back 面（D3）。
    pub fn btw_exchanges(&self) -> Result<Vec<(String, String)>, SessionError> {
        let mut exchanges = Vec::new();
        let mut pending_question: Option<String> = None;
        for record in self.store.read_all()? {
            if record.kind != BTW_KIND {
                continue;
            }
            if let Some(question) = record.payload.get("question").and_then(Value::as_str) {
                pending_question = Some(question.to_owned());
            } else if let Some(answer) = record.payload.get("answer").and_then(Value::as_str)
                && let Some(question) = pending_question.take()
            {
                exchanges.push((question, answer.to_owned()));
            }
        }
        Ok(exchanges)
    }

    /// 活跃分支全部 user 消息的 (记录 ID, 单行预览) 列表（conversation-rewind D2）：
    /// 从内存面（activate_branch 已裁剪）过滤，预览截断 60 字符。
    pub fn user_branch_points(&self) -> Vec<(String, String)> {
        self.message_record_ids
            .iter()
            .zip(&self.messages)
            .filter(|(_, message)| message.role == Role::User)
            .map(|(id, message)| {
                let preview = message.content.replace('\n', " ");
                let mut cut = 60.min(preview.len());
                while !preview.is_char_boundary(cut) {
                    cut -= 1;
                }
                let mut preview = preview[..cut].to_owned();
                if cut < message.content.replace('\n', " ").len() {
                    preview.push('…');
                }
                (id.clone(), preview)
            })
            .collect()
    }

    /// 撤回最近一条 user 消息（message-retract-edit D1）：回溯到它的前一条
    /// user 处，返回被撤文本；原记录字节永存（Article 4）。
    /// 至少要有一条更早的 user 可回溯（<2 点拒绝，与 rewind 口径一致）。
    pub fn retract_last_user(&mut self) -> Result<String, SessionError> {
        let points = self.user_branch_points();
        if points.len() < 2 {
            return Err(SessionError::RecordNotFound(String::from(
                "no earlier user message",
            )));
        }
        let (latest_id, _) = points[points.len() - 1].clone();
        let latest_text = self
            .messages
            .iter()
            .zip(&self.message_record_ids)
            .rev()
            .find(|(_, id)| **id == latest_id)
            .map(|(message, _)| message.content.clone())
            .ok_or(SessionError::RecordNotFound(latest_id.clone()))?;
        self.rewind_to(&latest_id)?;
        Ok(latest_text)
    }

    /// 编辑最近一条 user 消息（message-retract-edit D2）：撤回 + 新 user 记录
    /// （原文永存于旧分支）；空白内容拒绝（不落盘）。
    pub fn edit_last_user(&mut self, new_content: String) -> Result<(), SessionError> {
        self.edit_last_user_input(dilu_core::UserInput::text(new_content))
    }

    pub fn edit_last_user_input(
        &mut self,
        input: dilu_core::UserInput,
    ) -> Result<(), SessionError> {
        if input.is_empty() {
            return Err(SessionError::EmptyField("content"));
        }
        if !input.attachments.is_empty() {
            validate_image_attachments(&input.attachments)
                .map_err(|_| SessionError::InvalidRecord { line: 0 })?;
        }
        self.retract_last_user()?;
        // append_message 面向 AgentLoop 返回 AgentError；此处统一映射回 SessionError。
        self.append_message(&Message {
            role: Role::User,
            content: input.text,
            attachments: input.attachments,
            tool_calls: Vec::new(),
            tool_call_id: None,
        })
        .map_err(|_| SessionError::StorePoisoned)?;
        // 第二次标记与 rewind_to 内部标记重复；保留是为与 fork_from+mark_branch
        // 的 uniform 风格一致（评审 Finding 4：冗余无害，重开语义已测）。
        self.mark_branch()
    }

    /// 回溯掉指定 user 消息及其后的内容（conversation-rewind D3）：切换点 =
    /// 它的前一条 user 消息；校验 user 记录 → 切分支视图 → 落 branch 标记。
    /// 原分支记录字节原样保留。
    pub fn rewind_to(&mut self, record_id: &str) -> Result<(), SessionError> {
        // 目标必须存在且是 user 消息记录（非 user / 不存在都不落盘）。
        let path = self.store.read_path(record_id)?;
        let target = path
            .last()
            .ok_or(SessionError::RecordNotFound(record_id.to_owned()))?;
        if target.kind != MESSAGE_KIND
            || target.payload.get("role").and_then(Value::as_str) != Some("user")
        {
            return Err(SessionError::InvalidRecord { line: 0 });
        }
        // record_id 是「要回退掉的最近 user 消息」：切到它的前一条 user 消息处
        // （单步回退，D1）——前一条不存在（< 2 个分支点）则无可回退。
        let points = self.user_branch_points();
        let position = points
            .iter()
            .position(|(id, _)| id == record_id)
            .ok_or(SessionError::RecordNotFound(record_id.to_owned()))?;
        if position == 0 {
            return Err(SessionError::RecordNotFound(record_id.to_owned()));
        }
        let previous_user = points[position - 1].0.clone();
        self.activate_branch(&previous_user)?;
        self.mark_branch()
    }

    /// 存储毒化探测（写失败后所有读写都报 StorePoisoned）。
    pub fn store_poisoned(&self) -> bool {
        self.store.read_all().is_err()
    }

    /// 全量记录快照（file-pair-rollback：锚点收集与测试用；只读不触字节）。
    pub fn snapshot_records(&self) -> &[SessionRecord] {
        self.store.read_all().unwrap_or(&[])
    }

    /// 附加任意 kind 记录（file-pair-rollback 锚点/回滚结局；接活跃 tip）。
    pub fn append_record(&mut self, record: SessionRecord) -> Result<(), SessionError> {
        self.store.append(record)?;
        // 锚点/回滚记录不进消息面；last_record_id 推进以保持链条连续。
        if let Some(tip) = self.store.read_all()?.last() {
            self.last_record_id = Some(tip.id.clone());
        }
        Ok(())
    }

    /// 当前活跃 tip 的记录 ID（附加记录的 parent；None = 空会话）。
    pub fn last_record_id_for_link(&self) -> Option<String> {
        self.last_record_id.clone()
    }

    /// 会话文件路径（导出派生文件写在其旁）。
    pub fn path(&self) -> &std::path::Path {
        self.store.path()
    }

    /// 活跃分支导出为可读文本（纯读派生物；design D4）。
    /// 视图与 load_messages 一致（原始消息视图），行首带记录 ID 作引用锚。
    pub fn export_text(&self) -> Result<String, SessionError> {
        let mut lines = Vec::new();
        for (index, message) in self.messages.iter().enumerate() {
            let record_id = &self.message_record_ids[index];
            let role = role_to_str(&message.role);
            let suffix = message
                .tool_call_id
                .as_deref()
                .map(|id| format!(" (tool_call_id: {id})"))
                .unwrap_or_default();
            let attachments = if message.attachments.is_empty() {
                String::new()
            } else {
                let summary = message
                    .attachments
                    .iter()
                    .enumerate()
                    .map(|(index, attachment)| {
                        format!(
                            "[image {}: {}, {} B]",
                            index + 1,
                            attachment.media_type,
                            attachment.data.len()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(" {summary}")
            };
            lines.push(format!(
                "[{record_id}] {role}: {}{suffix}{attachments}",
                message.content
            ));
        }
        Ok(lines.join("\n"))
    }
}

impl AgentJournal for SessionJournal {
    fn load_messages(&self) -> Result<Vec<Message>, AgentError> {
        Ok(self.messages.clone())
    }

    fn append_message(&mut self, message: &Message) -> Result<(), AgentError> {
        let id = next_record_id();
        let record = SessionRecord::new(
            id.clone(),
            self.last_record_id.clone(),
            MESSAGE_KIND.to_owned(),
            encode_message(message),
        );
        self.store.append(record).map_err(|_| AgentError::Session)?;
        if message.role == Role::User {
            self.last_user_record_id = Some(id.clone());
        }
        self.last_record_id = Some(id.clone());
        self.message_record_ids.push(id);
        self.messages.push(message.clone());
        Ok(())
    }

    fn load_context(&self) -> Result<ContextSnapshot, AgentError> {
        Ok(ContextSnapshot {
            message_ids: self.message_record_ids.clone(),
            messages: self.messages.clone(),
            overlays: self.overlays.clone(),
        })
    }

    fn append_summary_overlay(&mut self, overlay: &SummaryOverlay) -> Result<(), AgentError> {
        let mut candidate = self.overlays.clone();
        candidate.push(overlay.clone());
        apply_summary_overlays(&self.message_record_ids, &self.messages, &candidate)
            .map_err(|_| AgentError::Session)?;
        let id = next_record_id();
        let record = SessionRecord::new(
            id.clone(),
            self.last_record_id.clone(),
            SUMMARY_OVERLAY_KIND.to_owned(),
            overlay.to_payload(),
        );
        self.store.append(record).map_err(|_| AgentError::Session)?;
        self.last_record_id = Some(id);
        self.overlays.push(overlay.clone());
        self.overlay_slots.push(Some(self.overlays.len() - 1));
        Ok(())
    }

    fn remove_summary_overlay(&mut self, index: usize) -> Result<(), AgentError> {
        if index >= self.overlays.len() {
            return Err(AgentError::Session);
        }
        let mut candidate = self.overlays.clone();
        candidate.remove(index);
        apply_summary_overlays(&self.message_record_ids, &self.messages, &candidate)
            .map_err(|_| AgentError::Session)?;
        // 落盘序位 = 记录流中的第几个 overlay（slots 下标即记录序位）；带跳过
        // 占位时内存下标与记录序位错开，直写内存下标会让下次重放移错条目。
        // slots 的 Some 值集合恰为 0..overlays.len()，内存下标可反查记录序位。
        let record_position = self
            .overlay_slots
            .iter()
            .position(|slot| *slot == Some(index))
            .ok_or(AgentError::Session)?;
        let id = next_record_id();
        let record = SessionRecord::new(
            id.clone(),
            self.last_record_id.clone(),
            SUMMARY_OVERLAY_REMOVE_KIND.to_owned(),
            json!({"index": record_position}),
        );
        self.store.append(record).map_err(|_| AgentError::Session)?;
        self.last_record_id = Some(id);
        self.overlays.remove(index);
        self.overlay_slots.remove(record_position);
        for slot in self.overlay_slots.iter_mut() {
            if let Some(applied) = slot
                && *applied > index
            {
                *applied -= 1;
            }
        }
        Ok(())
    }
}

pub(crate) fn next_record_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = NEXT_RECORD_ID.fetch_add(1, Ordering::Relaxed);
    format!("agent-{}-{timestamp}-{sequence}", std::process::id())
}

/// journal 只暴露 Result 面，毒化以读探测（写失败后 load 即错）。
pub(crate) fn journal_poisoned(journal: &SessionJournal) -> bool {
    journal.store_poisoned()
}

/// Role → 字符串（C3 唯一实现点）：持久化编码、导出文本与摘要标注共用。
pub(crate) fn role_to_str(role: &Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

/// 字符串 → Role（C3 唯一实现点）：未知串返回 None，由调用方 fail closed。
pub(crate) fn role_from_str(text: &str) -> Option<Role> {
    match text {
        "system" => Some(Role::System),
        "user" => Some(Role::User),
        "assistant" => Some(Role::Assistant),
        "tool" => Some(Role::Tool),
        _ => None,
    }
}

/// 撤回/编辑/回溯后活跃点集差（file-pair-rollback D3）：被裁掉的 user 记录 ID。
/// `before` 必须取自同一 journal 在状态变更前的 `user_branch_points()`。
impl SessionJournal {
    pub(crate) fn dropped_user_ids(&self, before: &[String]) -> Vec<String> {
        let after: Vec<String> = self
            .user_branch_points()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        before
            .iter()
            .filter(|id| !after.contains(id))
            .cloned()
            .collect()
    }
}

fn encode_message(message: &Message) -> Value {
    let role = role_to_str(&message.role);
    json!({
        "role": role,
        "content": message.content,
        "tool_calls": message.tool_calls.iter().map(|call| json!({
            "id": call.id,
            "name": call.name,
            "arguments": call.arguments,
            "provider_metadata": call.provider_metadata,
        })).collect::<Vec<_>>(),
        "tool_call_id": message.tool_call_id,
        "attachments": message.attachments.iter().map(|attachment| json!({
            "media_type": attachment.media_type,
            "name": attachment.name,
            "data": base64_encode_image(&attachment.data),
        })).collect::<Vec<_>>(),
    })
}

/// 一次重放的内存视图产物（消息 + 记录 ID + overlay）。
/// `overlay_slots` 镜像写入侧的 overlay 列表占位：Some = 应用于视图的下标，
/// None = 跳过的不可应用 overlay（设计 D4）。remove 记录携带的是写入侧
/// 下标，跳过不得使后续 remove 的索引位移，故对账走 slots 而非 overlays。
#[derive(Default)]
struct ReplayedView {
    messages: Vec<Message>,
    message_record_ids: Vec<String>,
    overlays: Vec<SummaryOverlay>,
    overlay_slots: Vec<Option<usize>>,
}

/// 把记录序列重放为内存视图（open 全量重放与 activate_branch 祖先链重放共用）。
/// 只消费 message / summary_overlay / summary_overlay_remove 三种 kind，其余记录
/// 对视图不可见；错误行号按记录在传入切片中的序号 +1 计。
fn replay_records(records: &[SessionRecord]) -> Result<ReplayedView, SessionError> {
    let mut view = ReplayedView::default();
    for (index, record) in records.iter().enumerate() {
        let line = index + 1;
        if record.kind == MESSAGE_KIND {
            view.messages
                .push(decode_message(&record.payload).ok_or(SessionError::InvalidRecord { line })?);
            view.message_record_ids.push(record.id.clone());
        } else if record.kind == SUMMARY_OVERLAY_KIND {
            // 旧会话兼容（宪法 Article 4 / 设计 D4）：拆对 overlay 端点原样读取
            // （磁盘不动），吸附后仍无法应用的（如两个旧 overlay 共切同一轮且
            // 互不包含）跳过该记录并继续——会话可打开，视图退化但不悬空。
            // 现状里这类会话直接打不开（InvalidRecord），跳过是行为增强。
            let overlay = SummaryOverlay::from_payload(&record.payload)
                .map_err(|_| SessionError::InvalidRecord { line })?;
            let mut candidate = view.overlays.clone();
            candidate.push(overlay.clone());
            if apply_summary_overlays(&view.message_record_ids, &view.messages, &candidate).is_ok()
            {
                view.overlays.push(overlay);
                view.overlay_slots.push(Some(view.overlays.len() - 1));
            } else {
                view.overlay_slots.push(None);
            }
        } else if record.kind == SUMMARY_OVERLAY_REMOVE_KIND {
            let remove_index = record
                .payload
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .filter(|index| *index < view.overlay_slots.len())
                .ok_or(SessionError::InvalidRecord { line })?;
            if let Some(applied_index) = view.overlay_slots[remove_index] {
                // 移除已应用 overlay：剩余集合必须仍可应用（写入侧已校验，只有
                // 手改文件能到这），保持 fail closed；随后压缩 slots 里的映射。
                let mut candidate = view.overlays.clone();
                candidate.remove(applied_index);
                apply_summary_overlays(&view.message_record_ids, &view.messages, &candidate)
                    .map_err(|_| SessionError::InvalidRecord { line })?;
                view.overlays.remove(applied_index);
                for slot in view.overlay_slots.iter_mut().skip(remove_index + 1) {
                    if let Some(applied) = slot
                        && *applied > applied_index
                    {
                        *applied -= 1;
                    }
                }
            }
            // 移除回放时已跳过的 overlay（slot None）：视图面不动，只销占位。
            view.overlay_slots.remove(remove_index);
        }
    }
    Ok(view)
}

fn decode_message(payload: &Value) -> Option<Message> {
    let role = role_from_str(payload.get("role")?.as_str()?)?;
    let content = payload.get("content")?.as_str()?.to_owned();
    let tool_calls = payload
        .get("tool_calls")?
        .as_array()?
        .iter()
        .map(|call| {
            Some(ToolCall {
                id: call.get("id")?.as_str()?.to_owned(),
                name: call.get("name")?.as_str()?.to_owned(),
                arguments: call.get("arguments")?.clone(),
                // 旧记录无此字段，JSON null 也视为无元数据。
                provider_metadata: match call.get("provider_metadata") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.clone()),
                },
            })
        })
        .collect::<Option<Vec<_>>>()?;
    let tool_call_id = match payload.get("tool_call_id") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_str()?.to_owned()),
    };
    let attachments = match payload.get("attachments") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                let media_type = item.get("media_type")?.as_str()?.to_owned();
                let name = match item.get("name") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(value.as_str()?.to_owned()),
                };
                let data = item.get("data")?.as_str()?;
                let bytes = base64_decode_image(data).ok()?;
                Some(ImageAttachment::from_bytes(media_type, name, bytes))
            })
            .collect::<Option<Vec<_>>>()?,
        Some(_) => return None,
    };
    validate_image_attachments(&attachments).ok()?;
    Some(Message {
        role,
        content,
        attachments,
        tool_calls,
        tool_call_id,
    })
}
