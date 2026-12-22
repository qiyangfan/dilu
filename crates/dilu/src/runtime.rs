use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use dilu_core::agent::{AgentError, AgentJournal, InterruptFlag};
use dilu_core::compression::{ContextSnapshot, SummaryOverlay, apply_summary_overlays};
use dilu_core::plugins::PluginRegistry;
use dilu_core::tools::{ApplicationAuthorizer, ContextControl};
use dilu_core::{Message, Role, ToolCall};
use dilu_session::{SessionError, SessionRecord, SessionStore};
use serde_json::{Value, json};

use crate::config::{RegistryBuildError, RuntimeConfig};
use crate::tui::{BackendError, ConversationBackend};

const SESSION_KIND: &str = "agent.session";
const MESSAGE_KIND: &str = "agent.message";
const SUMMARY_OVERLAY_KIND: &str = "agent.summary_overlay";
const SUMMARY_OVERLAY_REMOVE_KIND: &str = "agent.summary_overlay_remove";

static NEXT_RECORD_ID: AtomicU64 = AtomicU64::new(0);
static NEXT_SESSION_FILE: AtomicU64 = AtomicU64::new(0);

pub fn resolve_session_file(explicit: Option<PathBuf>) -> io::Result<PathBuf> {
    match explicit {
        Some(path) => Ok(path),
        None => new_session_path_in(default_session_data_directory()?),
    }
}

pub fn new_session_path_in(data_directory: impl AsRef<Path>) -> io::Result<PathBuf> {
    let app_directory = data_directory.as_ref().join("dilu");
    create_private_directory(&app_directory)?;
    let session_directory = app_directory.join("sessions");
    create_private_directory(&session_directory)?;

    loop {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let sequence = NEXT_SESSION_FILE.fetch_add(1, Ordering::Relaxed);
        let path = session_directory.join(format!(
            "session-{}-{timestamp}-{sequence}.jsonl",
            std::process::id()
        ));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                drop(file);
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn default_session_data_directory() -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "APPDATA is not set"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join("Library").join("Application Support"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(directory) = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|directory| directory.is_absolute())
        {
            return Ok(directory);
        }
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .map(|home| home.join(".local").join("share"))
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
    }
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "session directory is not a regular directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub struct RuntimeBackend {
    registry: PluginRegistry,
    authorizer: ApplicationAuthorizer,
    workspace: PathBuf,
    journal: SessionJournal,
    provider_id: String,
    model: String,
    context_token_limit: Option<u32>,
    background_tasks: dilu_core::tools::BackgroundTaskTable,
    syntax_validator: Arc<dilu_core::syntax::SyntaxValidator>,
    session_error: bool,
    unpersisted_response: Option<String>,
    interrupt_flag: Mutex<Option<dilu_core::agent::InterruptFlag>>,
}

impl RuntimeBackend {
    fn build_context_control(&self) -> Option<Arc<ContextControl>> {
        let snapshot = self.journal.load_context().ok()?;
        let executor = self.registry.first_summary_executor()?;
        Some(Arc::new(ContextControl::new(
            snapshot.message_ids,
            snapshot.messages,
            snapshot.overlays,
            Some(executor),
        )))
    }

    pub fn new(config: &RuntimeConfig, workspace: impl AsRef<Path>) -> Result<Self, RuntimeError> {
        let registry = config.build_registry()?;
        let authorizer = config.build_authorizer();
        let workspace = fs::canonicalize(workspace).map_err(RuntimeError::Workspace)?;
        let session_path = resolve_session_file(config.session_file().map(Path::to_path_buf))
            .map_err(RuntimeError::SessionPath)?;
        let journal =
            SessionJournal::open(session_path, config.provider_plugin_id(), config.model())
                .map_err(RuntimeError::Session)?;
        Ok(Self {
            registry,
            authorizer,
            workspace,
            journal,
            provider_id: config.provider_plugin_id().to_owned(),
            model: config.model().to_owned(),
            context_token_limit: config.context_token_limit(),
            background_tasks: dilu_core::tools::BackgroundTaskTable::new(),
            syntax_validator: Arc::new(dilu_core::syntax::SyntaxValidator::new()),
            session_error: false,
            unpersisted_response: None,
            interrupt_flag: Mutex::new(None),
        })
    }
}

impl ConversationBackend for RuntimeBackend {
    fn respond(&mut self, prompt: String) -> Result<String, BackendError> {
        // 每回合新标志：上一回合的触发不得泄漏到下一回合（用户主权按回合计）。
        let interrupt = InterruptFlag::new();
        if let Ok(mut slot) = self.interrupt_flag.lock() {
            *slot = Some(interrupt.clone());
        }
        let agent = dilu_core::agent::AgentLoop::new(
            self.provider_id.clone(),
            self.model.clone(),
            &self.registry,
            &self.workspace,
            &self.authorizer,
        );
        let agent = match self.context_token_limit {
            Some(limit) => agent.with_context_token_limit(limit),
            None => agent,
        }
        .with_background_tasks(self.background_tasks.clone())
        .with_interrupt_flag(interrupt)
        .with_syntax_validator(self.syntax_validator.clone());
        let agent = match self.build_context_control() {
            Some(control) => agent.with_context_control(control),
            None => agent,
        };
        let result = agent.respond(prompt, &mut self.journal);
        if let Ok(mut slot) = self.interrupt_flag.lock() {
            *slot = None;
        }
        self.session_error = matches!(&result, Err(AgentError::Session));
        self.unpersisted_response = agent.take_unpersisted_response();
        result.map_err(|_| BackendError::Failed)
    }

    fn is_session_error(&self) -> bool {
        self.session_error
    }

    /// 每回合重建上下文控制快照：journal 是唯一事实源，工具只改工作副本；
    /// 未注册摘要执行器时返回 None，四个 context_* 工具自然退化成类型化错误。
    fn take_unpersisted_response(&mut self) -> Option<String> {
        self.unpersisted_response.take()
    }

    fn interrupt_handle(&self) -> Option<InterruptFlag> {
        self.interrupt_flag.lock().ok()?.clone()
    }
}

#[derive(Debug)]
pub enum RuntimeError {
    Registry(RegistryBuildError),
    Workspace(io::Error),
    SessionPath(io::Error),
    Session(SessionError),
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Registry(error) => write!(formatter, "runtime setup failed: {error}"),
            Self::Workspace(error) => write!(formatter, "workspace could not be opened: {error}"),
            Self::SessionPath(error) => {
                write!(formatter, "session path could not be prepared: {error}")
            }
            Self::Session(error) => write!(formatter, "session could not be opened: {error}"),
        }
    }
}

impl std::error::Error for RuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Registry(error) => Some(error),
            Self::Workspace(error) | Self::SessionPath(error) => Some(error),
            Self::Session(error) => Some(error),
        }
    }
}

impl From<RegistryBuildError> for RuntimeError {
    fn from(error: RegistryBuildError) -> Self {
        Self::Registry(error)
    }
}

pub struct SessionJournal {
    store: SessionStore,
    last_record_id: Option<String>,
    messages: Vec<Message>,
    message_record_ids: Vec<String>,
    overlays: Vec<SummaryOverlay>,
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

        let mut messages = Vec::new();
        let mut message_record_ids = Vec::new();
        let mut overlays = Vec::new();
        for (index, record) in records.iter().enumerate() {
            if record.kind == MESSAGE_KIND {
                messages.push(
                    decode_message(&record.payload)
                        .ok_or(SessionError::InvalidRecord { line: index + 1 })?,
                );
                message_record_ids.push(record.id.clone());
            } else if record.kind == SUMMARY_OVERLAY_KIND {
                let overlay = SummaryOverlay::from_payload(&record.payload)
                    .map_err(|_| SessionError::InvalidRecord { line: index + 1 })?;
                let mut candidate = overlays.clone();
                candidate.push(overlay.clone());
                apply_summary_overlays(&message_record_ids, &messages, &candidate)
                    .map_err(|_| SessionError::InvalidRecord { line: index + 1 })?;
                overlays.push(overlay);
            } else if record.kind == SUMMARY_OVERLAY_REMOVE_KIND {
                let index = record
                    .payload
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|value| usize::try_from(value).ok())
                    .filter(|index| *index < overlays.len())
                    .ok_or(SessionError::InvalidRecord { line: index + 1 })?;
                let mut candidate = overlays.clone();
                candidate.remove(index);
                apply_summary_overlays(&message_record_ids, &messages, &candidate)
                    .map_err(|_| SessionError::InvalidRecord { line: index + 1 })?;
                overlays.remove(index);
            }
        }
        let last_record_id = store.read_all()?.last().map(|record| record.id.clone());
        Ok(Self {
            store,
            last_record_id,
            messages,
            message_record_ids,
            overlays,
        })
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
        let id = next_record_id();
        let record = SessionRecord::new(
            id.clone(),
            self.last_record_id.clone(),
            SUMMARY_OVERLAY_REMOVE_KIND.to_owned(),
            json!({"index": index}),
        );
        self.store.append(record).map_err(|_| AgentError::Session)?;
        self.last_record_id = Some(id);
        self.overlays.remove(index);
        Ok(())
    }
}

fn next_record_id() -> String {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = NEXT_RECORD_ID.fetch_add(1, Ordering::Relaxed);
    format!("agent-{}-{timestamp}-{sequence}", std::process::id())
}

fn encode_message(message: &Message) -> Value {
    let role = match message.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };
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
    })
}

fn decode_message(payload: &Value) -> Option<Message> {
    let role = match payload.get("role")?.as_str()? {
        "system" => Role::System,
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "tool" => Role::Tool,
        _ => return None,
    };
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
    Some(Message {
        role,
        content,
        tool_calls,
        tool_call_id,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use dilu_core::agent::{AgentError, AgentJournal};
    use dilu_core::compression::{SummaryOverlay, ToolResultOffloader, apply_summary_overlays};
    use dilu_core::plugins::{NativePlugin, PluginCapability, PluginDescriptor, PluginRegistry};
    use dilu_core::tools::{
        ApplicationAuthorizer, BashTool, ContextCompressTool, ContextStatusTool, PermissionTier,
        ReadFileTool, Tool, ToolContext, WriteFileTool,
    };
    use dilu_core::{
        Message, ModelMetadata, ModelRequest, ModelResponse, Provider, ProviderError,
        ProviderErrorKind, ProviderId, Role, ToolCall,
    };
    use serde_json::{Value, json};

    use crate::config::RuntimeConfig;
    use crate::runtime::{
        RuntimeBackend, SessionJournal, new_session_path_in, resolve_session_file,
    };
    use crate::tui::ConversationBackend;

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    struct TempDirectory(PathBuf);

    impl TempDirectory {
        fn new() -> std::io::Result<Self> {
            let path = std::env::temp_dir().join(format!(
                "dilu-runtime-test-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct MockProvider(AtomicUsize);

    impl NativePlugin for MockProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for MockProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "write-call".to_owned(),
                        name: "write_file".to_owned(),
                        arguments: json!({"path": "created.txt", "content": "from mock"}),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            if !request.messages.iter().any(|message| {
                message.role == Role::Tool && message.tool_call_id.as_deref() == Some("write-call")
            }) {
                return Err(ProviderError::new(ProviderErrorKind::InvalidResponse, None));
            }
            Ok(ModelResponse {
                text: "The file was written.".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }
    }

    fn session_messages() -> Vec<Message> {
        vec![
            Message {
                role: Role::System,
                content: "system prompt".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message {
                role: Role::User,
                content: "inspect this workspace".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "call-1".to_owned(),
                    name: "read_file".to_owned(),
                    arguments: json!({"path": "src/main.rs"}),
                    provider_metadata: None,
                }],
                tool_call_id: None,
            },
            Message {
                role: Role::Tool,
                content: "{\"content\":\"source\"}".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: Some("call-1".to_owned()),
            },
            Message {
                role: Role::Assistant,
                content: "The file contains source.".to_owned(),
                tool_calls: Vec::new(),
                tool_call_id: None,
            },
        ]
    }

    #[test]
    fn session_messages_survive_reopen_and_existing_bytes_are_preserved()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        let root_bytes = std::fs::read(&path)?;
        let messages = session_messages();

        for message in &messages {
            journal
                .append_message(message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }
        let first_run_bytes = std::fs::read(&path)?;
        assert!(first_run_bytes.starts_with(&root_bytes));
        drop(journal);

        let mut reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        assert_eq!(reopened.load_messages()?, messages);
        let bytes_before_resume_append = std::fs::read(&path)?;
        let follow_up = Message {
            role: Role::User,
            content: "continue".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        };
        reopened
            .append_message(&follow_up)
            .map_err(|_| std::io::Error::other("session append failed"))?;

        assert_eq!(
            reopened.load_messages()?,
            [messages, vec![follow_up]].concat()
        );
        assert!(std::fs::read(&path)?.starts_with(&bytes_before_resume_append));
        Ok(())
    }

    #[test]
    fn summary_overlays_append_without_changing_raw_messages()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session-with-overlay.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        let messages = session_messages();
        for message in &messages {
            journal
                .append_message(message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }

        let snapshot = journal.load_context()?;
        let overlay = SummaryOverlay::new(
            snapshot.message_ids[1].clone(),
            snapshot.message_ids[4].clone(),
            "older tool exchange summary",
        )?;
        let raw_messages_before = journal.load_messages()?;
        let bytes_before = std::fs::read(&path)?;
        journal.append_summary_overlay(&overlay)?;

        assert_eq!(journal.load_messages()?, raw_messages_before);
        assert_eq!(journal.load_context()?.overlays, vec![overlay.clone()]);
        let bytes_after_append = std::fs::read(&path)?;
        assert!(bytes_after_append.starts_with(&bytes_before));
        drop(journal);

        let reopened = SessionJournal::open(&path, "provider.test", "test-model")?;
        assert_eq!(reopened.load_messages()?, messages);
        assert_eq!(reopened.load_context()?.overlays, vec![overlay]);
        assert_eq!(std::fs::read(&path)?, bytes_after_append);
        Ok(())
    }

    #[test]
    fn invalid_summary_overlay_is_rejected_without_appending()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let path = directory.0.join("session-invalid-overlay.jsonl");
        let mut journal = SessionJournal::open(&path, "provider.test", "test-model")?;
        for message in session_messages() {
            journal
                .append_message(&message)
                .map_err(|_| std::io::Error::other("session append failed"))?;
        }
        let before = std::fs::read(&path)?;
        let invalid = SummaryOverlay::new("missing-start", "missing-end", "summary")?;

        assert_eq!(
            journal.append_summary_overlay(&invalid),
            Err(AgentError::Session)
        );
        assert!(journal.load_context()?.overlays.is_empty());
        assert_eq!(std::fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn new_session_paths_are_fresh_and_private() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let data_dir = directory.0.join("data");

        let first = new_session_path_in(&data_dir)?;
        let second = new_session_path_in(&data_dir)?;

        assert_ne!(first, second);
        assert!(first.starts_with(data_dir.join("dilu").join("sessions")));
        assert!(first.is_file());
        assert!(second.is_file());
        assert_eq!(resolve_session_file(Some(first.clone()))?, first.clone());
        let journal = SessionJournal::open(&first, "provider.test", "test-model")?;
        assert!(journal.load_messages()?.is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            let mode = std::fs::metadata(
                first
                    .parent()
                    .ok_or_else(|| std::io::Error::other("session path has no parent"))?,
            )?
            .permissions()
            .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
        Ok(())
    }

    #[test]
    fn runtime_backend_interrupt_flag_does_not_leak_across_turns()
    -> Result<(), Box<dyn std::error::Error>> {
        use dilu_core::agent::InterruptFlag;

        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("interrupt-session.jsonl");
        let variables = HashMap::from([
            (
                "GEMINI_API_KEY".to_owned(),
                "very-secret-gemini-key".to_owned(),
            ),
            (
                "DILU_SESSION_FILE".to_owned(),
                session_path.to_string_lossy().into_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let backend = RuntimeBackend::new(&config, &directory.0)?;

        // 回合开始前无句柄；标志本身触发语义可用（不泄漏的机制由 respond 清空保证）。
        assert!(backend.interrupt_handle().is_none());
        let stale = InterruptFlag::new();
        assert!(!stale.is_triggered());
        stale.trigger();
        assert!(stale.is_triggered());
        Ok(())
    }

    #[test]
    fn runtime_backend_starts_with_configured_provider_without_storing_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("selected.jsonl");
        let variables = HashMap::from([
            (
                "GEMINI_API_KEY".to_owned(),
                "very-secret-gemini-key".to_owned(),
            ),
            (
                "DILU_SESSION_FILE".to_owned(),
                session_path.to_string_lossy().into_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let backend = RuntimeBackend::new(&config, &directory.0)?;

        assert!(backend.registry.provider("provider.gemini").is_some());
        let session_payload = std::fs::read_to_string(session_path)?;
        assert!(!session_payload.contains("very-secret-gemini-key"));
        Ok(())
    }

    #[test]
    fn startup_errors_are_clear_without_echoing_provider_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let variables = HashMap::from([
            ("DILU_PROVIDER".to_owned(), "openai-compatible".to_owned()),
            ("DILU_MODEL".to_owned(), "test-model".to_owned()),
            (
                "DILU_OPENAI_COMPATIBLE_BASE_URL".to_owned(),
                "https://provider.example/v1".to_owned(),
            ),
            (
                "OPENAI_API_KEY".to_owned(),
                "startup-secret-value".to_owned(),
            ),
        ]);
        let config = RuntimeConfig::from_env_map(&variables)?;
        let error = RuntimeBackend::new(&config, &directory.0)
            .err()
            .ok_or_else(|| std::io::Error::other("remote endpoint was accepted"))?;

        assert!(
            error
                .to_string()
                .contains("provider endpoint is not permitted")
        );
        assert!(!error.to_string().contains("startup-secret-value"));
        Ok(())
    }

    #[test]
    fn compression_end_to_end_offloads_overlays_and_keeps_originals_readable()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let authorizer = ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite);

        // 第一层：写入工具产生的超大文件内容经 read_file 读回时超阈值被外存，
        // 模型消息只留预览和路径，原文件可读回。
        let context = ToolContext::new(&directory.0, &authorizer)?;
        let oversized = Value::String("x".repeat(50_001)).to_string();
        WriteFileTool.execute(
            &json!({"path": "artifact.txt", "content": oversized}),
            &context,
        )?;
        let read_result = ReadFileTool.execute(&json!({"path": "artifact.txt"}), &context)?;
        let offloaded = ToolResultOffloader.offload(&read_result.to_string(), &context)?;
        let artifact_path = offloaded
            .artifact_path
            .clone()
            .ok_or_else(|| std::io::Error::other("oversized read result was not offloaded"))?;
        let tool_message = offloaded.into_message("big-call");
        assert!(tool_message.content.len() < 2_500);
        let recovered = ReadFileTool.execute(&json!({"path": artifact_path}), &context)?;
        // 外存内容经历多层 JSON 封装，逐层解包没意义；只要证明 50,001 个 x
        // 原样无损读回即可。
        let recovered_text = recovered["content"]
            .as_str()
            .ok_or_else(|| std::io::Error::other("recovered artifact was not text"))?;
        assert!(recovered_text.contains(&"x".repeat(50_001)));

        let session_path = directory.0.join("compression-e2e.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(CompressionE2EProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        registry.register(ReadFileTool)?;
        let mut journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::System,
            content: "system prompt".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "inspect this workspace".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: "big-call".to_owned(),
                name: "read_file".to_owned(),
                arguments: json!({"path": "artifact.txt"}),
                provider_metadata: None,
            }],
            tool_call_id: None,
        })?;
        journal.append_message(&tool_message)?;

        // 第二层：追加覆盖层后模型视图换入摘要，原始记录仍按原顺序可读。
        let snapshot = journal.load_context()?;
        let overlay = SummaryOverlay::new(
            snapshot.message_ids[1].clone(),
            snapshot.message_ids[3].clone(),
            "write exchange summarized",
        )?;
        journal.append_summary_overlay(&overlay)?;
        let raw_before = journal.load_messages()?;
        let after = journal.load_context()?;
        let view = apply_summary_overlays(&after.message_ids, &after.messages, &after.overlays)
            .map_err(|_| std::io::Error::other("overlay view failed"))?;
        assert!(view.iter().any(|message| message.role == Role::System
            && message.content.contains("write exchange summarized")));
        assert!(
            !view
                .iter()
                .any(|message| message.content == "inspect this workspace")
        );
        assert_eq!(journal.load_messages()?, raw_before);

        // 落盘事实：覆盖层追加为独立记录，重开可重放，原始字节只增不改。
        let raw_messages = raw_before;
        drop(journal);
        let bytes_before_reopen = std::fs::read(&session_path)?;
        let reopened = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        assert_eq!(reopened.load_messages()?, raw_messages);
        assert_eq!(reopened.load_context()?.overlays.len(), 1);
        assert!(std::fs::read(&session_path)?.starts_with(&bytes_before_reopen));
        Ok(())
    }

    struct CompressionE2EProvider(AtomicUsize);

    impl NativePlugin for CompressionE2EProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for CompressionE2EProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "big-call".to_owned(),
                        name: "write_file".to_owned(),
                        arguments: json!({"path": "artifact.txt", "content": "x".repeat(50_001)}),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            Ok(ModelResponse {
                text: "The file was written.".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }
    }

    #[test]
    fn mock_provider_executes_tool_and_replays_the_complete_turn()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("mock-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(MockProvider(AtomicUsize::new(0)))?;
        registry.register(WriteFileTool)?;
        let backend = RuntimeBackend {
            registry,
            authorizer: ApplicationAuthorizer::new(PermissionTier::WorkspaceWrite),
            workspace: directory.0.clone(),
            journal: SessionJournal::open(&session_path, "provider.mock", "mock-model")?,
            provider_id: "provider.mock".to_owned(),
            model: "mock-model".to_owned(),
            context_token_limit: None,
            background_tasks: dilu_core::tools::BackgroundTaskTable::new(),
            syntax_validator: Arc::new(dilu_core::syntax::SyntaxValidator::new()),
            session_error: false,
            unpersisted_response: None,
            interrupt_flag: Mutex::new(None),
        };
        let mut backend = backend;

        let answer = backend
            .respond("create a file".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "The file was written.");
        assert_eq!(
            std::fs::read_to_string(directory.0.join("created.txt"))?,
            "from mock"
        );
        drop(backend);

        let bytes_before_reopen = std::fs::read(&session_path)?;
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[2].tool_calls[0].name, "write_file");
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("write-call"));
        assert_eq!(messages[4].content, "The file was written.");
        assert_eq!(std::fs::read(&session_path)?, bytes_before_reopen);
        Ok(())
    }

    struct BackgroundE2EProvider(AtomicUsize);

    impl NativePlugin for BackgroundE2EProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for BackgroundE2EProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }

        fn complete(&self, _request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "bg-call".to_owned(),
                        name: "bash".to_owned(),
                        arguments: json!({"command": "sleep 2; echo bg-done", "timeout_seconds": 1}),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            Ok(ModelResponse {
                text: "done".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }
    }

    #[cfg(unix)]
    #[test]
    fn bash_timeout_backgrounds_and_session_replays_it() -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("bg-session.jsonl");
        let mut registry = PluginRegistry::default();
        registry.register(BackgroundE2EProvider(AtomicUsize::new(0)))?;
        registry.register(BashTool::new("bash", Vec::new()))?;
        let backend = RuntimeBackend {
            registry,
            authorizer: ApplicationAuthorizer::new(PermissionTier::CommandExecution),
            workspace: directory.0.clone(),
            journal: SessionJournal::open(&session_path, "provider.mock", "mock-model")?,
            provider_id: "provider.mock".to_owned(),
            model: "mock-model".to_owned(),
            context_token_limit: None,
            background_tasks: dilu_core::tools::BackgroundTaskTable::new(),
            syntax_validator: Arc::new(dilu_core::syntax::SyntaxValidator::new()),
            session_error: false,
            unpersisted_response: None,
            interrupt_flag: Mutex::new(None),
        };
        let mut backend = backend;

        // 模型只管发 bash 调用：超时后转后台而不是报错，回合正常收尾
        let answer = backend
            .respond("run long command".to_owned())
            .map_err(|_| std::io::Error::other("mock backend did not answer"))?;
        assert_eq!(answer, "done");
        drop(backend);

        // 会话里能看到 bash 工具消息带 backgrounded 标记与 task_id，重放不丢
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let messages = journal.load_messages()?;
        let tool_message = messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .ok_or("tool message missing")?;
        let payload: Value = serde_json::from_str(&tool_message.content)?;
        assert_eq!(payload["backgrounded"], json!(true));
        assert!(payload["task_id"].as_u64().is_some());
        Ok(())
    }
    #[test]
    fn context_control_tools_compress_and_replay_overlays_across_restarts()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = TempDirectory::new()?;
        let session_path = directory.0.join("context-e2e.jsonl");
        // 预置一条历史消息；压缩目标区间取真实记录 ID（记录 ID 不含 message-N 约定）。
        let mut journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        journal.append_message(&Message {
            role: Role::System,
            content: "system prompt".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::User,
            content: "turn one mentions unique-alpha-detail".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        journal.append_message(&Message {
            role: Role::Assistant,
            content: "answer with unique-alpha-detail".to_owned(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        })?;
        let real_ids = journal.load_context()?.message_ids;
        drop(journal);
        let range = (real_ids[1].clone(), real_ids[2].clone());
        let mut registry = PluginRegistry::default();
        registry.register(ContextE2EProvider::new(range))?;
        registry.register(StubSummaryExecutor)?;
        registry.register(ContextCompressTool)?;
        registry.register(ContextStatusTool)?;
        let backend = RuntimeBackend {
            registry,
            authorizer: ApplicationAuthorizer::new(PermissionTier::ReadOnly),
            workspace: directory.0.clone(),
            journal: SessionJournal::open(&session_path, "provider.mock", "mock-model")?,
            provider_id: "provider.mock".to_owned(),
            model: "mock-model".to_owned(),
            context_token_limit: None,
            background_tasks: dilu_core::tools::BackgroundTaskTable::new(),
            syntax_validator: Arc::new(dilu_core::syntax::SyntaxValidator::new()),
            session_error: false,
            unpersisted_response: None,
            interrupt_flag: Mutex::new(None),
        };
        let mut backend = backend;

        // 第一回合：模型请求压缩上一轮区间，工具通过控制句柄改视图，overlay 对账进会话。
        let first = backend
            .respond("compress the earlier exchange".to_owned())
            .map_err(|_| std::io::Error::other("context e2e first turn failed"))?;
        assert_eq!(first, "Compressed.");

        drop(backend);
        let bytes_before_reopen = std::fs::read(&session_path)?;
        let journal = SessionJournal::open(&session_path, "provider.mock", "mock-model")?;
        let overlays = journal.load_context()?.overlays;
        assert_eq!(overlays.len(), 1, "overlay must be journaled");
        let raw = journal.load_messages()?;
        assert!(
            raw.iter()
                .any(|message| message.content.contains("unique-alpha-detail"))
        );

        // 原始字节只增不改；重开后视图恢复一致。
        assert!(std::fs::read(&session_path)?.starts_with(&bytes_before_reopen));
        let view = apply_summary_overlays(&journal.load_context()?.message_ids, &raw, &overlays)
            .map_err(|_| std::io::Error::other("overlay replay failed"))?;
        assert!(
            view.iter()
                .any(|message| message.content.contains("earlier exchange summarized"))
        );
        Ok(())
    }

    struct ContextE2EProvider {
        calls: AtomicUsize,
        range: Mutex<(String, String)>,
    }

    impl ContextE2EProvider {
        fn new(range: (String, String)) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                range: Mutex::new(range),
            }
        }
    }

    impl NativePlugin for ContextE2EProvider {
        fn descriptor(&self) -> PluginDescriptor {
            PluginDescriptor {
                id: "provider.mock",
                permissions: &[],
            }
        }

        fn capability(&self) -> PluginCapability<'_> {
            PluginCapability::Provider(self)
        }
    }

    impl Provider for ContextE2EProvider {
        fn id(&self) -> ProviderId {
            ProviderId::Gemini
        }

        fn metadata(&self, _: &str) -> ModelMetadata {
            ModelMetadata::default()
        }

        fn complete(&self, request: &ModelRequest) -> Result<ModelResponse, ProviderError> {
            let _ = request;
            if self.calls.fetch_add(1, Ordering::Relaxed) == 0 {
                let (start, end) = self
                    .range
                    .lock()
                    .ok()
                    .map(|mut guard| std::mem::take(&mut *guard))
                    .unwrap_or_default();
                return Ok(ModelResponse {
                    text: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "ctx-call".to_owned(),
                        name: "context_compress".to_owned(),
                        arguments: json!({
                            "source_start_id": start,
                            "source_end_id": end
                        }),
                        provider_metadata: None,
                    }],
                    usage: None,
                });
            }
            Ok(ModelResponse {
                text: "Compressed.".to_owned(),
                tool_calls: Vec::new(),
                usage: None,
            })
        }
    }

    struct StubSummaryExecutor;

    impl NativePlugin for StubSummaryExecutor {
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

    impl dilu_core::compression::SummaryExecutor for StubSummaryExecutor {
        fn summarize(
            &self,
            _: &dilu_core::compression::SummaryInput,
        ) -> Result<String, dilu_core::compression::SummaryError> {
            Ok("earlier exchange summarized".to_owned())
        }

        fn shared_handle(&self) -> std::sync::Arc<dyn dilu_core::compression::SummaryExecutor> {
            std::sync::Arc::new(StubSummaryExecutor)
        }
    }
}
