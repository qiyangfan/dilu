//! 文件成对回滚引擎（file-pair-rollback）：确认问答、逐文件回滚动作、
//! 快照落盘与回收站复用；回滚授权只放行已批准的回合，守卫链不变。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cap_std::fs::{Dir, OpenOptions as CapOpenOptions};

use dilu_core::tools::{
    AuthorizationDecision, DeleteFileTool, PermissionTier, RestoreFileTool, ToolAction,
    ToolAuthorizer, ToolContext, ToolError,
};
use dilu_session::SessionRecord;
use serde_json::{Value, json};

use crate::approval_gate::ApprovalGate;
use crate::session_journal::{SessionJournal, next_record_id};

/// 文件锚点快照单文件字节上限：超过即不落快照（回滚按快照缺失如实上报）。
pub(crate) const FILE_TOUCH_SNAPSHOT_LIMIT: u64 = 1024 * 1024;

/// 文件锚点（file-pair-rollback D2）：回合触达清单 + git sha，回滚决策依据。
pub(crate) const FILE_ANCHOR_KIND: &str = "agent.file_anchor";
/// 回滚结局（file-pair-rollback D3）：逐文件结果，append-only。
pub(crate) const FILE_ROLLBACK_KIND: &str = "agent.file_rollback";

/// 回溯/撤回/编辑成功后的成对回滚入口（file-pair-rollback D3）。
/// 追加到既有动作文案之后，不动成败信号；journal 写失败只标毒化位。
pub(crate) fn pair_rollback_notice(
    journal: &mut SessionJournal,
    workspace: &std::path::Path,
    approval: Option<&ApprovalGate>,
    audit: Option<&std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
    dropped_user_ids: &[String],
    session_error: &mut bool,
) -> Option<String> {
    if dropped_user_ids.is_empty() {
        return None;
    }
    // 被回退回合的锚点（按锚点记录 payload.user 匹配）。
    let anchors: Vec<(String, Value)> = journal
        .snapshot_records()
        .iter()
        .filter(|record| record.kind == FILE_ANCHOR_KIND)
        .filter_map(|record| {
            let user = record.payload.get("user").and_then(Value::as_str)?;
            dropped_user_ids
                .iter()
                .any(|dropped| dropped == user)
                .then(|| (record.id.clone(), record.payload.clone()))
        })
        .collect();
    if anchors.is_empty() {
        return None; // 无文件触达：与旧行为一致，不额外上屏。
    }

    // 确认问答（D4）：无门/拒绝/超时 = 文件不动（fail closed）。
    let summary = rollback_confirm_text(&anchors);
    let approved = match approval {
        Some(gate) => {
            let request = dilu_core::approval::PromptRequest {
                action_kind: "file_rollback".to_owned(),
                target_digest: None,
                summary: summary.clone(),
                rationale: None,
            };
            matches!(
                dilu_core::approval::ApprovalGateway::prompt(gate, request),
                dilu_core::approval::PromptOutcome::Approved
            )
        }
        None => false,
    };
    let mut files: Vec<Value> = Vec::new();
    if approved {
        for (anchor_id, payload) in anchors.iter().rev() {
            let user = payload
                .get("user")
                .and_then(Value::as_str)
                .unwrap_or_default();
            for touch in payload
                .get("touches")
                .and_then(Value::as_array)
                .unwrap_or(&Vec::new())
                .iter()
                .rev()
            {
                files.push(rollback_one_touch(workspace, touch, user, anchor_id, audit));
            }
        }
    }
    // 结局记录（append-only）：成败都记，账面与事实一致。
    let payload = json!({
        "for": anchors.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
        "approved": approved,
        "files": files,
    });
    let record = SessionRecord::new(
        next_record_id(),
        journal.last_record_id_for_link(),
        FILE_ROLLBACK_KIND.to_owned(),
        payload,
    );
    if journal.append_record(record).is_err() {
        *session_error = true;
    }
    Some(rollback_notice_text(approved, &summary, &files))
}

/// 确认文案：逐文件清单 + 动作（审批通道展示面）。
fn rollback_confirm_text(anchors: &[(String, Value)]) -> String {
    let mut lines = vec!["Roll back workspace files for the rewound turns?".to_owned()];
    for (_, payload) in anchors.iter().rev() {
        for touch in payload
            .get("touches")
            .and_then(Value::as_array)
            .unwrap_or(&Vec::new())
            .iter()
            .rev()
        {
            let action = touch.get("action").and_then(Value::as_str).unwrap_or("?");
            let path = touch.get("path").and_then(Value::as_str).unwrap_or("?");
            let plan = match action {
                "write" => "restore previous content",
                "edit" => "restore previous content",
                "delete" => "restore from recycle bin",
                "restore" => "move back to recycle bin",
                _ => "inspect",
            };
            lines.push(format!("- {path}: {action} -> {plan}"));
        }
    }
    lines.join("\n")
}

/// 单文件回滚动作（逐文件独立，失败不牵连其他文件，绝不反向重试）。
pub(crate) fn rollback_one_touch(
    workspace_path: &std::path::Path,
    touch: &Value,
    user: &str,
    anchor_id: &str,
    audit: Option<&std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
) -> Value {
    let action = touch.get("action").and_then(Value::as_str).unwrap_or("");
    let raw_path = touch.get("path").and_then(Value::as_str).unwrap_or("");
    let snap = touch.get("snap").and_then(Value::as_bool).unwrap_or(false);
    let oversize = touch
        .get("oversize")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    // 缺失字段来自旧锚点时不能推断为新文件，避免回滚误删。
    let existed = touch.get("existed").and_then(Value::as_bool);
    let recycle_entry = touch
        .get("recycle_entry")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let path = safe_rollback_path(raw_path);
    let outcome = match (path, action, snap, recycle_entry.as_deref()) {
        (Err(reason), _, _, _) => Err(reason),
        (Ok(path), "write" | "edit", true, _) => {
            let workspace = Dir::open_ambient_dir(workspace_path, cap_std::ambient_authority())
                .map_err(|_| "workspace unavailable".to_owned());
            workspace.and_then(|workspace| {
                let snapshot = if touch.get("snapshot_index").is_some() {
                    safe_record_component(anchor_id)?;
                    let index = touch
                        .get("snapshot_index")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| "invalid snapshot index".to_owned())?;
                    PathBuf::from(".dilu/rollback")
                        .join(anchor_id)
                        .join(format!("touch-{index}.bin"))
                } else {
                    safe_record_component(user)?;
                    PathBuf::from(".dilu/rollback").join(user).join(&path)
                };
                let file = workspace
                    .open(&snapshot)
                    .map_err(|_| "snapshot missing".to_owned())?;
                let mut bytes = Vec::new();
                use std::io::Read as _;
                file.take(FILE_TOUCH_SNAPSHOT_LIMIT + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| "snapshot unreadable".to_owned())?;
                if bytes.len() as u64 > FILE_TOUCH_SNAPSHOT_LIMIT {
                    return Err("snapshot exceeds limit".to_owned());
                }
                write_via_rename(&workspace, &path, &bytes)
            })
        }
        // 覆写但快照缺（existed = true）：旧内容已不可得，不动文件、如实上报。
        (Ok(_), "write", false, _) if existed != Some(false) || oversize => {
            Err("snapshot unavailable; skipped".to_owned())
        }
        // 真新建（write 无快照、原文件不存在）：删除进回收站。
        (Ok(path), "write", false, _) => {
            let path = path
                .to_str()
                .ok_or_else(|| "invalid target path".to_owned());
            path.and_then(|path| delete_into_trash(workspace_path, audit, path))
        }
        // 超限或快照缺失：跳过并如实上报（design D3）。
        (Ok(_), _, false, _) if oversize => Err("oversize; skipped".to_owned()),
        // 删除：从回收站恢复（条目 id 复用）。
        (Ok(_), "delete", _, Some(entry)) => restore_from_trash(workspace_path, audit, entry),
        (Ok(_), "delete", _, None) => Err("no recycle entry".to_owned()),
        // 恢复动作的逆：再删一次进回收站。
        (Ok(path), "restore", _, _) => {
            let path = path
                .to_str()
                .ok_or_else(|| "invalid target path".to_owned());
            path.and_then(|path| delete_into_trash(workspace_path, audit, path))
        }
        _ => Err("unsupported touch".to_owned()),
    };
    json!({
        "path": raw_path,
        "outcome": match &outcome {
            Ok(()) => json!("ok"),
            Err(reason) => json!({"failed": reason}),
        },
    })
}

/// 结局文案：批准带逐文件结果；拒绝明说文件未回滚（design D3）。
fn rollback_notice_text(approved: bool, summary: &str, files: &[Value]) -> String {
    if !approved {
        return format!("{summary}\nFiles were not rolled back.");
    }
    let mut lines = vec!["Rolled back workspace files:".to_owned()];
    for file in files {
        let path = file.get("path").and_then(Value::as_str).unwrap_or("?");
        match file.get("outcome") {
            Some(Value::String(status)) if status == "ok" => {
                lines.push(format!("- {path}: ok"));
            }
            other => {
                let reason = other
                    .and_then(|value| value.get("failed"))
                    .and_then(Value::as_str)
                    .unwrap_or("failed");
                lines.push(format!("- {path}: {reason}"));
            }
        }
    }
    lines.join("\n")
}

/// 锚点落盘（file-pair-rollback D2）：触达非空时追加 agent.file_anchor。
/// 每次 prior 单独写入 `.dilu/rollback/<anchor ID>/touch-<index>.bin`；
/// 写入失败只标 snap=false，不阻断回合。
pub(crate) fn persist_file_anchor(
    session_error: &mut bool,
    journal: &mut SessionJournal,
    touches: &Mutex<Vec<dilu_core::tools::FileTouch>>,
    git_anchor: Option<String>,
    workspace: &std::path::Path,
    _audit: Option<&std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
) {
    let rows = match touches.lock() {
        Ok(rows) if !rows.is_empty() => rows.clone(),
        _ => return,
    };
    let user = journal
        .last_user_record_id()
        .map(str::to_owned)
        .unwrap_or_default();
    let id = next_record_id();
    let workspace_dir = Dir::open_ambient_dir(workspace, cap_std::ambient_authority()).ok();
    let snapshot_dir = if rows.iter().any(|touch| touch.prior.is_some()) {
        workspace_dir
            .as_ref()
            .and_then(|workspace| ensure_snapshot_directory(workspace, &id).ok())
    } else {
        None
    };
    let mut touch_payloads = Vec::with_capacity(rows.len());
    for (index, touch) in rows.iter().enumerate() {
        let mut snap = false;
        if let (Some(bytes), Some(workspace), Some(snapshot_dir)) =
            (&touch.prior, workspace_dir.as_ref(), snapshot_dir.as_ref())
        {
            let snapshot = snapshot_dir.join(format!("touch-{index}.bin"));
            snap = write_snapshot(workspace, &snapshot, bytes).is_ok();
        }
        touch_payloads.push(json!({
            "action": touch.action,
            "path": touch.path.to_string_lossy(),
            "oversize": touch.oversize,
            "recycle_entry": touch.recycle_entry,
            "snap": snap,
            "existed": touch.existed,
            "snapshot_index": index,
        }));
    }
    let payload = json!({
        "user": user,
        "git": git_anchor,
        "touches": touch_payloads,
    });
    let record = SessionRecord::new(
        id,
        journal.last_record_id_for_link(),
        FILE_ANCHOR_KIND.to_owned(),
        payload,
    );
    if journal.append_record(record).is_err() {
        *session_error = true;
    }
}
/// 回滚授权器（file-pair-rollback D3）：用户已在确认问答中批准，工具级
/// 守卫链（.dilu 自保护、symlink/目录拒删、恢复不覆盖）仍然全部生效，
/// 只是不再二次走档位/审批。集中一处，不外泄。
struct RollbackAuthorizer;

impl ToolAuthorizer for RollbackAuthorizer {
    fn authorize(&self, _action: &ToolAction) -> AuthorizationDecision {
        AuthorizationDecision::Allowed
    }
    fn tier(&self) -> PermissionTier {
        PermissionTier::CommandExecution
    }
}

/// 回滚工具执行缝：复用 DeleteFile/RestoreFile 的守卫链语义（design D3），
/// 直接内部执行 rename；守卫拒 = 该文件回滚失败并如实上报。
fn rollback_tool_context(
    workspace: &std::path::Path,
    audit: Option<&std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
) -> Result<ToolContext, ToolError> {
    // 审计订阅者在场时挂最小总线：回滚动作的 authorization_decision 照常进
    // 审计账面（P2-1），不额外接 hooks/trace。
    let bus = audit.map(|audit| {
        let mut bus = dilu_core::events::EventBus::new();
        bus.subscribe(Box::new(std::sync::Arc::clone(audit)));
        std::sync::Arc::new(bus)
    });
    ToolContext::build(
        workspace,
        Arc::new(RollbackAuthorizer) as Arc<dyn ToolAuthorizer>,
    )
    .with_event_bus_opt(bus)
    .finish()
}

/// 新建文件回滚 = 删除进回收站（复用 DeleteFileTool，同守卫链）。
fn delete_into_trash(
    workspace: &std::path::Path,
    audit: Option<&std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
    path: &str,
) -> Result<(), String> {
    let context =
        rollback_tool_context(workspace, audit).map_err(|_| "workspace unavailable".to_owned())?;
    dilu_core::tools::Tool::execute(&DeleteFileTool, &json!({ "path": path }), &context)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// 删除回滚 = 从回收站恢复（复用 RestoreFileTool；目标被占 = 如实报项）。
fn restore_from_trash(
    workspace: &std::path::Path,
    audit: Option<&std::sync::Arc<dilu_core::audit::AuditSubscriber>>,
    entry: &str,
) -> Result<(), String> {
    let context =
        rollback_tool_context(workspace, audit).map_err(|_| "workspace unavailable".to_owned())?;
    dilu_core::tools::Tool::execute(&RestoreFileTool, &json!({ "entry": entry }), &context)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Snapshot and target paths must stay relative and contain no parent traversal.
fn safe_rollback_path(raw: &str) -> Result<PathBuf, String> {
    let path = Path::new(raw);
    let mut safe = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => safe.push(part),
            std::path::Component::CurDir => {}
            _ => return Err("path is outside workspace".to_owned()),
        }
    }
    if safe.as_os_str().is_empty() {
        return Err("path is outside workspace".to_owned());
    }
    Ok(safe)
}

fn safe_record_component(value: &str) -> Result<(), String> {
    let mut components = Path::new(value).components();
    if matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
    {
        Ok(())
    } else {
        Err("invalid snapshot record id".to_owned())
    }
}

fn ensure_snapshot_directory(workspace: &Dir, anchor_id: &str) -> io::Result<PathBuf> {
    safe_record_component(anchor_id)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid snapshot record id"))?;
    ensure_snapshot_dir(workspace, Path::new(".dilu"), false)?;
    ensure_snapshot_dir(workspace, Path::new(".dilu/rollback"), true)?;
    let path = PathBuf::from(".dilu/rollback").join(anchor_id);
    ensure_snapshot_dir(workspace, &path, true)?;
    Ok(path)
}

fn ensure_snapshot_dir(workspace: &Dir, path: &Path, private: bool) -> io::Result<()> {
    match workspace.symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "snapshot path is not a regular directory",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match workspace.create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            let metadata = workspace.symlink_metadata(path)?;
            if !metadata.is_dir() || metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "snapshot path is not a regular directory",
                ));
            }
        }
        Err(error) => return Err(error),
    }
    if private {
        #[cfg(unix)]
        {
            use std::fs as std_fs;
            use std::os::unix::fs::PermissionsExt;
            workspace.set_permissions(
                path,
                cap_std::fs::Permissions::from_std(std_fs::Permissions::from_mode(0o700)),
            )?;
        }
    }
    Ok(())
}

fn write_snapshot(workspace: &Dir, path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent_path = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "snapshot has no parent"))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "snapshot has no name"))?;
    let parent = workspace.open_dir(parent_path)?;
    let mut options = CapOpenOptions::new();
    options.write(true).create_new(true);
    let mut file = parent.open_with(file_name, &options)?;
    let result = (|| {
        #[cfg(unix)]
        {
            use std::fs as std_fs;
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(cap_std::fs::Permissions::from_std(
                std_fs::Permissions::from_mode(0o600),
            ))?;
        }
        use std::io::Write as _;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    if result.is_err() {
        let _ = parent.remove_file(file_name);
    }
    result
}

/// Snapshot bytes are restored through an exclusive same-directory temporary file.
fn write_via_rename(workspace: &Dir, target: &Path, bytes: &[u8]) -> Result<(), String> {
    let target = safe_rollback_path(&target.to_string_lossy())?;
    let file_name = target
        .file_name()
        .ok_or_else(|| "no target name".to_owned())?;
    let parent_path = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = workspace
        .open_dir(parent_path)
        .map_err(|error| error.to_string())?;
    let existing = match parent.symlink_metadata(file_name) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err("target is not a regular file".to_owned());
        }
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let mut temporary = None;
    for _ in 0..16 {
        let name = format!(
            ".dilu-rollback-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        );
        let mut options = CapOpenOptions::new();
        options.write(true).create_new(true);
        match parent.open_with(&name, &options) {
            Ok(file) => {
                temporary = Some((name, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    let (temporary_name, mut file) =
        temporary.ok_or_else(|| "temporary file collision".to_owned())?;
    let write_result = (|| {
        if let Some(metadata) = existing {
            file.set_permissions(metadata.permissions())?;
        }
        use std::io::Write as _;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(error) = write_result {
        let _ = parent.remove_file(&temporary_name);
        return Err(error.to_string());
    }
    if let Err(error) = parent.rename(&temporary_name, &parent, file_name) {
        let _ = parent.remove_file(&temporary_name);
        return Err(error.to_string());
    }
    Ok(())
}
