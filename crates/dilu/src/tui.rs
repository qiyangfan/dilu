use std::io::{self, Read, Stdout, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::ExecutableCommand;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseButton,
    MouseEvent, MouseEventKind, PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, HorizontalAlignment, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};
use ratatui::{Frame, Terminal};

use dilu_core::activity::{ToolActivityStatus, ToolActivityStore};
use dilu_core::agent::InterruptFlag;
use dilu_core::usage::{
    ContextWindowScope, CostKind, CostSummary, UsageRequest, UsageSnapshot, UsageStatus,
    UsageStore, UsageSummary, UsageTotals,
};
use dilu_core::user_question::{
    UserQuestionAnswer, UserQuestionOutcome, UserQuestionPolicy, UserQuestionRequest,
    UserQuestionWaitMode,
};
use dilu_core::{ImageAttachment, UserInput};

use crate::question_gate::{QuestionChannel, QuestionPrompt as IncomingQuestionPrompt};

/// TUI 侧会话错误文案；runtime 的协议错误文本保持英文，避免影响 CLI 契约。
const TUI_SESSION_ERROR_TEXT: &str = "会话出错，对话可能不完整。";

/// TUI 用户可见语言：默认跟随系统语言，启动配置或命令行参数可覆盖。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Locale {
    #[default]
    Zh,
    En,
}

impl Locale {
    fn text(self, zh: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::Zh => zh,
            Self::En => en,
        }
    }

    fn session_error_text(self) -> &'static str {
        self.text(
            TUI_SESSION_ERROR_TEXT,
            "Session error; the conversation may be incomplete.",
        )
    }

    fn detect(override_value: Option<&str>) -> Self {
        Self::resolve(override_value, system_locale().as_deref())
    }

    /// 配置或命令行显式值优先；auto/空/未知值回落到系统语言，未知系统语言默认英文。
    fn resolve(override_value: Option<&str>, system_locale: Option<&str>) -> Self {
        if let Some(value) = override_value
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let lower = value.to_ascii_lowercase();
            if lower == "zh" || lower.starts_with("zh-") || lower.starts_with("zh_") {
                return Self::Zh;
            }
            if lower == "en" || lower.starts_with("en-") || lower.starts_with("en_") {
                return Self::En;
            }
        }
        match system_locale
            .map(str::trim)
            .unwrap_or_default()
            .to_ascii_lowercase()
        {
            value if value.starts_with("zh") => Self::Zh,
            _ => Self::En,
        }
    }
}

/// 读取系统界面语言：macOS 取 AppleLocale，其它平台取首个明确的 zh/en locale 环境变量。
fn system_locale() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(output) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLocale"])
            .output()
            && output.status.success()
        {
            let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANGUAGE", "LANG"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim().to_ascii_lowercase();
            if value.starts_with("zh") || value.starts_with("en") {
                return Some(value);
            }
        }
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SlashAvailability {
    Always,
    Backend,
    Management,
    IdleSession,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SlashSuggestion {
    completion: &'static str,
    label: &'static str,
    description_zh: &'static str,
    description_en: &'static str,
    availability: SlashAvailability,
}

const SLASH_SUGGESTIONS: &[SlashSuggestion] = &[
    SlashSuggestion {
        completion: "/usage",
        label: "/usage",
        description_zh: "查看请求用量明细",
        description_en: "View request usage details",
        availability: SlashAvailability::Always,
    },
    SlashSuggestion {
        completion: "/btw ",
        label: "/btw <question>",
        description_zh: "在主对话之外提问",
        description_en: "Ask outside the main conversation",
        availability: SlashAvailability::Backend,
    },
    SlashSuggestion {
        completion: "/btw back",
        label: "/btw back",
        description_zh: "把最近的旁问带回主对话",
        description_en: "Bring the latest side answer back",
        availability: SlashAvailability::Backend,
    },
    SlashSuggestion {
        completion: "/fork",
        label: "/fork",
        description_zh: "从最近一条用户消息分叉",
        description_en: "Fork from the latest user message",
        availability: SlashAvailability::IdleSession,
    },
    SlashSuggestion {
        completion: "/export",
        label: "/export",
        description_zh: "导出当前对话",
        description_en: "Export the current conversation",
        availability: SlashAvailability::IdleSession,
    },
    SlashSuggestion {
        completion: "/rewind",
        label: "/rewind",
        description_zh: "回溯对话到较早位置",
        description_en: "Rewind the conversation to an earlier point",
        availability: SlashAvailability::IdleSession,
    },
    SlashSuggestion {
        completion: "/mcp list",
        label: "/mcp list",
        description_zh: "查看已配置服务器的连接状态",
        description_en: "List configured servers and connection state",
        availability: SlashAvailability::Backend,
    },
    SlashSuggestion {
        completion: "/mcp install ",
        label: "/mcp install <name> <json>",
        description_zh: "添加一个待启用的 stdio 服务器",
        description_en: "Add a disabled stdio server definition",
        availability: SlashAvailability::Management,
    },
    SlashSuggestion {
        completion: "/mcp start ",
        label: "/mcp start <name>",
        description_zh: "启动指定 MCP 服务器",
        description_en: "Start one MCP server",
        availability: SlashAvailability::Management,
    },
    SlashSuggestion {
        completion: "/mcp stop ",
        label: "/mcp stop <name>",
        description_zh: "停止指定 MCP 服务器",
        description_en: "Stop one MCP server",
        availability: SlashAvailability::Management,
    },
    SlashSuggestion {
        completion: "/mcp reconnect ",
        label: "/mcp reconnect <name>",
        description_zh: "重连指定 MCP 服务器",
        description_en: "Reconnect one MCP server",
        availability: SlashAvailability::Management,
    },
    SlashSuggestion {
        completion: "/skills list",
        label: "/skills list",
        description_zh: "列出工作区已安装技能",
        description_en: "List installed workspace skills",
        availability: SlashAvailability::Backend,
    },
    SlashSuggestion {
        completion: "/skills install ",
        label: "/skills install <local-path>",
        description_zh: "从本地目录安装技能",
        description_en: "Install a skill from a local path",
        availability: SlashAvailability::Management,
    },
    SlashSuggestion {
        completion: "/skill ",
        label: "/skill <name> [request]",
        description_zh: "为本轮请求调用一个技能",
        description_en: "Use one skill for this request",
        availability: SlashAvailability::Management,
    },
];

fn slash_suggestions(app: &AppState) -> Vec<&'static SlashSuggestion> {
    if !app.slash_menu_open
        || app.exit_requested
        || app.pending_approval.is_some()
        || app.pending_question.is_some()
    {
        return Vec::new();
    }
    let prefix = app.input.to_ascii_lowercase();
    if !prefix.starts_with('/') {
        return Vec::new();
    }
    SLASH_SUGGESTIONS
        .iter()
        .filter(|suggestion| {
            let available = match suggestion.availability {
                SlashAvailability::Always => true,
                SlashAvailability::Backend => app.backend_available,
                SlashAvailability::Management => {
                    app.backend_available
                        && !app.busy
                        && app.pending_approval.is_none()
                        && app.pending_question.is_none()
                }
                SlashAvailability::IdleSession => {
                    app.backend_available
                        && app.session_actions.is_some()
                        && !app.busy
                        && app.pending_approval.is_none()
                        && app.pending_question.is_none()
                }
            };
            available
                && suggestion
                    .completion
                    .to_ascii_lowercase()
                    .starts_with(&prefix)
        })
        .collect()
}

fn complete_slash_suggestion(app: &mut AppState) -> bool {
    let suggestions = slash_suggestions(app);
    let Some(suggestion) = suggestions.get(app.slash_selected).copied() else {
        return false;
    };
    app.input = suggestion.completion.to_string();
    app.slash_menu_open = false;
    app.slash_selected = 0;
    true
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SlashCommand {
    Usage,
    BtwMissing,
    BtwQuestion(String),
    BtwBack,
    Fork,
    Export,
    Rewind,
    McpList,
    McpInstall { name: String, definition: String },
    McpStart(String),
    McpStop(String),
    McpReconnect(String),
    SkillsList,
    SkillsInstall(PathBuf),
    SkillInvoke { name: String, request: String },
    InvalidUsage(&'static str),
}

fn split_name_and_rest(arguments: &str) -> Option<(&str, &str)> {
    let split = arguments.find(char::is_whitespace)?;
    let name = arguments.get(..split)?.trim();
    let rest = arguments.get(split..)?.trim();
    (!name.is_empty() && !rest.is_empty()).then_some((name, rest))
}

fn parse_local_path(argument: &str) -> Option<PathBuf> {
    if argument.starts_with('"') {
        serde_json::from_str::<String>(argument)
            .ok()
            .map(PathBuf::from)
    } else {
        (!argument.trim().is_empty()).then(|| PathBuf::from(argument.trim()))
    }
}

fn parse_slash_command(input: &str) -> Option<SlashCommand> {
    let trimmed = input.trim();
    let command = trimmed.split_whitespace().next()?;
    let arguments = trimmed.get(command.len()..).unwrap_or_default().trim();
    match command.to_ascii_lowercase().as_str() {
        "/usage" if arguments.is_empty() => Some(SlashCommand::Usage),
        "/usage" => Some(SlashCommand::InvalidUsage("usage")),
        "/btw" if arguments.is_empty() => Some(SlashCommand::BtwMissing),
        "/btw" if arguments.eq_ignore_ascii_case("back") => Some(SlashCommand::BtwBack),
        "/btw" => Some(SlashCommand::BtwQuestion(arguments.to_string())),
        "/fork" if arguments.is_empty() => Some(SlashCommand::Fork),
        "/fork" => Some(SlashCommand::InvalidUsage("fork")),
        "/export" if arguments.is_empty() => Some(SlashCommand::Export),
        "/export" => Some(SlashCommand::InvalidUsage("export")),
        "/rewind" if arguments.is_empty() => Some(SlashCommand::Rewind),
        "/rewind" => Some(SlashCommand::InvalidUsage("rewind")),
        "/mcp" if arguments.is_empty() || arguments.eq_ignore_ascii_case("list") => {
            Some(SlashCommand::McpList)
        }
        "/mcp" => {
            let mut parts = arguments.splitn(2, char::is_whitespace);
            let subcommand = parts.next().unwrap_or_default();
            let rest = parts.next().unwrap_or_default().trim();
            match subcommand.to_ascii_lowercase().as_str() {
                "install" => split_name_and_rest(rest).map_or(
                    Some(SlashCommand::InvalidUsage("mcp-install")),
                    |(name, definition)| {
                        Some(SlashCommand::McpInstall {
                            name: name.to_owned(),
                            definition: definition.to_owned(),
                        })
                    },
                ),
                "start" if !rest.is_empty() && !rest.contains(char::is_whitespace) => {
                    Some(SlashCommand::McpStart(rest.to_owned()))
                }
                "stop" if !rest.is_empty() && !rest.contains(char::is_whitespace) => {
                    Some(SlashCommand::McpStop(rest.to_owned()))
                }
                "reconnect" if !rest.is_empty() && !rest.contains(char::is_whitespace) => {
                    Some(SlashCommand::McpReconnect(rest.to_owned()))
                }
                "start" => Some(SlashCommand::InvalidUsage("mcp-start")),
                "stop" => Some(SlashCommand::InvalidUsage("mcp-stop")),
                "reconnect" => Some(SlashCommand::InvalidUsage("mcp-reconnect")),
                _ => Some(SlashCommand::InvalidUsage("mcp")),
            }
        }
        "/skills" if arguments.is_empty() || arguments.eq_ignore_ascii_case("list") => {
            Some(SlashCommand::SkillsList)
        }
        "/skills" => {
            let mut parts = arguments.splitn(2, char::is_whitespace);
            let subcommand = parts.next().unwrap_or_default();
            let rest = parts.next().unwrap_or_default().trim();
            if subcommand.eq_ignore_ascii_case("install") {
                Some(parse_local_path(rest).map_or(
                    SlashCommand::InvalidUsage("skills-install"),
                    SlashCommand::SkillsInstall,
                ))
            } else {
                Some(SlashCommand::InvalidUsage("skills"))
            }
        }
        "/skill" => {
            if arguments.is_empty() {
                Some(SlashCommand::InvalidUsage("skill"))
            } else if let Some((name, request)) = split_name_and_rest(arguments) {
                Some(SlashCommand::SkillInvoke {
                    name: name.to_owned(),
                    request: request.to_owned(),
                })
            } else {
                Some(SlashCommand::SkillInvoke {
                    name: arguments.to_owned(),
                    request: "Follow this skill for the current task.".to_owned(),
                })
            }
        }
        _ => None,
    }
}

fn run_slash_command(app: &mut AppState, commands: &Sender<BackendCommand>, command: SlashCommand) {
    match command {
        SlashCommand::Usage => {
            if app.pending_question.is_some() {
                return;
            }
            app.input.clear();
            app.usage_panel_open = !app.usage_panel_open;
            app.usage_scroll = 0;
        }
        SlashCommand::BtwMissing => {
            app.status = app
                .locale
                .text(
                    "用法：/btw <问题> 或 /btw back",
                    "Usage: /btw <question> or /btw back",
                )
                .to_string();
        }
        SlashCommand::BtwQuestion(question) => {
            if !app.backend_available || app.exit_requested {
                app.status = app
                    .locale
                    .text("后端不可用。", "Backend unavailable.")
                    .to_string();
                return;
            }
            if !app.attachments.is_empty() {
                app.status = app
                    .locale
                    .text(
                        "旁问不支持图片，请先移除图片。",
                        "Side questions do not support images; remove images first.",
                    )
                    .to_string();
                return;
            }
            app.input.clear();
            app.messages.push(UiMessage {
                role: MessageRole::BtwQuestion,
                content: question.clone(),
                attachments: Vec::new(),
            });
            dispatch(app, commands, BackendCommand::AskBtw(question));
        }
        SlashCommand::BtwBack => {
            if !app.backend_available || app.exit_requested {
                app.status = app
                    .locale
                    .text("后端不可用。", "Backend unavailable.")
                    .to_string();
                return;
            }
            app.input.clear();
            dispatch(app, commands, BackendCommand::BringBackBtw);
        }
        action @ (SlashCommand::Fork | SlashCommand::Export | SlashCommand::Rewind) => {
            if !app.backend_available || app.exit_requested {
                app.status = app
                    .locale
                    .text("后端不可用。", "Backend unavailable.")
                    .to_string();
                return;
            }
            if app.busy {
                app.status = app
                    .locale
                    .text(
                        "回合进行中，暂不能修改会话历史。",
                        "Session history actions are unavailable during a turn.",
                    )
                    .to_string();
                return;
            }
            if app.session_actions.is_none() {
                app.status = app
                    .locale
                    .text(
                        "当前后端不支持会话操作。",
                        "Session actions are unavailable for this backend.",
                    )
                    .to_string();
                return;
            }
            let backend_command = match action {
                SlashCommand::Fork => BackendCommand::ForkLastUser,
                SlashCommand::Export => BackendCommand::ExportTranscript,
                SlashCommand::Rewind => BackendCommand::Rewind,
                _ => return,
            };
            app.input.clear();
            dispatch(app, commands, backend_command);
        }
        SlashCommand::McpList => {
            dispatch_management(app, commands, ManagementAction::McpList, true)
        }
        SlashCommand::McpInstall { name, definition } => dispatch_management(
            app,
            commands,
            ManagementAction::McpInstall { name, definition },
            false,
        ),
        SlashCommand::McpStart(name) => {
            dispatch_management(app, commands, ManagementAction::McpStart(name), false)
        }
        SlashCommand::McpStop(name) => {
            dispatch_management(app, commands, ManagementAction::McpStop(name), false)
        }
        SlashCommand::McpReconnect(name) => {
            dispatch_management(app, commands, ManagementAction::McpReconnect(name), false)
        }
        SlashCommand::SkillsList => {
            dispatch_management(app, commands, ManagementAction::SkillsList, true)
        }
        SlashCommand::SkillsInstall(path) => {
            dispatch_management(app, commands, ManagementAction::SkillsInstall(path), false)
        }
        SlashCommand::SkillInvoke { name, request } => {
            if !app.backend_available || app.exit_requested {
                app.status = app
                    .locale
                    .text("后端不可用。", "Backend unavailable.")
                    .to_owned();
                return;
            }
            if app.busy || app.pending_approval.is_some() || app.pending_question.is_some() {
                app.status = app
                    .locale
                    .text(
                        "请等当前操作结束后再调用技能。",
                        "Wait for the current action before invoking a skill.",
                    )
                    .to_owned();
                return;
            }
            if app.session_info.as_ref().is_some_and(|info| {
                !info
                    .resources
                    .skills
                    .iter()
                    .any(|installed| installed == &name)
            }) {
                app.status = match app.locale {
                    Locale::Zh => format!("技能不可用：{name}"),
                    Locale::En => format!("Skill unavailable: {name}"),
                };
                return;
            }
            app.slash_menu_open = false;
            let slash_draft = std::mem::replace(&mut app.input, request);
            let Some(input) = app.submit() else {
                app.input = slash_draft;
                return;
            };
            dispatch(
                app,
                commands,
                BackendCommand::PromptWithSkill { name, input },
            );
        }
        SlashCommand::InvalidUsage(command) => {
            let usage = match command {
                "usage" => "/usage",
                "fork" => "/fork",
                "export" => "/export",
                "rewind" => "/rewind",
                "mcp" => "/mcp list | install <name> <json> | start|stop|reconnect <name>",
                "mcp-install" => "/mcp install <name> <json>",
                "mcp-start" => "/mcp start <name>",
                "mcp-stop" => "/mcp stop <name>",
                "mcp-reconnect" => "/mcp reconnect <name>",
                "skills-install" => "/skills install <local-path>",
                "skill" => "/skill <name> [request]",
                _ => "/skills list | /skills install <local-path>",
            };
            app.status = match app.locale {
                Locale::Zh => format!("用法：{usage}"),
                Locale::En => format!("Usage: {usage}"),
            };
        }
    }
}

fn dispatch_management(
    app: &mut AppState,
    commands: &Sender<BackendCommand>,
    action: ManagementAction,
    allow_busy: bool,
) {
    if !app.backend_available || app.exit_requested {
        app.status = app
            .locale
            .text("后端不可用。", "Backend unavailable.")
            .to_owned();
        return;
    }
    if (!allow_busy && app.busy) || app.pending_approval.is_some() || app.pending_question.is_some()
    {
        app.status = app
            .locale
            .text(
                "请等当前操作结束后再管理资源。",
                "Wait for the current action before managing resources.",
            )
            .to_owned();
        return;
    }
    app.input.clear();
    app.slash_menu_open = false;
    app.slash_selected = 0;
    dispatch(app, commands, BackendCommand::Management(action));
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionResources {
    pub project_instructions: Vec<String>,
    pub skills: Vec<String>,
    pub memory: bool,
    pub mcp_servers: Vec<String>,
    pub hooks: usize,
    pub lsp: Option<String>,
    pub trace: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionInfo {
    pub model: String,
    pub workspace: PathBuf,
    pub resources: SessionResources,
    pub image_input_supported: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManagementAction {
    McpList,
    McpInstall { name: String, definition: String },
    McpStart(String),
    McpStop(String),
    McpReconnect(String),
    SkillsList,
    SkillsInstall(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum McpServerStatus {
    Connected,
    Stopped,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManagementResult {
    McpList(Vec<(String, McpServerStatus)>),
    SkillsList(Vec<String>),
    Completed(Option<String>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BackendError {
    Unavailable,
    Failed,
    /// 守护层移出耗尽仍超线（context-guard-tier D4）：携带用户可见的
    /// 英文说明（估算占用、触发线与建议），TUI 原样展示。
    ContextOverflow(String),
}

pub trait ConversationBackend: Send + 'static {
    fn respond(&mut self, prompt: String) -> Result<String, BackendError>;

    /// 带附件输入；默认退化为纯文本，测试/简单后端无需实现。
    fn respond_input(&mut self, input: UserInput) -> Result<String, BackendError> {
        self.respond(input.text)
    }

    fn respond_with_skill(
        &mut self,
        _name: String,
        _input: UserInput,
    ) -> Result<String, BackendError> {
        Err(BackendError::Unavailable)
    }

    fn manage(&mut self, _action: ManagementAction) -> Result<ManagementResult, String> {
        Err("Management actions are unavailable for this backend.".to_owned())
    }

    fn is_session_error(&self) -> bool {
        false
    }

    fn take_unpersisted_response(&mut self) -> Option<String> {
        None
    }

    /// 返回当前回合的打断句柄；None 表示后端不支持打断。
    fn interrupt_handle(&self) -> Option<InterruptFlag> {
        None
    }

    /// 从最近一条用户消息分叉（session-fork-export）；None/Err 文本为用户可读提示。
    fn fork_last_user_message(&mut self) -> Result<String, String> {
        Err("Fork is not supported by this backend.".to_string())
    }

    /// 导出活跃分支到会话旁路文本；返回用户可读提示（含导出路径）。
    fn export_transcript(&mut self) -> Result<String, String> {
        Err("Export is not supported by this backend.".to_string())
    }

    /// 是否支持分叉 / 导出键位（决定 TUI 是否拦截 Ctrl+F / Ctrl+E）。
    fn supports_session_actions(&self) -> bool {
        false
    }

    /// 运行中注入队列句柄（prompt-injection-points）：Some 时 busy 提交同步入队，
    /// 内核在工具边界注入；None 维持回合后投递。
    fn pending_injections(
        &self,
    ) -> Option<
        std::sync::Arc<
            std::sync::Mutex<std::collections::VecDeque<dilu_core::agent::QueuedInjection>>,
        >,
    > {
        None
    }

    /// 审批问答桥（approval-engine）：启动时探测一次；None = 后端不开审批门。
    fn approval_channel(&self) -> Option<crate::approval_gate::ApprovalChannel> {
        None
    }

    /// 用户问题问答桥（ask-user-question）：启动时探测一次；None = 不开问题通道。
    fn question_channel(&self) -> Option<QuestionChannel> {
        None
    }

    /// btw 旁路提问（btw-side-channel）：独立上下文一问一答；默认不支持。
    fn ask_btw(&mut self, _question: String) -> Result<String, String> {
        Err("btw is not supported by this backend.".to_string())
    }

    /// 把最近一条 btw 问答带回主对话（经注入通道）；默认不支持。
    fn bring_back_btw(&mut self) -> Result<String, String> {
        Err("btw is not supported by this backend.".to_string())
    }

    /// 对话级回溯（conversation-rewind）：回退最近一条 user 消息交换；默认不支持。
    fn rewind_conversation(&mut self) -> Result<String, String> {
        Err("Rewind is not supported by this backend.".to_string())
    }

    /// 撤回最近一条 user 消息，返回被撤文本（message-retract-edit）；默认不支持。
    fn retract_last_message(&mut self) -> Result<String, String> {
        Err("Retract is not supported by this backend.".to_string())
    }

    /// 编辑最近一条 user 消息（撤回 + 新分支新记录）；默认不支持。
    fn edit_last_message(&mut self, _new_content: String) -> Result<String, String> {
        Err("Edit is not supported by this backend.".to_string())
    }

    fn edit_last_message_input(&mut self, input: UserInput) -> Result<String, String> {
        self.edit_last_message(input.text)
    }

    /// 当前进程用量账本；None 表示后端不报告用量。
    fn usage_store(&self) -> Option<Arc<UsageStore>> {
        None
    }

    /// 运行中工具活动摘要；None 表示后端不提供。
    fn activity_store(&self) -> Option<Arc<ToolActivityStore>> {
        None
    }

    /// 当前模型与工作区；None 表示后端不提供会话元信息。
    fn session_info(&self) -> Option<SessionInfo> {
        None
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BackendCommand {
    Prompt(UserInput),
    PromptWithSkill { name: String, input: UserInput },
    Management(ManagementAction),
    ForkLastUser,
    ExportTranscript,
    AskBtw(String),
    BringBackBtw,
    Rewind,
    RetractLastUser,
    EditLastUser(UserInput),
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Notice {
    Text(String),
    Retracted(String),
    BtwAnswer(String),
    Management(ManagementAction, ManagementResult),
}

#[derive(Clone)]
struct BackendResponse {
    result: Result<String, BackendError>,
    /// fork / export 动作的用户可读提示（成功与失败都给文本，System 行展示）。
    notice: Option<Notice>,
    /// true = 真实模型回合（走 finish 收尾）；false = 动作响应（只推 notice，
    /// 不进 finish，防止空闲窗内吞掉已提交回合的回复）。
    turn: bool,
    session_error: bool,
    unpersisted_response: Option<String>,
    interrupt_handle: Option<InterruptFlag>,
}

/// NO_COLOR 兼容：设置后所有前景/背景色退回终端默认色，状态仍靠文字与符号区分。
static NO_COLOR: AtomicBool = AtomicBool::new(false);

fn paint_with(no_color: bool, color: Color) -> Color {
    if no_color { Color::Reset } else { color }
}

fn paint(color: Color) -> Color {
    paint_with(NO_COLOR.load(Ordering::Relaxed), color)
}

fn configure_no_color() {
    NO_COLOR.store(
        std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()),
        Ordering::Relaxed,
    );
}

/// 底栏信息密度：full 默认，compact 省掉精确 token 数，minimal 只留模型与上下文。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum TuiStatusMode {
    #[default]
    Full,
    Compact,
    Minimal,
}

impl TuiStatusMode {
    fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("compact") => Self::Compact,
            Some("minimal") => Self::Minimal,
            _ => Self::Full,
        }
    }
}

/// TUI 启动偏好：来自配置文件与命令行，不从 `DILU_*` 环境变量读取。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TuiPreferences {
    language: Option<Locale>,
    status_mode: TuiStatusMode,
}

impl TuiPreferences {
    pub fn from_config(language: Option<&str>, status_mode: Option<&str>) -> Self {
        let language = match language
            .map(|value| value.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("zh") => Some(Locale::Zh),
            Some("en") => Some(Locale::En),
            _ => None,
        };
        Self {
            language,
            status_mode: TuiStatusMode::parse(status_mode),
        }
    }
}

/// 工作区 Git 状态；由后台线程读取，避免每次按键或每帧同步启动 git 进程。
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct GitStatus {
    branch: Option<String>,
    dirty: bool,
    ahead: u32,
    behind: u32,
}

fn parse_git_status_output(output: &str) -> Option<GitStatus> {
    let mut lines = output.lines();
    let header = lines.next()?.strip_prefix("## ")?.trim();
    let branch = if let Some(rest) = header.strip_prefix("No commits yet on ") {
        Some(rest.trim().to_owned()).filter(|value| !value.is_empty())
    } else if header.starts_with("HEAD (no branch)") {
        None
    } else {
        header
            .split_once("...")
            .map(|(branch, _)| branch)
            .or_else(|| header.split_whitespace().next())
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
            .map(str::to_owned)
    };
    let (mut ahead, mut behind) = (0u32, 0u32);
    if let Some(start) = header.find('[')
        && let Some(end) = header[start..].find(']')
    {
        for part in header[start + 1..start + end].split(',') {
            let part = part.trim();
            if let Some(value) = part.strip_prefix("ahead ") {
                ahead = value.trim().parse().unwrap_or(0);
            } else if let Some(value) = part.strip_prefix("behind ") {
                behind = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let dirty = lines.any(|line| !line.trim().is_empty());
    Some(GitStatus {
        branch,
        dirty,
        ahead,
        behind,
    })
}

fn read_git_status(workspace: &Path) -> Option<GitStatus> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["status", "--porcelain=v1", "-b"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_git_status_output(&String::from_utf8_lossy(&output.stdout))
}

/// 单个后台线程串行执行 git status 请求；请求队列满/退出时自然结束。
fn spawn_git_status_worker() -> io::Result<(Sender<PathBuf>, Receiver<GitStatus>, JoinHandle<()>)> {
    let (request_sender, request_receiver) = mpsc::channel::<PathBuf>();
    let (status_sender, status_receiver) = mpsc::channel::<GitStatus>();
    let handle = thread::Builder::new()
        .name("dilu-git-status".to_string())
        .spawn(move || {
            while let Ok(workspace) = request_receiver.recv() {
                if let Some(status) = read_git_status(&workspace)
                    && status_sender.send(status).is_err()
                {
                    break;
                }
            }
        })?;
    Ok((request_sender, status_receiver, handle))
}

pub fn run_tui<B: ConversationBackend>(backend: B) -> io::Result<()> {
    run_tui_with_preferences(backend, TuiPreferences::default())
}

pub fn run_tui_with_preferences<B: ConversationBackend>(
    backend: B,
    preferences: TuiPreferences,
) -> io::Result<()> {
    configure_no_color();
    let mut terminal_session = TerminalSession::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let (command_sender, command_receiver) = mpsc::channel();
    let (result_sender, result_receiver) = mpsc::channel();
    // 移动进 worker 前先取一次句柄与键位支持探测；忙时初始无回合，句柄为 None 是正常的。
    let initial_interrupt = backend.interrupt_handle();
    let session_actions = backend.supports_session_actions();
    let injection_queue = backend.pending_injections();
    // 审批问答桥（approval-engine）：启动时探测一次；Some = 门开着，UI 要接循环。
    let approval_channel = backend.approval_channel();
    let question_channel = backend.question_channel();
    let usage_store = backend.usage_store();
    let activity_store = backend.activity_store();
    let session_info = backend.session_info();
    let locale = Locale::detect(preferences.language.map(|locale| match locale {
        Locale::Zh => "zh",
        Locale::En => "en",
    }));
    let branch = session_info
        .as_ref()
        .and_then(|info| read_git_branch(&info.workspace, locale));
    let worker = spawn_backend(backend, command_receiver, result_sender)?;
    let git_worker = spawn_git_status_worker().ok();
    let (git_request_sender, git_status_receiver, git_worker_handle) = match git_worker {
        Some((sender, receiver, handle)) => (Some(sender), Some(receiver), Some(handle)),
        None => (None, None, None),
    };
    let mut app = AppState {
        locale,
        status: locale.text("就绪", "Ready").to_string(),
        interrupt_handle: initial_interrupt,
        session_actions: session_actions.then_some(SessionActions),
        injection_queue,
        pending_approval: None,
        usage_store,
        activity_store,
        activity: ToolActivityStatus::default(),
        git_request_sender,
        git_status_receiver,
        session_info,
        branch,
        status_mode: preferences.status_mode,
        ..AppState::default()
    };
    app.request_git_status(true);

    loop {
        let now = Instant::now();
        drain_backend_results(&mut app, &result_receiver, &command_sender);
        // 审批到达优先：问题被冻结隐藏，计时暂停；随后才判断问题请求与超时。
        drain_approval_requests(&mut app, approval_channel.as_ref(), now);
        drain_question_requests(&mut app, question_channel.as_ref(), now);
        tick_question_timeout(&mut app, now);
        app.poll_activity();
        app.poll_clipboard();
        app.poll_git_status();
        if app.should_quit {
            break;
        }
        let decision_visible = app.pending_approval.is_some() || app.pending_question.is_some();
        terminal_session.set_mouse_capture(decision_visible)?;
        flush_pending_clipboard(terminal.backend_mut(), &mut app);
        let size = terminal.size()?;
        let area = Rect::new(0, 0, size.width, size.height);
        terminal.draw(|frame| render(frame, &app))?;
        if event::poll(Duration::from_millis(50))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    route_key(&mut app, key, &command_sender, approval_channel.as_ref());
                }
                Event::Mouse(mouse) => {
                    route_mouse(&mut app, mouse, area, approval_channel.as_ref())
                }
                Event::Paste(text) => route_paste(&mut app, &text),
                _ => {}
            }
        }
    }

    // 退出时先以取消结算待答问题，保证工具线程不悬挂；应答端丢弃也会独立结算。
    settle_question(&mut app, UserQuestionOutcome::Cancelled);
    drop(command_sender);
    if app.busy {
        drop(worker);
    } else {
        join_backend(worker)?;
    }
    drop(app.git_request_sender.take());
    if let Some(handle) = git_worker_handle {
        let _ = handle.join();
    }
    terminal_session.restore()?;
    Ok(())
}

/// 非回合动作的延迟调用与通知变换：动作体在 match 末尾统一执行。
type SideEffectCall<B> = Box<dyn FnOnce(&mut B) -> Result<String, String> + Send>;
type NoticeTransform = Box<dyn FnOnce(&str) -> Notice + Send>;

fn spawn_backend<B: ConversationBackend>(
    mut backend: B,
    commands: Receiver<BackendCommand>,
    results: Sender<BackendResponse>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("dilu-tui-backend".to_string())
        .spawn(move || {
            for command in commands {
                let response = match command {
                    BackendCommand::Prompt(input) => {
                        let result = backend.respond_input(input);
                        BackendResponse {
                            result,
                            // 回合结果只经 finish 投影为一条 Assistant/Error，不再额外生成 System 通知。
                            notice: None,
                            turn: true,
                            session_error: backend.is_session_error(),
                            unpersisted_response: backend.take_unpersisted_response(),
                            interrupt_handle: backend.interrupt_handle(),
                        }
                    }
                    BackendCommand::PromptWithSkill { name, input } => {
                        let result = backend.respond_with_skill(name, input);
                        BackendResponse {
                            result,
                            notice: None,
                            turn: true,
                            session_error: backend.is_session_error(),
                            unpersisted_response: backend.take_unpersisted_response(),
                            interrupt_handle: backend.interrupt_handle(),
                        }
                    }
                    BackendCommand::Management(action) => {
                        let (result, notice) = match backend.manage(action.clone()) {
                            Ok(result) => (Ok(String::new()), Notice::Management(action, result)),
                            Err(error) => (Err(BackendError::Failed), Notice::Text(error)),
                        };
                        BackendResponse {
                            result,
                            notice: Some(notice),
                            turn: false,
                            session_error: backend.is_session_error(),
                            unpersisted_response: None,
                            interrupt_handle: backend.interrupt_handle(),
                        }
                    }
                    command => {
                        let (call, transform): (SideEffectCall<B>, NoticeTransform) = match command
                        {
                            BackendCommand::ForkLastUser => (
                                Box::new(|b| b.fork_last_user_message()),
                                Box::new(|text| Notice::Text(text.to_owned())),
                            ),
                            BackendCommand::ExportTranscript => (
                                Box::new(|b| b.export_transcript()),
                                Box::new(|text| Notice::Text(text.to_owned())),
                            ),
                            BackendCommand::Rewind => (
                                Box::new(|b| b.rewind_conversation()),
                                Box::new(|text| Notice::Text(text.to_owned())),
                            ),
                            // 打断已在键位处即时触发（UI 线程）；这里只执行撤回。
                            BackendCommand::RetractLastUser => (
                                Box::new(|b| b.retract_last_message()),
                                Box::new(|text| Notice::Retracted(text.to_owned())),
                            ),
                            BackendCommand::EditLastUser(content) => (
                                Box::new(move |b| b.edit_last_message_input(content)),
                                Box::new(|text| Notice::Text(text.to_owned())),
                            ),
                            // 答案文本直接上屏（notice 模式），result 只作成败信号。
                            BackendCommand::AskBtw(question) => (
                                Box::new(|b| b.ask_btw(question)),
                                Box::new(|answer| Notice::BtwAnswer(answer.to_owned())),
                            ),
                            BackendCommand::BringBackBtw => (
                                Box::new(|b| b.bring_back_btw()),
                                Box::new(|text| Notice::Text(text.to_owned())),
                            ),
                            BackendCommand::Prompt(_)
                            | BackendCommand::PromptWithSkill { .. }
                            | BackendCommand::Management(_) => {
                                unreachable!("Prompt handled above")
                            }
                        };
                        let (result, notice) = match call(&mut backend) {
                            Ok(text) => (Ok(text.clone()), Some(transform(&text))),
                            Err(text) => (Err(BackendError::Failed), Some(Notice::Text(text))),
                        };
                        BackendResponse {
                            result,
                            notice,
                            turn: false,
                            session_error: backend.is_session_error(),
                            unpersisted_response: None,
                            interrupt_handle: backend.interrupt_handle(),
                        }
                    }
                };
                if results.send(response).is_err() {
                    break;
                }
            }
        })
}

fn join_backend(worker: JoinHandle<()>) -> io::Result<()> {
    worker
        .join()
        .map_err(|_| io::Error::other("The conversation backend stopped unexpectedly."))
}

/// 测试钩子：与 drain_backend_results 同一收尾逻辑，直接喂响应（btw notice 断言用）。
#[cfg(test)]
fn drain_backend_results_test_hook(app: &mut AppState, responses: &[BackendResponse]) {
    let (sender, _receiver) = std::sync::mpsc::channel();
    for response in responses {
        drain_one_response(app, response.clone(), &sender);
    }
}

/// 单条响应收尾（drain_backend_results 与测试钩子共用）。
fn drain_one_response(
    app: &mut AppState,
    response: BackendResponse,
    commands: &Sender<BackendCommand>,
) {
    app.interrupt_handle = response.interrupt_handle;
    if response.turn {
        // 回合结果已到而问题仍待答，说明应答通道已不可用：立即取消结算，不悬挂面板。
        settle_question(app, UserQuestionOutcome::Cancelled);
        app.refresh_branch();
        app.request_git_status(true);
    }
    if let Some(notice) = response.notice {
        let content = match notice {
            Notice::Text(text) => text,
            Notice::Retracted(text) => match app.locale {
                Locale::Zh => format!("已撤回：{text}"),
                Locale::En => format!("Retracted: {text}"),
            },
            Notice::BtwAnswer(answer) => match app.locale {
                Locale::Zh => format!("[旁问回答] {answer}"),
                Locale::En => format!("[Side question] {answer}"),
            },
            Notice::Management(action, result) => {
                update_session_resources(app, &action, &result);
                format_management_result(app.locale, action, result)
            }
        };
        app.messages.push(UiMessage {
            role: MessageRole::System,
            content,
            attachments: Vec::new(),
        });
    }
    // 动作响应（fork/export/btw）不是回合：不进 finish，避免空闲窗内把
    // 已提交回合的回复吞掉（review P2-2）；毒化则立即禁用后端，
    // 不等下一次注定失败的尝试（复评 notes）。
    if !response.turn {
        if response.session_error {
            app.backend_available = false;
            app.queued.clear();
            app.status = app.locale.session_error_text().to_string();
        }
        return;
    }
    if let Some(next) = app.finish(
        response.result,
        response.session_error,
        response.unpersisted_response,
    ) {
        dispatch(app, commands, BackendCommand::Prompt(next));
    }
}

fn update_session_resources(
    app: &mut AppState,
    action: &ManagementAction,
    result: &ManagementResult,
) {
    let Some(resources) = app.session_info.as_mut().map(|info| &mut info.resources) else {
        return;
    };
    match (action, result) {
        (ManagementAction::McpList, ManagementResult::McpList(servers)) => {
            resources.mcp_servers = servers
                .iter()
                .filter(|(_, status)| *status == McpServerStatus::Connected)
                .map(|(name, _)| name.clone())
                .collect();
        }
        (
            ManagementAction::McpStart(name) | ManagementAction::McpReconnect(name),
            ManagementResult::Completed(_),
        ) => {
            if !resources.mcp_servers.contains(name) {
                resources.mcp_servers.push(name.clone());
            }
        }
        (ManagementAction::McpStop(name), ManagementResult::Completed(_)) => {
            resources.mcp_servers.retain(|server| server != name);
        }
        (ManagementAction::SkillsList, ManagementResult::SkillsList(skills)) => {
            resources.skills.clone_from(skills);
        }
        (ManagementAction::SkillsInstall(_), ManagementResult::Completed(Some(name)))
            if !resources.skills.contains(name) =>
        {
            resources.skills.push(name.clone());
        }
        _ => {}
    }
}

fn format_management_result(
    locale: Locale,
    action: ManagementAction,
    result: ManagementResult,
) -> String {
    match (action, result) {
        (ManagementAction::McpList, ManagementResult::McpList(servers)) => {
            if servers.is_empty() {
                return locale
                    .text(
                        "当前没有配置 MCP 服务器。",
                        "No MCP servers are configured.",
                    )
                    .to_owned();
            }
            let mut lines = vec![locale.text("MCP 服务器：", "MCP servers:").to_owned()];
            lines.extend(servers.into_iter().map(|(name, status)| {
                let status = match (locale, status) {
                    (Locale::Zh, McpServerStatus::Connected) => "已连接",
                    (Locale::Zh, McpServerStatus::Stopped) => "已停止",
                    (Locale::Zh, McpServerStatus::Unavailable) => "未连接",
                    (Locale::En, McpServerStatus::Connected) => "connected",
                    (Locale::En, McpServerStatus::Stopped) => "stopped",
                    (Locale::En, McpServerStatus::Unavailable) => "unavailable",
                };
                format!("{name} — {status}")
            }));
            lines.join("\n")
        }
        (ManagementAction::SkillsList, ManagementResult::SkillsList(skills)) => {
            if skills.is_empty() {
                locale
                    .text("当前没有已安装的技能。", "No skills are installed.")
                    .to_owned()
            } else {
                format!(
                    "{}:\n{}",
                    locale.text("已安装技能", "Installed skills"),
                    skills.join("\n")
                )
            }
        }
        (ManagementAction::McpInstall { name, .. }, ManagementResult::Completed(_)) => match locale
        {
            Locale::Zh => format!("已安装 MCP 配置“{name}”；运行 /mcp start {name} 启动。"),
            Locale::En => {
                format!("Installed MCP config for {name}; run /mcp start {name} to start it.")
            }
        },
        (ManagementAction::McpStart(name), ManagementResult::Completed(_)) => match locale {
            Locale::Zh => format!("MCP 服务器“{name}”已启动。"),
            Locale::En => format!("MCP server {name} started."),
        },
        (ManagementAction::McpStop(name), ManagementResult::Completed(_)) => match locale {
            Locale::Zh => format!("MCP 服务器“{name}”已停止。"),
            Locale::En => format!("MCP server {name} stopped."),
        },
        (ManagementAction::McpReconnect(name), ManagementResult::Completed(_)) => match locale {
            Locale::Zh => format!("MCP 服务器“{name}”已重新连接。"),
            Locale::En => format!("MCP server {name} reconnected."),
        },
        (ManagementAction::SkillsInstall(_), ManagementResult::Completed(Some(name))) => {
            match locale {
                Locale::Zh => format!("技能“{name}”已安装。"),
                Locale::En => format!("Skill {name} installed."),
            }
        }
        _ => locale
            .text("管理操作已完成。", "Management action completed.")
            .to_owned(),
    }
}

fn drain_backend_results(
    app: &mut AppState,
    results: &Receiver<BackendResponse>,
    commands: &Sender<BackendCommand>,
) {
    loop {
        match results.try_recv() {
            Ok(response) => drain_one_response(app, response, commands),
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                app.backend_available = false;
                settle_question(app, UserQuestionOutcome::Cancelled);
                if app.busy {
                    app.finish(Err(BackendError::Unavailable), false, None);
                } else {
                    app.status = app
                        .locale
                        .text("后端不可用。", "Backend unavailable.")
                        .to_string();
                }
                return;
            }
        }
    }
}

/// 命令投递失败的统一收尾（worker 通道已断）：禁用后端，busy 中则按不可用
/// 结束当前回合。所有 send 失败路径共用此语义，不再逐处复制（review C2）。
fn dispatch(app: &mut AppState, commands: &Sender<BackendCommand>, command: BackendCommand) {
    if commands.send(command).is_err() {
        app.backend_available = false;
        app.finish(Err(BackendError::Unavailable), false, None);
    }
}

fn handle_key(app: &mut AppState, key: KeyEvent, commands: &Sender<BackendCommand>) {
    // Ctrl+C：空闲时立即退出；回合进行中第一次按下只打断当前回合，再按一次才退出。
    if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if app.busy && !app.ctrl_c_armed {
            app.ctrl_c_armed = true;
            if let Some(handle) = app.interrupt_handle.as_ref() {
                handle.trigger();
            }
            app.status = app
                .locale
                .text(
                    "正在打断...（再按 Ctrl+C 退出）",
                    "Interrupting... (press Ctrl+C again to exit)",
                )
                .to_string();
            return;
        }
        app.exit_requested = true;
        app.should_quit = true;
        return;
    }
    // Ctrl+D：空闲且输入框为空时退出（shell 约定）；有草稿时不误退。
    if key.code == KeyCode::Char('d')
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !app.busy
        && app.input.is_empty()
    {
        app.exit_requested = true;
        app.should_quit = true;
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o') {
        // 问题待答或其下被审批冻结期间，用量面板快捷键一律无效。
        if app.pending_question.is_some() {
            return;
        }
        app.slash_menu_open = false;
        app.slash_selected = 0;
        app.usage_panel_open = !app.usage_panel_open;
        app.usage_scroll = 0;
        return;
    }
    // 硬打断优先于用量面板；Esc 仅在空闲时关闭面板，忙时必须停下当前回合。
    if key.code == KeyCode::Esc {
        if app.slash_menu_open {
            app.slash_menu_open = false;
            app.slash_selected = 0;
        } else if app.busy {
            if let Some(handle) = app.interrupt_handle.as_ref() {
                handle.trigger();
            }
            app.status = app
                .locale
                .text("正在打断...", "Interrupting...")
                .to_string();
        } else if app.usage_panel_open {
            app.usage_panel_open = false;
        }
        return;
    }
    if key.code == KeyCode::Char('i') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if app.busy {
            if let Some(handle) = app.interrupt_handle.as_ref() {
                handle.trigger();
            }
            app.status = app
                .locale
                .text("正在打断...", "Interrupting...")
                .to_string();
        }
        return;
    }
    // 用量面板是模态视图：打开时接受滚动/翻页/Home 与 Esc 关闭，其他按键一律吞掉，
    // 防止字符输入、回车、Backspace 或会话快捷键在查看面板时改动会话。
    // Ctrl+C / Ctrl+D 与硬打断键在进入这里之前已处理。
    if app.usage_panel_open {
        match key.code {
            KeyCode::Esc => app.usage_panel_open = false,
            KeyCode::Up => app.usage_scroll = app.usage_scroll.saturating_sub(1),
            KeyCode::Down => app.usage_scroll = app.usage_scroll.saturating_add(1),
            KeyCode::PageUp => app.usage_scroll = app.usage_scroll.saturating_sub(8),
            KeyCode::PageDown => app.usage_scroll = app.usage_scroll.saturating_add(8),
            KeyCode::Home => app.usage_scroll = 0,
            _ => {}
        }
        return;
    }
    if app.slash_menu_open {
        let suggestion_count = slash_suggestions(app).len();
        match key.code {
            KeyCode::Up if suggestion_count > 0 => {
                app.slash_selected = if app.slash_selected == 0 {
                    suggestion_count - 1
                } else {
                    app.slash_selected - 1
                };
                return;
            }
            KeyCode::Down if suggestion_count > 0 => {
                app.slash_selected = (app.slash_selected + 1) % suggestion_count;
                return;
            }
            KeyCode::Tab if suggestion_count > 0 => {
                complete_slash_suggestion(app);
                return;
            }
            _ => {}
        }
    }
    // btw 旁路（btw-side-channel）：busy 也可用——插问不干扰主任务；
    // 空输入不发（无问题可问）；命令在 worker 通道排队，主回合结束后处理。
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('b') {
        if !app.backend_available || app.exit_requested {
            return;
        }
        if !app.attachments.is_empty() {
            app.status = app
                .locale
                .text(
                    "旁问不支持图片，请先移除图片。",
                    "Side questions do not support images; remove images first.",
                )
                .to_string();
            return;
        }
        if app.input.trim().is_empty() {
            return;
        }
        let question = std::mem::take(&mut app.input);
        app.messages.push(UiMessage {
            role: MessageRole::BtwQuestion,
            content: question.clone(),
            attachments: Vec::new(),
        });
        dispatch(app, commands, BackendCommand::AskBtw(question));
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
        if !app.backend_available || app.exit_requested {
            return;
        }
        dispatch(app, commands, BackendCommand::BringBackBtw);
        return;
    }
    // 撤回 / 编辑（message-retract-edit）：busy 也可用——活跃 turn 先打断：
    // UI 线程即时 trigger（worker 串行处理命令，动作本身要等回合结束才执行，
    // 只有这里能在回合进行中触到打断标志），再发动作命令排队。
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
        if !app.backend_available || app.exit_requested {
            return;
        }
        if app.busy
            && let Some(handle) = app.interrupt_handle.as_ref()
        {
            handle.trigger();
            app.status = app
                .locale
                .text("正在打断，撤回已排队...", "Interrupting, retract queued...")
                .to_string();
        }
        dispatch(app, commands, BackendCommand::RetractLastUser);
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
        if !app.backend_available
            || app.exit_requested
            || (app.input.trim().is_empty() && app.attachments.is_empty())
        {
            return;
        }
        if !app.attachments.is_empty() && !app.image_input_supported() {
            app.status = app
                .locale
                .text(
                    "当前模型不支持图片输入。",
                    "The current model does not support image input.",
                )
                .to_string();
            return;
        }
        // 编辑 = 用输入框文本替换最近一条 user 消息（新分支新记录，原文永存）。
        // 空输入不发（无可编辑文本）。
        if app.busy
            && let Some(handle) = app.interrupt_handle.as_ref()
        {
            handle.trigger();
            app.status = app
                .locale
                .text("正在打断，编辑已排队...", "Interrupting, edit queued...")
                .to_string();
        }
        let content = std::mem::take(&mut app.input);
        let attachments = std::mem::take(&mut app.attachments);
        dispatch(
            app,
            commands,
            BackendCommand::EditLastUser(UserInput::new(content, attachments)),
        );
        return;
    }
    // 分叉 / 导出：忙时忽略（活跃 turn 不可改历史，ADR-0017 硬语义同口径）；
    // 后端不支持时键位静默（测试 mock 后端走默认 Err 文本，提示不友好，故先探测）。
    if key.modifiers.contains(KeyModifiers::CONTROL) && app.session_actions.is_some() {
        let command = match key.code {
            KeyCode::Char('f') if !app.busy => Some(BackendCommand::ForkLastUser),
            KeyCode::Char('e') if !app.busy => Some(BackendCommand::ExportTranscript),
            // 对话级回溯（conversation-rewind）：忙时忽略，与分叉/导出同闸。
            KeyCode::Char('r') if !app.busy => Some(BackendCommand::Rewind),
            _ => None,
        };
        if let Some(command) = command {
            dispatch(app, commands, command);
        }
        return;
    }
    if app.exit_requested {
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char('y')
        && app.pending_approval.is_none()
    {
        app.copy_last_assistant();
        return;
    }
    // Ctrl+V（Windows/WSL 也可 Alt+V）只触发异步读图，不插入终端传来的控制字符。
    // 审批或问题模态打开时忽略，避免弹窗期间偷偷改动草稿附件。
    if key.code == KeyCode::Char('v')
        && key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        if app.pending_approval.is_some() || app.pending_question.is_some() {
            return;
        }
        app.request_clipboard_image();
        return;
    }

    match key.code {
        KeyCode::Enter => {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                // Shift+Enter 只换行，不触发发送；发送仍由不带修饰的 Enter 负责。
                app.input.push('\n');
                app.slash_menu_open = false;
            } else {
                let command = app
                    .slash_execution_armed
                    .then(|| parse_slash_command(&app.input))
                    .flatten();
                let suggestions = slash_suggestions(app);
                let exact_suggestion = suggestions.iter().any(|suggestion| {
                    suggestion
                        .completion
                        .trim()
                        .eq_ignore_ascii_case(app.input.trim())
                });
                let incomplete_btw = matches!(command, Some(SlashCommand::BtwMissing));
                if app.slash_menu_open
                    && !suggestions.is_empty()
                    && (incomplete_btw || !exact_suggestion)
                {
                    complete_slash_suggestion(app);
                } else {
                    app.slash_menu_open = false;
                    app.slash_selected = 0;
                    app.slash_execution_armed = false;
                    if let Some(command) = command {
                        run_slash_command(app, commands, command);
                    } else if let Some(prompt) = app.submit() {
                        dispatch(app, commands, BackendCommand::Prompt(prompt));
                    }
                }
            }
        }
        KeyCode::Backspace => {
            if app.input.is_empty() && !app.attachments.is_empty() {
                app.attachments.pop();
                app.status = match app.locale {
                    Locale::Zh => format!("已移除图片（剩余 {} 张）", app.attachments.len()),
                    Locale::En => format!("Image removed ({} left)", app.attachments.len()),
                };
            } else {
                app.input.pop();
            }
            if app.input.is_empty() {
                app.slash_execution_armed = false;
            }
            if app.slash_menu_open {
                if slash_suggestions(app).is_empty() {
                    app.slash_menu_open = false;
                    app.slash_selected = 0;
                } else {
                    app.slash_selected = 0;
                }
            }
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            let starts_typed_slash = app.input.is_empty() && character == '/';
            app.input.push(character);
            if starts_typed_slash {
                app.slash_execution_armed = true;
            }
            if app.input.starts_with('/') {
                app.slash_menu_open = true;
                app.slash_selected = 0;
                if slash_suggestions(app).is_empty() {
                    app.slash_menu_open = false;
                }
            } else {
                app.slash_menu_open = false;
                app.slash_selected = 0;
            }
        }
        _ => {}
    }
}

fn render(frame: &mut Frame<'_>, app: &AppState) {
    let area = frame.area();
    let approval_request = app.pending_approval.as_deref();
    let question = approval_request
        .is_none()
        .then_some(app.pending_question.as_ref())
        .flatten();
    let areas = layout_areas(area, app);
    let usage_status = app.usage_store.as_ref().map(|store| store.status());

    render_transcript(frame, areas[1], app);
    if let Some(request) = approval_request {
        render_approval_panel_in(frame, areas[2], request, app.approval_focus, app.locale);
    } else if let Some(form) = question {
        render_question_panel(frame, areas[2], form, app.locale);
    }
    render_input(frame, areas[3], app, composer_has_rule_row(area));
    render_footer(frame, areas[4], app, usage_status.as_ref());
    if app.usage_panel_open {
        // 仅打开用量面板时克隆完整请求账；底栏逐帧只读常量体积摘要。
        let snapshot = app.usage_store.as_ref().map(|store| store.snapshot());
        render_usage_panel_in(
            frame,
            areas[1],
            snapshot.as_ref(),
            app.usage_scroll,
            app.busy,
            app.locale,
        );
    }
}

fn layout_areas(area: Rect, app: &AppState) -> [Rect; 5] {
    let approval_request = app.pending_approval.as_deref();
    let question = approval_request
        .is_none()
        .then_some(app.pending_question.as_ref())
        .flatten();
    let decision_visible = approval_request.is_some() || question.is_some();
    let show_activity = activity_line_visible(app);
    let footer_height = footer_height(area, show_activity);
    let input_height = composer_height(area, app);
    // 去掉常驻顶栏：品牌只出现在空态，目录/分支/模型收进底栏。
    let header_height = 0;
    let decision_height = if approval_request.is_some() {
        approval_panel_height(area, input_height, approval_request, show_activity)
    } else if let Some(form) = question {
        question_panel_height(area, input_height, form, app.locale, show_activity)
    } else {
        0
    };
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(if decision_visible { 0 } else { 1 }),
            Constraint::Length(decision_height),
            Constraint::Length(input_height),
            Constraint::Length(footer_height),
        ])
        .split(area);
    [areas[0], areas[1], areas[2], areas[3], areas[4]]
}

fn question_notice(locale: Locale) -> &'static str {
    locale.text(
        "回答会保存到本地会话并发送给当前模型。",
        "Answers are saved to the local session and sent to the current model.",
    )
}

fn activity_line_visible(app: &AppState) -> bool {
    app.busy && app.activity.current.is_some()
}

fn footer_height(area: Rect, show_activity: bool) -> u16 {
    if area.height >= 10 && area.width >= 40 {
        if show_activity && area.height >= 12 {
            3
        } else {
            2
        }
    } else if area.height >= 6 && area.width >= 18 {
        1
    } else {
        0
    }
}

fn content_indent(width: u16) -> u16 {
    if width >= 8 { 2 } else { 0 }
}

fn content_width(width: u16) -> u16 {
    width.saturating_sub(content_indent(width)).max(1)
}

fn question_content_rows(width: u16, form: &QuestionForm, locale: Locale) -> usize {
    let question = form.current_question();
    let prompt_rows = wrapped_rows(&question.question, width);
    let policy_rows = wrapped_rows(&question_policy_text(form, locale), width);
    let notice_rows = wrapped_rows(question_notice(locale), width);
    prompt_rows
        .saturating_add(question.options.len())
        .saturating_add(1) // Other
        .saturating_add(policy_rows)
        .saturating_add(notice_rows)
}

fn question_panel_height(
    area: Rect,
    input_height: u16,
    form: &QuestionForm,
    locale: Locale,
    show_activity: bool,
) -> u16 {
    let available = area
        .height
        .saturating_sub(input_height.saturating_add(footer_height(area, show_activity)));
    let content_rows = question_content_rows(content_width(area.width), form, locale);
    let required = u16::try_from(content_rows.saturating_add(2)).unwrap_or(u16::MAX); // 标题 + 控制行
    required.min(available)
}

fn question_policy_text(form: &QuestionForm, locale: Locale) -> String {
    match form.policy.mode {
        UserQuestionWaitMode::WaitForever => locale
            .text(
                "等待策略：永久等待（未启用超时）",
                "Wait policy: wait forever (timeout disabled)",
            )
            .to_string(),
        UserQuestionWaitMode::RecommendedAfterTimeout => {
            let remaining = form.remaining_at(Instant::now());
            let seconds = if remaining.is_zero() {
                0
            } else {
                remaining
                    .as_secs()
                    .saturating_add(u64::from(remaining.subsec_nanos() > 0))
            };
            match locale {
                Locale::Zh => format!(
                    "等待策略：超时后采用推荐项；剩余 {:02}:{:02}",
                    seconds / 60,
                    seconds % 60
                ),
                Locale::En => format!(
                    "Wait policy: use recommended on timeout; {:02}:{:02} remaining",
                    seconds / 60,
                    seconds % 60
                ),
            }
        }
    }
}

fn question_confirm_label(locale: Locale, is_last: bool) -> &'static str {
    if is_last {
        locale.text("提交", "Submit")
    } else {
        locale.text("确认", "Confirm")
    }
}

fn question_cancel_label(locale: Locale) -> &'static str {
    locale.text("取消", "Cancel")
}

fn render_question_panel(frame: &mut Frame<'_>, area: Rect, form: &QuestionForm, locale: Locale) {
    if area.height == 0 {
        return;
    }
    let question = form.current_question();
    let total = form.request.questions.len();
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "▌ ",
                Style::default()
                    .fg(paint(BRAND_ACCENT))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                match locale {
                    Locale::Zh => format!("问题 {}/{}", form.current + 1, total),
                    Locale::En => format!("Question {}/{}", form.current + 1, total),
                },
                Style::default()
                    .fg(paint(BRAND_ACCENT))
                    .add_modifier(Modifier::BOLD),
            ),
        ])),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );

    let geometry = question_geometry_in(area, form, locale);
    let content = geometry.content;
    let content_bottom = content.y.saturating_add(content.height);
    let focused_style = Style::default()
        .fg(paint(BRAND_ACCENT))
        .add_modifier(Modifier::BOLD);
    let normal_style = Style::default();

    if geometry.prompt_height > 0 {
        let prompt: Vec<Line<'_>> =
            wrap_to_width(&question.question, usize::from(content.width.max(1)))
                .into_iter()
                .map(Line::from)
                .collect();
        frame.render_widget(
            Paragraph::new(prompt),
            Rect {
                x: content.x,
                y: content.y,
                width: content.width,
                height: geometry.prompt_height,
            },
        );
    }
    for (rect, index) in &geometry.option_rows {
        let Some(option) = question.options.get(*index) else {
            continue;
        };
        let selected = form.selected.get(*index).copied().unwrap_or(false);
        let focused = form.focus == QuestionFocus::Fields && form.cursor == *index;
        let recommended = question
            .recommended
            .as_ref()
            .is_some_and(|ids| ids.iter().any(|id| id == &option.id));
        let line = format!(
            "{}[{}] {}{}",
            if focused { "> " } else { "  " },
            if selected { "x" } else { " " },
            option.label,
            if recommended {
                locale.text("（推荐）", " (recommended)")
            } else {
                ""
            }
        );
        let style = if focused { focused_style } else { normal_style };
        frame.render_widget(Paragraph::new(Span::styled(line, style)), *rect);
    }
    if let Some(rect) = geometry.other_row {
        let focused = form.focus == QuestionFocus::Fields && form.cursor == question.options.len();
        let has_text = !form.other.trim().is_empty();
        let shown = if form.other.is_empty() {
            locale.text("<输入回答>", "<type answer>")
        } else {
            form.other.as_str()
        };
        let line = match locale {
            Locale::Zh => format!(
                "{}[{}] 其他：{shown}",
                if focused { "> " } else { "  " },
                if has_text { "x" } else { " " }
            ),
            Locale::En => format!(
                "{}[{}] Other: {shown}",
                if focused { "> " } else { "  " },
                if has_text { "x" } else { " " }
            ),
        };
        let style = if focused { focused_style } else { normal_style };
        frame.render_widget(Paragraph::new(Span::styled(line, style)), rect);
    }

    let meta_start = content
        .y
        .saturating_add(geometry.prompt_height)
        .saturating_add(u16::try_from(question.options.len()).unwrap_or(u16::MAX))
        .saturating_add(1);
    let policy_text = question_policy_text(form, locale);
    let policy_rows = wrapped_rows(&policy_text, content.width);
    if meta_start < content_bottom {
        let policy: Vec<Line<'_>> = wrap_to_width(&policy_text, usize::from(content.width.max(1)))
            .into_iter()
            .map(|row| {
                Line::from(Span::styled(
                    row,
                    Style::default().fg(paint(Color::DarkGray)),
                ))
            })
            .collect();
        frame.render_widget(
            Paragraph::new(policy),
            Rect {
                x: content.x,
                y: meta_start,
                width: content.width,
                height: u16::try_from(policy_rows)
                    .unwrap_or(u16::MAX)
                    .min(content_bottom.saturating_sub(meta_start)),
            },
        );
    }
    let notice_start = meta_start.saturating_add(u16::try_from(policy_rows).unwrap_or(u16::MAX));
    if notice_start < content_bottom {
        let notice: Vec<Line<'_>> =
            wrap_to_width(question_notice(locale), usize::from(content.width.max(1)))
                .into_iter()
                .map(|row| {
                    Line::from(Span::styled(
                        row,
                        Style::default().fg(paint(Color::DarkGray)),
                    ))
                })
                .collect();
        frame.render_widget(
            Paragraph::new(notice),
            Rect {
                x: content.x,
                y: notice_start,
                width: content.width,
                height: content_bottom.saturating_sub(notice_start),
            },
        );
    }

    if let Some(confirm_rect) = geometry.confirm
        && area.width > 0
    {
        let confirm_label = question_confirm_label(locale, form.is_last_question());
        let confirm_style = if form.focus == QuestionFocus::Confirm {
            focused_style
        } else {
            Style::default().fg(paint(BRAND_ACCENT))
        };
        let cancel_style = if form.focus == QuestionFocus::Cancel {
            focused_style
        } else {
            Style::default().fg(paint(Color::Gray))
        };
        let confirm_text = format!(
            "{}{confirm_label}",
            if form.focus == QuestionFocus::Confirm {
                "> "
            } else {
                "  "
            }
        );
        let cancel_text = format!(
            "{}{}",
            if form.focus == QuestionFocus::Cancel {
                "> "
            } else {
                "  "
            },
            question_cancel_label(locale)
        );
        let controls = Rect::new(area.x, confirm_rect.y, area.width, 1);
        let leading = usize::from(confirm_rect.x.saturating_sub(controls.x));
        let line = Line::from(vec![
            Span::raw(" ".repeat(leading)),
            Span::styled(confirm_text, confirm_style),
            Span::raw("  "),
            Span::styled(cancel_text, cancel_style),
        ]);
        frame.render_widget(Paragraph::new(line), controls);
    }
}

fn request_row_count(request: &str, width: u16) -> usize {
    wrapped_rows(request, width)
}

fn approval_panel_height(
    area: Rect,
    input_height: u16,
    request: Option<&str>,
    show_activity: bool,
) -> u16 {
    let Some(request) = request else {
        return 0;
    };
    let available = area
        .height
        .saturating_sub(input_height.saturating_add(footer_height(area, show_activity)));
    let request_rows = request_row_count(request, content_width(area.width));
    let required_height = u16::try_from(request_rows.saturating_add(2)).unwrap_or(u16::MAX);
    required_height.min(available)
}

fn approval_action_row(area: Rect) -> Option<Rect> {
    (area.height >= 2).then_some(Rect {
        x: area.x,
        y: area.y.saturating_add(area.height.saturating_sub(1)),
        width: area.width,
        height: 1,
    })
}

fn display_width(text: &str) -> u16 {
    u16::try_from(Line::from(text).width()).unwrap_or(u16::MAX)
}

fn approval_button_width(locale: Locale) -> u16 {
    // 两个按钮共用宽度，取较长文案；前缀 2 列 + 文案宽度 + 尾部 1 列。
    let label = display_width(locale.text("拒绝", "Deny"))
        .max(display_width(locale.text("批准", "Approve")));
    3u16.saturating_add(label)
}

fn approval_action_regions_in(area: Rect, locale: Locale) -> (Rect, Rect) {
    let button_width = approval_button_width(locale);
    const GAP: u16 = 1;
    let full_width = button_width.saturating_mul(2).saturating_add(GAP);
    let row_width = area.width.min(full_width);
    let row_x = area
        .x
        .saturating_add(area.width.saturating_sub(row_width) / 2);
    let deny_width = row_width.min(button_width);
    let approve_width = row_width
        .saturating_sub(button_width + GAP)
        .min(button_width);
    (
        Rect {
            x: row_x,
            y: area.y,
            width: deny_width,
            height: area.height,
        },
        Rect {
            x: row_x.saturating_add(button_width + GAP),
            y: area.y,
            width: approve_width,
            height: area.height,
        },
    )
}

#[cfg(test)]
fn approval_action_regions(area: Rect) -> (Rect, Rect) {
    approval_action_regions_in(area, Locale::Zh)
}

fn render_approval_panel_in(
    frame: &mut Frame<'_>,
    area: Rect,
    request: &str,
    focus: ApprovalFocus,
    locale: Locale,
) {
    if area.height == 0 {
        return;
    }
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                "▌ ",
                Style::default()
                    .fg(paint(Color::Yellow))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                locale.text("批准请求", "Approval required"),
                Style::default()
                    .fg(paint(Color::Yellow))
                    .add_modifier(Modifier::BOLD),
            ),
        ])),
        Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        },
    );

    let action_area = approval_action_row(area);
    let action_height = u16::from(action_area.is_some());
    let indent = content_indent(area.width);
    let request_area = Rect {
        x: area.x.saturating_add(indent),
        y: area.y.saturating_add(1),
        width: area.width.saturating_sub(indent),
        height: area.height.saturating_sub(1 + action_height),
    };
    if request_area.height > 0 {
        let request_lines: Vec<Line<'_>> =
            wrap_to_width(request, usize::from(request_area.width.max(1)))
                .into_iter()
                .map(Line::from)
                .collect();
        frame.render_widget(Paragraph::new(request_lines), request_area);
    }
    if let Some(action_area) = action_area {
        let focused_style = Style::default()
            .fg(paint(Color::Black))
            .bg(paint(Color::Yellow))
            .add_modifier(Modifier::BOLD);
        let normal_style = Style::default().fg(paint(Color::Yellow));
        let deny_label = locale.text("拒绝", "Deny");
        let approve_label = locale.text("批准", "Approve");
        let deny = format!(
            "{}{deny_label} ",
            if focus == ApprovalFocus::Deny {
                "> "
            } else {
                "  "
            }
        );
        let approve = format!(
            "{}{approve_label} ",
            if focus == ApprovalFocus::Approve {
                "> "
            } else {
                "  "
            }
        );
        let actions = Line::from(vec![
            Span::styled(
                deny,
                if focus == ApprovalFocus::Deny {
                    focused_style
                } else {
                    normal_style
                },
            ),
            Span::raw(" "),
            Span::styled(
                approve,
                if focus == ApprovalFocus::Approve {
                    focused_style
                } else {
                    normal_style
                },
            ),
        ]);
        frame.render_widget(
            Paragraph::new(actions).alignment(HorizontalAlignment::Center),
            action_area,
        );
    }
}

fn point_in_rect(rect: Rect, column: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

const BRAND_ACCENT: Color = Color::LightBlue;

/// 直接读取 `.git/HEAD`，避免每帧或每次重绘启动 git 子进程。
/// 从 workspace 向上查找仓库根，兼容从仓库子目录启动与 worktree 的 `gitdir:` 文件。
fn read_git_branch(workspace: &Path, locale: Locale) -> Option<String> {
    let mut current = Some(workspace);
    while let Some(directory) = current {
        let dot_git = directory.join(".git");
        let git_dir = if dot_git.is_dir() {
            Some(dot_git)
        } else if dot_git.is_file() {
            let content = std::fs::read_to_string(&dot_git).ok()?;
            let target = content.trim().strip_prefix("gitdir:")?.trim();
            let path = Path::new(target);
            Some(if path.is_absolute() {
                path.to_path_buf()
            } else {
                directory.join(path)
            })
        } else {
            None
        };
        if let Some(git_dir) = git_dir {
            let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
            return parse_git_head(&head, locale);
        }
        current = directory.parent();
    }
    None
}

fn parse_git_head(head: &str, locale: Locale) -> Option<String> {
    let head = head.trim();
    if let Some(reference) = head.strip_prefix("ref: ") {
        let reference = reference.trim();
        return Some(
            reference
                .strip_prefix("refs/heads/")
                .unwrap_or(reference)
                .to_string(),
        );
    }
    let short = head.get(..head.len().min(7))?;
    (!short.is_empty()).then(|| format!("{}{short}", locale.text("分离@", "detached@")))
}

fn display_workspace(workspace: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if let Ok(relative) = workspace.strip_prefix(&home) {
            return if relative.as_os_str().is_empty() {
                "~".to_string()
            } else {
                format!("~/{}", relative.display())
            };
        }
    }
    workspace.display().to_string()
}

/// 输入区平时是细线 + 单行编辑器；空间不足时只保留单行。
const MAX_INPUT_ROWS: u16 = 5;

fn input_row_count(input: &str) -> u16 {
    u16::try_from(input.split('\n').count())
        .unwrap_or(u16::MAX)
        .max(1)
}

fn composer_has_rule_row(area: Rect) -> bool {
    area.height >= 9 && area.width >= 30
}

fn composer_height(area: Rect, app: &AppState) -> u16 {
    if area.height < 2 {
        return 0;
    }
    let base: u16 = if composer_has_rule_row(area) { 2 } else { 1 };
    let rows = input_row_count(&app.input).min(MAX_INPUT_ROWS);
    let attachment_rows = u16::from(!app.attachments.is_empty());
    let slash_rows =
        u16::try_from(slash_suggestions(app).len().min(MAX_SLASH_MENU_ROWS)).unwrap_or(u16::MAX);
    let desired = base
        .saturating_add(rows.saturating_sub(1))
        .saturating_add(attachment_rows)
        .saturating_add(slash_rows);
    // 至少给对话区留一行，避免多行输入把转录内容完全挤掉。
    let max_height = area
        .height
        .saturating_sub(footer_height(area, activity_line_visible(app)).saturating_add(1))
        .max(1);
    desired.min(max_height)
}

fn text_width(text: &str) -> usize {
    Span::raw(text).width()
}

fn wrap_to_width(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut rows = Vec::new();
    for logical in text.split('\n') {
        let mut current = String::new();
        let mut used = 0usize;
        for ch in logical.chars() {
            let mut buf = [0u8; 4];
            let char_width = text_width(ch.encode_utf8(&mut buf));
            if used > 0 && used.saturating_add(char_width) > width {
                rows.push(std::mem::take(&mut current));
                used = 0;
            }
            current.push(ch);
            used = used.saturating_add(char_width);
        }
        rows.push(current);
    }
    rows
}

const USER_MESSAGE_BG: Color = Color::Rgb(32, 48, 68);
const USER_MESSAGE_FG: Color = Color::Rgb(228, 236, 246);
const MAX_SLASH_MENU_ROWS: usize = 3;

fn user_message_style() -> Style {
    Style::default()
        .fg(paint(USER_MESSAGE_FG))
        .bg(paint(USER_MESSAGE_BG))
}

fn section_line_in(label: &'static str, value: String, width: usize) -> Vec<Line<'static>> {
    let prefix = format!("  [{label}] ");
    let prefix_width = text_width(&prefix);
    let value_width = width.saturating_sub(prefix_width).max(1);
    let rows = wrap_to_width(&value, value_width);
    let mut lines = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        if index == 0 {
            lines.push(Line::from(vec![
                Span::styled(prefix.clone(), Style::default().fg(paint(Color::DarkGray))),
                Span::styled(row, Style::default().fg(paint(Color::Gray))),
            ]));
        } else {
            lines.push(Line::from(Span::styled(
                format!("{}{row}", " ".repeat(prefix_width)),
                Style::default().fg(paint(Color::Gray)),
            )));
        }
    }
    lines
}

fn resource_summary_lines(app: &AppState, width: usize) -> Vec<Line<'static>> {
    let Some(info) = app.session_info.as_ref() else {
        return Vec::new();
    };
    let locale = app.locale;
    let resources = &info.resources;
    let mut lines = Vec::new();
    let mut context = resources.project_instructions.clone();
    if resources.memory {
        context.push(locale.text("记忆", "memory").to_string());
    }
    if resources.trace {
        context.push(locale.text("跟踪", "trace").to_string());
    }
    if !context.is_empty() {
        lines.extend(section_line_in(
            locale.text("上下文", "Context"),
            context.join(" · "),
            width,
        ));
    }
    if !resources.skills.is_empty() {
        lines.extend(section_line_in(
            locale.text("技能", "Skills"),
            resources.skills.join(" · "),
            width,
        ));
    }
    let mut extensions = resources.mcp_servers.clone();
    if let Some(lsp) = resources.lsp.as_ref() {
        extensions.push(format!("LSP {lsp}"));
    }
    if resources.hooks > 0 {
        extensions.push(format!(
            "{}{}",
            resources.hooks,
            locale.text(" 个钩子", " hooks")
        ));
    }
    if !extensions.is_empty() {
        lines.extend(section_line_in(
            locale.text("扩展", "Extensions"),
            extensions.join(" · "),
            width,
        ));
    }
    lines
}

fn render_transcript(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let mut transcript = Vec::new();
    let width = usize::from(area.width.max(1));
    for message in &app.messages {
        match message.role {
            MessageRole::User => {
                transcript.push(Line::from(""));
                let inner = width.saturating_sub(2).max(1);
                let mut body = String::new();
                if !message.attachments.is_empty() {
                    body.push_str(&attachment_summary(&message.attachments, app.locale));
                    if !message.content.is_empty() {
                        body.push('\n');
                    }
                }
                body.push_str(&message.content);
                for row in wrap_to_width(&body, inner) {
                    let used = text_width(&row);
                    let pad = width.saturating_sub(used.saturating_add(1));
                    transcript.push(Line::from(Span::styled(
                        format!(" {row}{}", " ".repeat(pad)),
                        user_message_style(),
                    )));
                }
            }
            MessageRole::Assistant => {
                transcript.push(Line::from(""));
                let inner = width.saturating_sub(2).max(1);
                for row in wrap_to_width(&message.content, inner) {
                    transcript.push(Line::from(Span::styled(
                        format!("  {row}"),
                        Style::default(),
                    )));
                }
            }
            role => {
                transcript.push(Line::from(""));
                let role_style = Style::default()
                    .fg(role.color())
                    .add_modifier(Modifier::BOLD);
                let bar = matches!(role, MessageRole::Queued | MessageRole::BtwQuestion);
                let mut header = Vec::new();
                if bar {
                    header.push(Span::styled("▌ ", role_style));
                } else {
                    header.push(Span::raw("  "));
                }
                header.push(Span::styled(format!("{} ", role.icon()), role_style));
                header.push(Span::styled(role.label_in(app.locale), role_style));
                transcript.push(Line::from(header));
                let content_style = role.content_style();
                let inner = width.saturating_sub(3).max(1);
                if !message.attachments.is_empty() {
                    let summary = attachment_summary(&message.attachments, app.locale);
                    transcript.extend(wrap_to_width(&summary, inner).into_iter().map(|line| {
                        Line::from(Span::styled(
                            format!("   {line}"),
                            Style::default().fg(paint(Color::DarkGray)),
                        ))
                    }));
                }
                transcript.extend(
                    wrap_to_width(&message.content, inner)
                        .into_iter()
                        .map(|line| Line::from(Span::styled(format!("   {line}"), content_style))),
                );
            }
        }
    }
    if let Some(summary) = app.turn_summary.as_deref()
        && !app.messages.is_empty()
    {
        transcript.push(Line::from(""));
        let inner = width.saturating_sub(4).max(1);
        for row in wrap_to_width(summary, inner) {
            transcript.push(Line::from(Span::styled(
                format!("  · {row}"),
                Style::default().fg(paint(Color::DarkGray)),
            )));
        }
    }
    if app.messages.is_empty() {
        if area.height >= 6 {
            let mut hero = vec![
                Line::from(vec![
                    Span::styled(
                        "  ◆ ",
                        Style::default()
                            .fg(paint(BRAND_ACCENT))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "dilu",
                        Style::default()
                            .fg(paint(Color::White))
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(Span::styled(
                    app.locale
                        .text("    终端 AI 编程助手", "    Terminal AI coding assistant"),
                    Style::default().fg(paint(Color::DarkGray)),
                )),
            ];
            let resources = resource_summary_lines(app, width);
            if !resources.is_empty() {
                hero.push(Line::from(""));
                hero.extend(resources);
            }
            transcript = hero;
        } else {
            transcript = Vec::new();
        }
    }
    let content_height = usize::from(area.height);
    // 所有正文都已按可视宽度预换行，行数即真实显示行数，滚动可精确停在最新内容。
    let scroll = u16::try_from(transcript.len().saturating_sub(content_height)).unwrap_or(u16::MAX);
    let paragraph = Paragraph::new(transcript);
    frame.render_widget(paragraph.scroll((scroll, 0)), area);
}

fn has_assistant_response(app: &AppState) -> bool {
    app.messages
        .iter()
        .any(|message| message.role == MessageRole::Assistant)
}

fn format_image_size(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn attachment_summary(attachments: &[ImageAttachment], locale: Locale) -> String {
    let label = locale.text("图片", "Image");
    attachments
        .iter()
        .enumerate()
        .map(|(index, attachment)| {
            let format = attachment
                .media_type
                .rsplit('/')
                .next()
                .unwrap_or(&attachment.media_type)
                .to_ascii_uppercase();
            format!(
                "{label} {}: {} {}",
                index + 1,
                format,
                format_image_size(attachment.data.len())
            )
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

fn truncate_to_width(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text_width(text) <= width {
        return text.to_string();
    }
    let mut result = String::new();
    let mut used = 0usize;
    for character in text.chars() {
        let mut buf = [0u8; 4];
        let char_width = text_width(character.encode_utf8(&mut buf));
        if used.saturating_add(char_width) >= width {
            break;
        }
        result.push(character);
        used = used.saturating_add(char_width);
    }
    result.push('…');
    result
}

fn render_input(frame: &mut Frame<'_>, area: Rect, app: &AppState, reserve_rule_row: bool) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let accent = if app.busy || app.pending_approval.is_some() {
        paint(Color::Yellow)
    } else {
        paint(BRAND_ACCENT)
    };
    let field_offset = u16::from(reserve_rule_row);
    if reserve_rule_row && has_assistant_response(app) {
        let rule = "─".repeat(usize::from(area.width));
        frame.render_widget(
            Paragraph::new(Span::styled(
                rule,
                Style::default().fg(paint(Color::DarkGray)),
            )),
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: 1,
            },
        );
    }
    let mut field_y = area.y.saturating_add(field_offset);
    let mut field_height = area
        .height
        .saturating_sub(field_offset)
        .max(1)
        .min(area.height);
    let suggestions = slash_suggestions(app);
    let required_field_rows = 1 + usize::from(!app.attachments.is_empty());
    let menu_rows = suggestions
        .len()
        .min(MAX_SLASH_MENU_ROWS)
        .min(usize::from(field_height).saturating_sub(required_field_rows));
    if menu_rows > 0 {
        let last_start = suggestions.len().saturating_sub(menu_rows);
        let first = app
            .slash_selected
            .saturating_sub(menu_rows.saturating_sub(1))
            .min(last_start);
        for offset in 0..menu_rows {
            let index = first + offset;
            let suggestion = suggestions[index];
            let selected = index == app.slash_selected;
            let marker = if selected { "›" } else { " " };
            let description = app
                .locale
                .text(suggestion.description_zh, suggestion.description_en);
            let text = truncate_to_width(
                &format!(" {marker} {}  {description}", suggestion.label),
                usize::from(area.width),
            );
            let style = if selected {
                Style::default()
                    .fg(paint(BRAND_ACCENT))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(paint(Color::DarkGray))
            };
            frame.render_widget(
                Paragraph::new(Span::styled(text, style)),
                Rect {
                    x: area.x,
                    y: field_y.saturating_add(u16::try_from(offset).unwrap_or(u16::MAX)),
                    width: area.width,
                    height: 1,
                },
            );
        }
        let consumed = u16::try_from(menu_rows).unwrap_or(u16::MAX);
        field_y = field_y.saturating_add(consumed);
        field_height = field_height.saturating_sub(consumed);
    }
    if !app.attachments.is_empty() && field_height > 1 {
        let summary = attachment_summary(&app.attachments, app.locale);
        let summary = truncate_to_width(&summary, usize::from(area.width));
        frame.render_widget(
            Paragraph::new(Span::styled(
                summary,
                Style::default().fg(paint(Color::DarkGray)),
            )),
            Rect {
                x: area.x,
                y: field_y,
                width: area.width,
                height: 1,
            },
        );
        field_y = field_y.saturating_add(1);
        field_height = field_height.saturating_sub(1);
    }
    let (field_x, field_width) = if area.width >= 6 {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    "❯ ",
                    Style::default().fg(accent).add_modifier(Modifier::BOLD),
                ),
            ])),
            Rect {
                x: area.x,
                y: field_y,
                width: 4,
                height: 1,
            },
        );
        (area.x.saturating_add(4), area.width.saturating_sub(4))
    } else {
        (area.x, area.width)
    };
    let lines: Vec<&str> = app.input.split('\n').collect();
    let visible = usize::from(field_height);
    let start = lines.len().saturating_sub(visible);
    let input_style = if app.input.is_empty() {
        Style::default().fg(paint(Color::DarkGray))
    } else {
        Style::default()
    };
    for (offset, line) in lines[start..].iter().enumerate() {
        let is_last = start + offset + 1 == lines.len();
        let mut content = (*line).to_string();
        if is_last {
            if app.input.is_empty() {
                if field_width >= 1 {
                    content.push('▏');
                }
            } else if field_width >= 2 {
                content.push('▏');
            }
        }
        let scroll = if is_last && field_width > 0 {
            u16::try_from(
                Line::from(content.as_str())
                    .width()
                    .saturating_sub(usize::from(field_width)),
            )
            .unwrap_or(u16::MAX)
        } else {
            0
        };
        frame.render_widget(
            Paragraph::new(Span::styled(content, input_style)).scroll((0, scroll)),
            Rect {
                x: field_x,
                y: field_y.saturating_add(u16::try_from(offset).unwrap_or(u16::MAX)),
                width: field_width,
                height: 1,
            },
        );
    }
}

fn compact_count(value: u64) -> String {
    if value < 1_000 {
        value.to_string()
    } else if value < 1_000_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else if value < 1_000_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else {
        format!("{:.1}B", value as f64 / 1_000_000_000.0)
    }
}

fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if seconds < 60.0 {
        format!("{seconds:.1}s")
    } else {
        let total = elapsed.as_secs();
        format!("{}m{:02}s", total / 60, total % 60)
    }
}

fn format_context_percent(ratio: f64) -> String {
    let percent = ratio.max(0.0) * 100.0;
    if percent >= 10.0 {
        format!("{percent:.0}%")
    } else {
        format!("{percent:.1}%")
    }
}

fn context_bar(ratio: f64) -> (String, Color) {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = ((clamped * 5.0).round() as usize).min(5);
    let color = if ratio >= 0.9 {
        paint(Color::Red)
    } else if ratio >= 0.7 {
        paint(Color::Yellow)
    } else {
        paint(Color::Green)
    };
    (
        format!("{}{}", "█".repeat(filled), "░".repeat(5 - filled)),
        color,
    )
}

fn context_metric_spans(
    status: Option<&UsageStatus>,
    locale: Locale,
    compact_exact: bool,
) -> Vec<Span<'static>> {
    let Some(status) = status else {
        return Vec::new();
    };
    if status.latest_input_window_ratio.is_none() && status.latest_context_window.is_none() {
        return Vec::new();
    }
    let label = locale.text("上下文", "Ctx");
    let mut spans = vec![Span::styled(
        format!("{label} "),
        Style::default().fg(paint(Color::DarkGray)),
    )];
    if let Some(ratio) = status.latest_input_window_ratio {
        let (bar, color) = context_bar(ratio);
        spans.push(Span::styled(
            format_context_percent(ratio),
            Style::default().fg(color),
        ));
        spans.push(Span::raw(" "));
        spans.push(Span::styled(bar, Style::default().fg(color)));
        if !compact_exact && let Some(window) = status.latest_context_window {
            let used = status
                .latest_input_tokens
                .unwrap_or_else(|| (ratio.max(0.0) * f64::from(window)).round() as u64);
            spans.push(Span::styled(
                format!(
                    " {}/{}",
                    compact_count(used),
                    compact_count(u64::from(window))
                ),
                Style::default().fg(paint(Color::Gray)),
            ));
        }
    } else if let Some(window) = status.latest_context_window {
        spans.push(Span::styled(
            compact_count(u64::from(window)),
            Style::default().fg(paint(Color::Gray)),
        ));
    }
    spans
}

fn status_metric_spans_in(
    status: Option<&UsageStatus>,
    locale: Locale,
    mode: TuiStatusMode,
    compact_exact: bool,
) -> Vec<Span<'static>> {
    let metric = |label: &'static str, value: String| -> Vec<Span<'static>> {
        vec![
            Span::styled(
                format!("{label} "),
                Style::default().fg(paint(Color::DarkGray)),
            ),
            Span::styled(value, Style::default().fg(paint(Color::Gray))),
        ]
    };
    let mut pieces: Vec<Vec<Span<'static>>> = Vec::new();
    let context = context_metric_spans(status, locale, compact_exact);
    if !context.is_empty() {
        pieces.push(context);
    }
    if mode != TuiStatusMode::Minimal {
        let input = status.and_then(|status| status.input_tokens);
        let output = status.and_then(|status| status.output_tokens);
        let cache = status
            .and_then(|status| status.latest_cache_read_ratio)
            .map(format_context_percent);
        let reasoning = status.and_then(|status| status.reasoning_tokens);
        let speed = status.and_then(|status| status.latest_output_tokens_per_second);
        if let Some(input) = input {
            pieces.push(metric(locale.text("输入", "In"), compact_count(input)));
        }
        if let Some(output) = output {
            pieces.push(metric(locale.text("输出", "Out"), compact_count(output)));
        }
        if let Some(cache) = cache {
            pieces.push(metric(locale.text("缓存命中", "Cache hit"), cache));
        }
        if mode == TuiStatusMode::Full
            && let Some(reasoning) = reasoning
        {
            pieces.push(metric(
                locale.text("思考", "Reason"),
                compact_count(reasoning),
            ));
        }
        if let Some(speed) = speed {
            pieces.push(metric(
                locale.text("请求均速", "Avg"),
                format!("{speed:.1} tok/s"),
            ));
        }
    }
    let mut spans = Vec::new();
    for (index, piece) in pieces.into_iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled(
                " · ",
                Style::default().fg(paint(Color::DarkGray)),
            ));
        }
        spans.extend(piece);
    }
    spans
}

fn status_model_spans_in(app: &AppState) -> Vec<Span<'static>> {
    let model = app
        .session_info
        .as_ref()
        .map(|info| info.model.clone())
        .unwrap_or_else(|| app.locale.text("未提供", "not provided").to_string());
    vec![
        Span::styled(
            "◆ ",
            Style::default()
                .fg(paint(BRAND_ACCENT))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            model,
            Style::default()
                .fg(paint(Color::White))
                .add_modifier(Modifier::BOLD),
        ),
    ]
}

fn status_left_spans_in(app: &AppState) -> Vec<Span<'static>> {
    let (dot, dot_color) = if app.exit_requested {
        ("○", paint(Color::DarkGray))
    } else if !app.backend_available {
        ("●", paint(Color::Red))
    } else if app.pending_approval.is_some() || app.busy {
        ("●", paint(Color::Yellow))
    } else {
        ("●", paint(Color::Green))
    };
    let workspace = app
        .session_info
        .as_ref()
        .map(|info| display_workspace(&info.workspace));
    let mut spans = vec![
        Span::styled(dot, Style::default().fg(dot_color)),
        Span::raw(" "),
        Span::styled(
            app.status.clone(),
            Style::default()
                .fg(if app.busy {
                    paint(Color::Yellow)
                } else {
                    paint(Color::Gray)
                })
                .add_modifier(Modifier::BOLD),
        ),
    ];
    if app.busy
        && let Some(started) = app.turn_started_at
    {
        spans.push(Span::styled(
            format!(" {}", format_elapsed(started.elapsed())),
            Style::default().fg(paint(Color::DarkGray)),
        ));
    }
    if let Some(workspace) = workspace {
        spans.push(Span::styled(
            "  ·  ",
            Style::default().fg(paint(Color::DarkGray)),
        ));
        spans.push(Span::styled(
            workspace,
            Style::default().fg(paint(Color::Gray)),
        ));
    }
    if let Some(branch) = app.branch.clone() {
        spans.push(Span::styled(
            "  ·  ",
            Style::default().fg(paint(Color::DarkGray)),
        ));
        spans.push(Span::styled(
            branch,
            Style::default().fg(paint(Color::Green)),
        ));
        if app.git_state.dirty {
            spans.push(Span::styled("*", Style::default().fg(paint(Color::Yellow))));
        }
        if app.git_state.ahead > 0 {
            spans.push(Span::styled(
                format!(" ↑{}", app.git_state.ahead),
                Style::default().fg(paint(Color::Cyan)),
            ));
        }
        if app.git_state.behind > 0 {
            spans.push(Span::styled(
                format!(" ↓{}", app.git_state.behind),
                Style::default().fg(paint(Color::Cyan)),
            ));
        }
    }
    spans
}

fn footer_hints_in(app: &AppState) -> &'static str {
    let locale = app.locale;
    if app.exit_requested {
        locale.text(
            "正在完成当前回合并退出...",
            "Finishing the current turn and exiting...",
        )
    } else if app.pending_approval.is_some() {
        locale.text("y 批准 · n / Esc 拒绝", "y approve · n / Esc deny")
    } else if app.usage_panel_open && app.busy {
        locale.text(
            "Esc 打断 · Ctrl+O 关闭 · 方向键滚动",
            "Esc interrupt · Ctrl+O close · arrows scroll",
        )
    } else if app.usage_panel_open {
        locale.text(
            "Ctrl+O / Esc 关闭 · 方向键滚动",
            "Ctrl+O / Esc close · arrows scroll",
        )
    } else if app.busy {
        locale.text(
            "Esc 打断 · Ctrl+C 打断 / 退出 · Enter 排队 · Ctrl+O 用量",
            "Esc interrupt · Ctrl+C interrupt / exit · Enter queue · Ctrl+O usage",
        )
    } else {
        locale.text(
            "Enter 发送 · Ctrl+C 退出 · Ctrl+O 用量 · Ctrl+D 退出",
            "Enter send · Ctrl+C exit · Ctrl+O usage · Ctrl+D exit",
        )
    }
}

fn footer_hint_short_in(app: &AppState) -> &'static str {
    let locale = app.locale;
    if app.exit_requested {
        locale.text("正在退出...", "Exiting...")
    } else if app.pending_approval.is_some() {
        locale.text("y 批准 · n 拒绝", "y approve · n deny")
    } else if app.usage_panel_open {
        locale.text("Esc 关闭", "Esc close")
    } else if app.busy {
        locale.text("Esc 打断 · Enter 排队", "Esc interrupt · Enter queue")
    } else {
        locale.text("Enter 发送 · Ctrl+O 用量", "Enter send · Ctrl+O usage")
    }
}

fn footer_hints_visible(app: &AppState) -> bool {
    app.exit_requested || app.pending_approval.is_some() || app.usage_panel_open || app.busy
}

fn activity_spans_in(app: &AppState) -> Vec<Span<'static>> {
    let Some(current) = app.activity.current.as_ref() else {
        return Vec::new();
    };
    vec![
        Span::styled("  ▸ ", Style::default().fg(paint(Color::Yellow))),
        Span::styled(
            app.locale.text("工具 ", "Tool "),
            Style::default().fg(paint(Color::DarkGray)),
        ),
        Span::styled(
            current.name.clone(),
            Style::default()
                .fg(paint(Color::White))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {}", format_elapsed(current.started_at.elapsed())),
            Style::default().fg(paint(Color::DarkGray)),
        ),
    ]
}

fn render_footer(frame: &mut Frame<'_>, area: Rect, app: &AppState, status: Option<&UsageStatus>) {
    if area.height == 0 {
        return;
    }
    let lines = if area.height >= 2 {
        let mut first = vec![Span::raw("  ")];
        first.extend(status_left_spans_in(app));
        let right = status_model_spans_in(app);
        let left_width: usize = first.iter().map(Span::width).sum();
        let right_width: usize = right.iter().map(Span::width).sum();
        let required = left_width.saturating_add(right_width).saturating_add(2);
        if required <= usize::from(area.width) {
            first.push(Span::raw(" ".repeat(
                usize::from(area.width).saturating_sub(left_width + right_width),
            )));
        } else {
            first.push(Span::raw("  "));
        }
        first.extend(right);
        let metrics = if has_assistant_response(app) {
            let compact_exact = app.status_mode != TuiStatusMode::Full || area.width < 80;
            status_metric_spans_in(status, app.locale, app.status_mode, compact_exact)
        } else {
            Vec::new()
        };
        let hints_visible = footer_hints_visible(app);
        let mut lines = vec![Line::from(first)];
        if area.height >= 3 && activity_line_visible(app) {
            lines.push(Line::from(activity_spans_in(app)));
        }
        if !metrics.is_empty() || hints_visible {
            let mut second = vec![Span::raw("  ")];
            second.extend(metrics);
            if hints_visible {
                second.push(Span::raw("   "));
                second.push(Span::styled(
                    footer_hints_in(app),
                    Style::default().fg(paint(Color::DarkGray)),
                ));
            }
            lines.push(Line::from(second));
        }
        lines
    } else {
        let (dot, dot_color) = if app.exit_requested {
            ("○", paint(Color::DarkGray))
        } else if !app.backend_available {
            ("●", paint(Color::Red))
        } else if app.pending_approval.is_some() || app.busy {
            ("●", paint(Color::Yellow))
        } else {
            ("●", paint(Color::Green))
        };
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(dot, Style::default().fg(dot_color)),
            Span::raw(" "),
            Span::styled(
                app.status.clone(),
                Style::default()
                    .fg(if app.busy {
                        paint(Color::Yellow)
                    } else {
                        paint(Color::Gray)
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
        ];
        // 窄终端优先保留状态与可操作提示，目录/分支/模型让位。
        let hint = footer_hint_short_in(app);
        let used: usize = spans.iter().map(Span::width).sum();
        let remaining = usize::from(area.width).saturating_sub(used);
        if remaining > 0 {
            let mut buf = [0u8; 4];
            let mut taken = String::new();
            let mut width = 0usize;
            for ch in hint.chars() {
                let w = text_width(ch.encode_utf8(&mut buf));
                if width + w > remaining {
                    break;
                }
                taken.push(ch);
                width += w;
            }
            spans.push(Span::styled(
                taken,
                Style::default().fg(paint(Color::DarkGray)),
            ));
        }
        vec![Line::from(spans)]
    };
    frame.render_widget(Paragraph::new(lines), area);
}

fn format_count(value: u64) -> String {
    value.to_string()
}

fn format_ratio(value: f64) -> String {
    format!("{:.1}%", value * 100.0)
}

fn request_identity(request: &UsageRequest) -> Option<String> {
    match (&request.provider_id, &request.model) {
        (Some(provider), Some(model)) => Some(format!("{provider}/{model}")),
        (Some(provider), None) => Some(provider.clone()),
        (None, Some(model)) => Some(model.clone()),
        (None, None) => None,
    }
}

fn scope_label_in(scope: ContextWindowScope, locale: Locale) -> &'static str {
    match (scope, locale) {
        (ContextWindowScope::InputOnly, Locale::Zh) => "仅输入",
        (ContextWindowScope::InputOutputTotal, Locale::Zh) => "输入输出合计",
        (ContextWindowScope::Unspecified, Locale::Zh) => "未说明",
        (ContextWindowScope::InputOnly, Locale::En) => "input only",
        (ContextWindowScope::InputOutputTotal, Locale::En) => "input + output",
        (ContextWindowScope::Unspecified, Locale::En) => "unspecified",
    }
}

fn usage_line_in(usage: &UsageSummary, locale: Locale) -> String {
    let mut parts = Vec::new();
    if let Some(total) = usage.total_tokens {
        parts.push(format!(
            "{} {}",
            locale.text("总计", "total"),
            format_count(total)
        ));
    }
    if let Some(input) = usage.input_tokens {
        parts.push(format!(
            "{} {}",
            locale.text("输入", "in"),
            format_count(input)
        ));
    }
    if let Some(output) = usage.output_tokens {
        parts.push(format!(
            "{} {}",
            locale.text("输出", "out"),
            format_count(output)
        ));
    }
    if let Some(read) = usage.cache_read_tokens {
        let read_label = match (locale, usage.cache_read_ratio) {
            (Locale::Zh, Some(ratio)) => {
                format!("缓存读 {} ({})", format_count(read), format_ratio(ratio))
            }
            (Locale::Zh, None) => format!("缓存读 {}", format_count(read)),
            (Locale::En, Some(ratio)) => {
                format!(
                    "cache read {} ({})",
                    format_count(read),
                    format_ratio(ratio)
                )
            }
            (Locale::En, None) => format!("cache read {}", format_count(read)),
        };
        parts.push(read_label);
    }
    if let Some(write) = usage.cache_write_tokens {
        parts.push(format!(
            "{} {}",
            locale.text("缓存写", "cache write"),
            format_count(write)
        ));
    }
    if let Some(write_1h) = usage.cache_write_1h_tokens {
        parts.push(format!(
            "{} {}",
            locale.text("缓存写1h", "cache write 1h"),
            format_count(write_1h)
        ));
    }
    if let Some(reasoning) = usage.reasoning_tokens {
        parts.push(format!(
            "{} {}",
            locale.text("思考", "reasoning"),
            format_count(reasoning)
        ));
    }
    if let Some(window) = usage.context_window {
        let scope = scope_label_in(
            usage
                .context_window_scope
                .unwrap_or(ContextWindowScope::Unspecified),
            locale,
        );
        match (usage.context_window_scope, usage.input_window_ratio) {
            (Some(ContextWindowScope::InputOnly), Some(ratio)) => parts.push(match locale {
                Locale::Zh => format!(
                    "窗口 {}（{}），本次输入占 {}",
                    format_count(u64::from(window)),
                    scope,
                    format_ratio(ratio),
                ),
                Locale::En => format!(
                    "window {} ({}), this input {}",
                    format_count(u64::from(window)),
                    scope,
                    format_ratio(ratio),
                ),
            }),
            _ => parts.push(match locale {
                Locale::Zh => format!(
                    "窗口 {}（{}），输入占比未知",
                    format_count(u64::from(window)),
                    scope
                ),
                Locale::En => format!(
                    "window {} ({}), input share unknown",
                    format_count(u64::from(window)),
                    scope
                ),
            }),
        }
    }
    if let Some(rate) = usage.request_average_output_tokens_per_second {
        parts.push(format!(
            "{} {rate:.1} tok/s",
            locale.text("请求平均", "average")
        ));
    }
    if parts.is_empty() {
        locale.text("用量未上报", "usage not reported").to_string()
    } else {
        parts.join(locale.text("，", ", "))
    }
}

#[cfg(test)]
fn usage_line(usage: &UsageSummary) -> String {
    usage_line_in(usage, Locale::Zh)
}

/// 明细面板用：在紧凑摘要之外补请求耗时与窗口资料来源。
fn usage_detail_line_in(usage: &UsageSummary, locale: Locale) -> String {
    let mut line = usage_line_in(usage, locale);
    let separator = locale.text("，", ", ");
    match usage.request_duration_ms {
        Some(duration) => line.push_str(&format!(
            "{separator}{} {duration} ms",
            locale.text("耗时", "duration")
        )),
        None => line.push_str(&format!(
            "{separator}{}",
            locale.text("耗时未上报", "duration not reported")
        )),
    }
    if let Some(window) = usage.context_window {
        let source = usage
            .context_window_source
            .as_deref()
            .unwrap_or(locale.text("未知", "unknown"));
        line.push_str(&format!(
            "{separator}{} {} {} {source}",
            locale.text("窗口", "window"),
            format_count(u64::from(window)),
            locale.text("来源", "source")
        ));
        if let Some(verified) = usage.context_window_verified_at.as_deref() {
            line.push_str(&format!(
                " {} {verified}",
                locale.text("核验于", "verified at")
            ));
        }
    }
    match usage.cost_summary.as_ref() {
        Some(cost) => line.push_str(&format!("{separator}{}", cost_detail_line_in(cost, locale))),
        None => line.push_str(&format!(
            "{separator}{}",
            locale.text("费用未上报", "cost not reported")
        )),
    }
    line
}

#[cfg(test)]
fn usage_detail_line(usage: &UsageSummary) -> String {
    usage_detail_line_in(usage, Locale::Zh)
}

fn cost_detail_line_in(cost: &CostSummary, locale: Locale) -> String {
    let kind = match cost.kind {
        CostKind::ProviderReported => locale.text("服务商上报", "provider reported"),
        CostKind::LocalEstimate => locale.text("本地估算（非账单）", "local estimate (not a bill)"),
    };
    let verified = cost
        .verified_at
        .as_deref()
        .map(|date| format!("{} {date}", locale.text("；核验于", "; verified at")))
        .unwrap_or_default();
    let conditions = if cost.conditions.is_empty() {
        locale.text("无条件", "none").to_owned()
    } else {
        cost.conditions.join(locale.text("；", "; "))
    };
    match locale {
        Locale::Zh => format!(
            "费用 {} {}（{kind}；来源 {}{verified}；条件 {conditions}）",
            cost.format_usd(),
            cost.currency,
            cost.source,
        ),
        Locale::En => format!(
            "cost {} {} ({kind}; source {}{verified}; conditions {conditions})",
            cost.format_usd(),
            cost.currency,
            cost.source,
        ),
    }
}

fn totals_line_in(snapshot: &UsageSnapshot, locale: Locale) -> String {
    let totals = UsageTotals::from_requests(&snapshot.requests);
    let mut parts = vec![match locale {
        Locale::Zh => format!(
            "{} 次请求（未上报 {} 次）",
            snapshot.requests.len(),
            snapshot.unknown_requests
        ),
        Locale::En => format!(
            "{} requests ({} unreported)",
            snapshot.requests.len(),
            snapshot.unknown_requests
        ),
    }];
    let push = |parts: &mut Vec<String>, label: &str, value: u64| {
        parts.push(format!("{label} {}", format_count(value)));
    };
    if let Some(total) = totals.total_tokens {
        push(&mut parts, locale.text("总计", "total"), total);
    }
    if let Some(input) = totals.input_tokens {
        push(&mut parts, locale.text("输入", "in"), input);
    }
    if let Some(output) = totals.output_tokens {
        push(&mut parts, locale.text("输出", "out"), output);
    }
    if let Some(read) = totals.cache_read_tokens {
        push(&mut parts, locale.text("缓存读", "cache read"), read);
    }
    if let Some(write) = totals.cache_write_tokens {
        push(&mut parts, locale.text("缓存写", "cache write"), write);
    }
    if let Some(write_1h) = totals.cache_write_1h_tokens {
        push(
            &mut parts,
            locale.text("缓存写1h", "cache write 1h"),
            write_1h,
        );
    }
    if let Some(reasoning) = totals.reasoning_tokens {
        push(&mut parts, locale.text("思考", "reasoning"), reasoning);
    }
    if let Some(cost) = totals.cost_microusd {
        parts.push(match locale {
            Locale::Zh => format!("费用 ${}.{:06} USD", cost / 1_000_000, cost % 1_000_000),
            Locale::En => format!("cost ${}.{:06} USD", cost / 1_000_000, cost % 1_000_000),
        });
    }
    parts.join(locale.text("，", ", "))
}

#[cfg(test)]
fn totals_line(snapshot: &UsageSnapshot) -> String {
    totals_line_in(snapshot, Locale::Zh)
}

fn latest_context_line_in(snapshot: &UsageSnapshot, locale: Locale) -> Option<String> {
    let usage = snapshot
        .requests
        .iter()
        .rev()
        .find_map(|request| request.usage.as_ref())?;
    let window = usage.context_window?;
    let label = locale.text("最近上下文", "Latest context");
    if let Some(ratio) = usage.input_window_ratio {
        let (bar, _) = context_bar(ratio);
        let used = usage
            .input_tokens
            .unwrap_or_else(|| (ratio.max(0.0) * f64::from(window)).round() as u64);
        Some(format!(
            "{label} {} {bar} {}/{}",
            format_context_percent(ratio),
            compact_count(used),
            compact_count(u64::from(window))
        ))
    } else {
        Some(format!("{label} {}", compact_count(u64::from(window))))
    }
}

fn render_usage_panel_in(
    frame: &mut Frame<'_>,
    area: ratatui::layout::Rect,
    snapshot: Option<&UsageSnapshot>,
    scroll: u16,
    busy: bool,
    locale: Locale,
) {
    let mut raw_lines =
        vec![locale
        .text(
            "范围：仅本进程，包含子代理与摘要调用；不持久化。",
            "Scope: this process only, including subagents and summary calls; not persisted.",
        )
        .to_string()];
    if let Some(snapshot) = snapshot {
        raw_lines.push(match locale {
            Locale::Zh => format!("累计：{}", totals_line_in(snapshot, locale)),
            Locale::En => format!("Total: {}", totals_line_in(snapshot, locale)),
        });
        if let Some(context) = latest_context_line_in(snapshot, locale) {
            raw_lines.push(context);
        }
        raw_lines.push(String::new());
        for (index, request) in snapshot.requests.iter().enumerate() {
            let identity = request_identity(request)
                .map(|identity| format!("{identity} · "))
                .unwrap_or_default();
            let detail = match &request.usage {
                Some(usage) => usage_detail_line_in(usage, locale),
                None => locale.text("用量未上报", "usage not reported").to_string(),
            };
            raw_lines.push(format!("#{} {identity}{detail}", index + 1));
        }
        if snapshot.requests.is_empty() {
            raw_lines.push(
                locale
                    .text("尚无已上报的用量记录。", "No usage records reported yet.")
                    .to_string(),
            );
        }
    } else {
        raw_lines.push(
            locale
                .text(
                    "当前后端不提供用量信息。",
                    "The current backend does not provide usage information.",
                )
                .to_string(),
        );
    }
    let indent = content_indent(area.width);
    let body_width = usize::from(area.width.saturating_sub(indent).max(1));
    // 预换行后再渲染，滚动上限与实际显示行数一致，长记录可滚到末尾。
    let lines: Vec<Line<'_>> = raw_lines
        .iter()
        .flat_map(|line| wrap_to_width(line, body_width))
        .map(Line::from)
        .collect();
    let title_height = if area.height >= 3 {
        2
    } else {
        u16::from(area.height >= 2)
    };
    let body_top = area.y.saturating_add(title_height);
    let body_height = area.height.saturating_sub(title_height).max(1);
    let total = u16::try_from(lines.len()).unwrap_or(u16::MAX);
    let max_scroll = total.saturating_sub(body_height);
    let scroll = scroll.min(max_scroll);
    frame.render_widget(Clear, area);
    if title_height > 0 {
        let hint = if busy {
            locale.text("Esc 打断 · Ctrl+O 关闭", "Esc interrupt · Ctrl+O close")
        } else {
            locale.text("Ctrl+O / Esc 关闭", "Ctrl+O / Esc close")
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    "▌ ",
                    Style::default()
                        .fg(paint(BRAND_ACCENT))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    locale.text("用量", "Usage"),
                    Style::default()
                        .fg(paint(BRAND_ACCENT))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  ·  {hint}"),
                    Style::default().fg(paint(Color::DarkGray)),
                ),
            ])),
            Rect {
                x: area.x,
                y: area.y,
                width: area.width,
                height: 1,
            },
        );
    }
    let body = Rect {
        x: area.x.saturating_add(indent),
        y: body_top,
        width: area.width.saturating_sub(indent),
        height: area.height.saturating_sub(title_height),
    };
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), body);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MessageRole {
    User,
    Queued,
    BtwQuestion,
    Assistant,
    System,
    Approval,
    Error,
}

impl MessageRole {
    const fn icon(self) -> &'static str {
        match self {
            Self::User => "❯",
            Self::Queued => "◌",
            Self::BtwQuestion => "?",
            Self::Assistant => "●",
            Self::System => "·",
            Self::Approval => "!",
            Self::Error => "✖",
        }
    }

    fn label_in(self, locale: Locale) -> &'static str {
        match (self, locale) {
            (Self::User, Locale::Zh) => "用户",
            (Self::Queued, Locale::Zh) => "排队",
            (Self::BtwQuestion, Locale::Zh) => "旁问",
            (Self::Assistant, Locale::Zh) => "助手",
            (Self::System, Locale::Zh) => "系统",
            (Self::Approval, Locale::Zh) => "批准",
            (Self::Error, Locale::Zh) => "错误",
            (Self::User, Locale::En) => "You",
            (Self::Queued, Locale::En) => "Queued",
            (Self::BtwQuestion, Locale::En) => "Side question",
            (Self::Assistant, Locale::En) => "Assistant",
            (Self::System, Locale::En) => "System",
            (Self::Approval, Locale::En) => "Approval",
            (Self::Error, Locale::En) => "Error",
        }
    }

    fn color(self) -> Color {
        match self {
            Self::User => paint(BRAND_ACCENT),
            Self::Queued => paint(Color::Yellow),
            Self::BtwQuestion => paint(Color::Yellow),
            Self::Assistant => paint(BRAND_ACCENT),
            Self::System => paint(Color::DarkGray),
            Self::Approval => paint(Color::Yellow),
            Self::Error => paint(Color::Red),
        }
    }

    fn content_style(self) -> Style {
        match self {
            Self::Approval => Style::default().fg(paint(Color::Yellow)),
            Self::Error => Style::default().fg(paint(Color::Red)),
            Self::User | Self::Queued | Self::BtwQuestion | Self::Assistant | Self::System => {
                Style::default()
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct UiMessage {
    role: MessageRole,
    content: String,
    attachments: Vec<ImageAttachment>,
}

struct AppState {
    locale: Locale,
    input: String,
    slash_menu_open: bool,
    slash_execution_armed: bool,
    slash_selected: usize,
    /// 待发送图片附件草稿；随提交清空，失败时保留。
    attachments: Vec<ImageAttachment>,
    /// 后台剪贴板读取通道（一次只允许一个读取中任务）。
    clipboard_rx: Option<
        Receiver<
            Result<crate::clipboard_image::ClipboardImage, crate::clipboard_image::ClipboardError>,
        >,
    >,
    clipboard_next_index: usize,
    messages: Vec<UiMessage>,
    busy: bool,
    /// 排队镜像（收敛J）：seq 与内核注入队列对账，重复内容不再歧义。
    queued: std::collections::VecDeque<(u64, UserInput)>,
    next_injection_seq: u64,
    interrupt_handle: Option<InterruptFlag>,
    backend_available: bool,
    exit_requested: bool,
    /// Ctrl+C 两段式退出：忙碌时首次按下只打断回合，再按一次才退出。
    ctrl_c_armed: bool,
    should_quit: bool,
    status: String,
    /// 后端是否支持分叉 / 导出（不支持时键位忽略，不刷错误）。
    session_actions: Option<SessionActions>,
    /// 运行中注入队列句柄（None = 后端不支持，busy 提交走回合后投递）。
    injection_queue: Option<
        std::sync::Arc<
            std::sync::Mutex<std::collections::VecDeque<dilu_core::agent::QueuedInjection>>,
        >,
    >,
    /// 待审批文案（approval-engine）：Some 时启用审批区与交互；轮询自审批通道。
    pending_approval: Option<String>,
    approval_focus: ApprovalFocus,
    /// 待答问题表单（ask-user-question）：审批到达时原地冻结隐藏，结算后恢复。
    pending_question: Option<QuestionForm>,
    usage_store: Option<Arc<UsageStore>>,
    usage_panel_open: bool,
    usage_scroll: u16,
    activity_store: Option<Arc<ToolActivityStore>>,
    activity: ToolActivityStatus,
    last_activity_completed: u64,
    git_state: GitStatus,
    git_request_sender: Option<Sender<PathBuf>>,
    git_status_receiver: Option<Receiver<GitStatus>>,
    last_git_request: Option<Instant>,
    turn_started_at: Option<Instant>,
    turn_summary: Option<String>,
    status_mode: TuiStatusMode,
    session_info: Option<SessionInfo>,
    branch: Option<String>,
    /// 待写入终端剪贴板的文本（OSC 52）；由事件循环统一写出，不保存到磁盘。
    pending_clipboard: Option<String>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            locale: Locale::Zh,
            input: String::new(),
            slash_menu_open: false,
            slash_execution_armed: false,
            slash_selected: 0,
            attachments: Vec::new(),
            clipboard_rx: None,
            clipboard_next_index: 1,
            messages: Vec::new(),
            busy: false,
            queued: std::collections::VecDeque::new(),
            next_injection_seq: 1,
            interrupt_handle: None,
            backend_available: true,
            exit_requested: false,
            ctrl_c_armed: false,
            should_quit: false,
            status: "就绪".to_string(),
            session_actions: None,
            injection_queue: None,
            pending_approval: None,
            approval_focus: ApprovalFocus::Deny,
            pending_question: None,
            usage_store: None,
            usage_panel_open: false,
            usage_scroll: 0,
            activity_store: None,
            activity: ToolActivityStatus::default(),
            last_activity_completed: 0,
            git_state: GitStatus::default(),
            git_request_sender: None,
            git_status_receiver: None,
            last_git_request: None,
            turn_started_at: None,
            turn_summary: None,
            status_mode: TuiStatusMode::default(),
            session_info: None,
            branch: None,
            pending_clipboard: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ApprovalFocus {
    #[default]
    Deny,
    Approve,
}

impl ApprovalFocus {
    fn toggle(self) -> Self {
        match self {
            Self::Deny => Self::Approve,
            Self::Approve => Self::Deny,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuestionFocus {
    Fields,
    Confirm,
    Cancel,
}

/// TUI 侧问题表单：整份答卷只向前推进，审批冻结时保留全部状态并暂停计时。
struct QuestionForm {
    incoming: Option<IncomingQuestionPrompt>,
    request: UserQuestionRequest,
    policy: UserQuestionPolicy,
    current: usize,
    answers: Vec<UserQuestionAnswer>,
    selected: Vec<bool>,
    other: String,
    /// 选项与 Other 之间的当前高亮位置（0..=options.len()）。
    cursor: usize,
    focus: QuestionFocus,
    remaining: Duration,
    timer_started_at: Option<Instant>,
}

impl QuestionForm {
    fn new(incoming: IncomingQuestionPrompt, now: Instant) -> Self {
        let request = incoming.request.clone();
        let policy = incoming.policy;
        let option_count = request
            .questions
            .first()
            .map_or(0, |question| question.options.len());
        let timer_started_at =
            (policy.mode == UserQuestionWaitMode::RecommendedAfterTimeout).then_some(now);
        Self {
            incoming: Some(incoming),
            request,
            policy,
            current: 0,
            answers: Vec::new(),
            selected: vec![false; option_count],
            other: String::new(),
            cursor: 0,
            focus: QuestionFocus::Fields,
            remaining: Duration::from_secs(policy.timeout_secs),
            timer_started_at,
        }
    }

    fn remaining_at(&self, now: Instant) -> Duration {
        match self.timer_started_at {
            Some(started) => self
                .remaining
                .saturating_sub(now.saturating_duration_since(started)),
            None => self.remaining,
        }
    }

    fn freeze(&mut self, now: Instant) {
        if let Some(started) = self.timer_started_at.take() {
            self.remaining = self
                .remaining
                .saturating_sub(now.saturating_duration_since(started));
        }
    }

    fn resume(&mut self, now: Instant) {
        if self.policy.mode == UserQuestionWaitMode::RecommendedAfterTimeout
            && self.timer_started_at.is_none()
        {
            self.timer_started_at = Some(now);
        }
    }

    fn current_question(&self) -> &dilu_core::user_question::UserQuestionPrompt {
        &self.request.questions[self.current]
    }

    fn is_last_question(&self) -> bool {
        self.current + 1 >= self.request.questions.len()
    }

    fn move_cursor(&mut self, delta: isize) {
        let fields = self.current_question().options.len() + 1;
        if fields == 0 {
            return;
        }
        let index = self.cursor.min(fields - 1) as isize + delta;
        self.cursor = index.clamp(0, fields as isize - 1) as usize;
    }
}

/// 非阻塞拉取审批请求（approval-engine）：文案上屏并置待答态；若问题在等待，
/// 原地冻结并暂停计时，审批结算后再恢复。
fn drain_approval_requests(
    app: &mut AppState,
    channel: Option<&crate::approval_gate::ApprovalChannel>,
    now: Instant,
) {
    let Some(channel) = channel else {
        return;
    };
    while app.pending_approval.is_none()
        && let Some(text) = channel.try_recv_request()
    {
        freeze_question(app, now);
        app.pending_approval = Some(text);
        app.approval_focus = ApprovalFocus::Deny;
        app.status = app
            .locale
            .text("需要批准。", "Approval required.")
            .to_string();
    }
}

fn freeze_question(app: &mut AppState, now: Instant) {
    if let Some(form) = app.pending_question.as_mut() {
        form.freeze(now);
    }
}

fn resume_question(app: &mut AppState, now: Instant) {
    if app.pending_approval.is_some() {
        return;
    }
    if let Some(form) = app.pending_question.as_mut() {
        form.resume(now);
    }
}

/// 非阻塞拉取问题请求：首次展示关闭用量面板；已有待答/冻结问题或审批待答时
/// 后到请求立即回 Busy，不覆盖当前交互状态。
fn drain_question_requests(app: &mut AppState, channel: Option<&QuestionChannel>, now: Instant) {
    let Some(channel) = channel else {
        return;
    };
    while let Some(incoming) = channel.try_recv_request() {
        if app.pending_question.is_some() || app.pending_approval.is_some() {
            incoming.reply(UserQuestionOutcome::Busy);
            continue;
        }
        app.usage_panel_open = false;
        app.usage_scroll = 0;
        app.pending_question = Some(QuestionForm::new(incoming, now));
        app.status = app
            .locale
            .text("等待回答问题。", "Waiting for answer.")
            .to_string();
    }
}

/// 单一结算点：先取走表单再回传结局；后续晚到的提交/取消/超时事件看到 None 即忽略。
fn settle_question(app: &mut AppState, outcome: UserQuestionOutcome) {
    let Some(form) = app.pending_question.take() else {
        return;
    };
    settle_question_form(app, form, outcome);
}

fn settle_question_form(app: &mut AppState, mut form: QuestionForm, outcome: UserQuestionOutcome) {
    if let Some(incoming) = form.incoming.take() {
        incoming.reply(outcome);
    }
    app.status = if app.busy {
        app.locale.text("处理中...", "Working...").to_string()
    } else {
        app.locale.text("就绪", "Ready").to_string()
    };
}

/// 整组到期检查：只在问题可见且未冻结时结算；推荐结果严格来自请求显式推荐。
fn tick_question_timeout(app: &mut AppState, now: Instant) -> bool {
    if app.pending_approval.is_some() {
        return false;
    }
    let Some(form) = app.pending_question.as_ref() else {
        return false;
    };
    if form.policy.mode != UserQuestionWaitMode::RecommendedAfterTimeout
        || form.timer_started_at.is_none()
        || !form.remaining_at(now).is_zero()
    {
        return false;
    }
    let outcome = if form.request.recommended_answers().is_ok() {
        UserQuestionOutcome::RecommendedTimeout
    } else {
        UserQuestionOutcome::Cancelled
    };
    settle_question(app, outcome);
    true
}

/// 按键路由：待审批时 y/n/Esc 回答审批；打断键先拒绝待审批，避免 worker 卡在
/// prompt() 等超时；其余键走普通 TUI 逻辑（Ctrl+C 等工作逻辑仍可退出）。
fn route_key(
    app: &mut AppState,
    key: KeyEvent,
    commands: &Sender<BackendCommand>,
    approval_channel: Option<&crate::approval_gate::ApprovalChannel>,
) {
    if let Some(channel) = approval_channel
        && app.pending_approval.is_some()
    {
        if handle_approval_key(app, key, channel) {
            return;
        }
        if is_interrupt_key(key) {
            // 审批优先：先按既有规则拒绝审批，冻结问题同时以 cancelled 结算。
            resolve_approval(app, channel, dilu_core::approval::PromptOutcome::Declined);
            settle_question(app, UserQuestionOutcome::Cancelled);
            if key.code == KeyCode::Esc && !app.busy {
                return;
            }
        }
    } else if app.pending_question.is_some() {
        if is_interrupt_key(key) {
            // 硬打断先取消问题，再走既有打断/退出语义；取消不代替回合打断。
            settle_question(app, UserQuestionOutcome::Cancelled);
        } else {
            handle_question_key(app, key);
            return;
        }
    }
    handle_key(app, key, commands);
}

/// 把粘贴文本的换行统一为 \n，去掉末尾换行和终端控制字符。
/// 控制字符（如 ESC、BEL）必须过滤，避免粘贴内容向终端注入转义序列。
fn normalize_pasted_text(text: &str) -> String {
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push('\n');
            }
            '\n' => normalized.push('\n'),
            '\t' => normalized.push(' '),
            character if character.is_control() => {}
            character => normalized.push(character),
        }
    }
    let end = normalized.trim_end_matches('\n').len();
    normalized.truncate(end);
    normalized
}

/// 括号粘贴只写入输入框（或问题 Other 输入），不自动发送、不触发命令。
fn route_paste(app: &mut AppState, text: &str) {
    if app.exit_requested || app.usage_panel_open {
        return;
    }
    app.slash_menu_open = false;
    app.slash_execution_armed = false;
    app.slash_selected = 0;
    if app.pending_approval.is_some() {
        return;
    }
    let normalized = normalize_pasted_text(text);
    if normalized.is_empty() {
        // 终端拦截了 Ctrl+V 但以空粘贴事件转交：按常见 TUI 约定触发读剪贴板。
        if text.is_empty() && app.pending_question.is_none() {
            app.request_clipboard_image();
        }
        return;
    }
    if app.pending_question.is_some() {
        // 问题面板的 Other 输入只接受文本，不把路径转成图片附件。
    } else {
        match images_from_pasted_paths(&normalized) {
            PastedPathOutcome::NotImages => {}
            PastedPathOutcome::Images(images) => {
                app.add_attachments(images);
                return;
            }
            PastedPathOutcome::TooMany => {
                app.status = app
                    .locale
                    .text("图片数量已达上限（10 张）。", "Image limit reached (10).")
                    .to_string();
                return;
            }
            PastedPathOutcome::TooLarge => {
                app.status = app
                    .locale
                    .text(
                        "图片过大，单张上限 5 MB、总计 20 MB。",
                        "Image too large (5 MB each, 20 MB total).",
                    )
                    .to_string();
                return;
            }
            PastedPathOutcome::InvalidFormat => {
                app.status = app
                    .locale
                    .text("不支持的图片格式。", "Unsupported image format.")
                    .to_string();
                return;
            }
        }
    }
    if let Some(form) = app.pending_question.as_mut() {
        let (option_count, multi) = {
            let question = form.current_question();
            (question.options.len(), question.multi_select)
        };
        if form.focus == QuestionFocus::Fields && form.cursor == option_count {
            let remaining = 4000usize.saturating_sub(form.other.chars().count());
            if remaining == 0 {
                return;
            }
            if !multi {
                form.selected.fill(false);
            }
            form.other.extend(normalized.chars().take(remaining));
        }
        return;
    }
    app.input.push_str(&normalized);
}

enum PastedPathOutcome {
    NotImages,
    Images(Vec<ImageAttachment>),
    TooMany,
    TooLarge,
    InvalidFormat,
}

fn is_supported_image_path(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(
                    extension.to_ascii_lowercase().as_str(),
                    "png" | "jpg" | "jpeg" | "webp" | "gif"
                )
            })
}

/// 把一段路径文本切成路径列表：每行一个，或单行用空白分隔；支持单双引号和
/// 反斜杠转义，便于终端把带空格的拖拽路径原样贴进来。
fn split_pasted_paths(text: &str) -> Option<Vec<PathBuf>> {
    let strip_quotes = |value: &str| -> String {
        let trimmed = value.trim();
        if trimmed.len() >= 2 {
            let first = trimmed.as_bytes()[0];
            let last = trimmed.as_bytes()[trimmed.len() - 1];
            if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
                return trimmed[1..trimmed.len() - 1].to_string();
            }
        }
        trimmed.to_string()
    };
    if text.contains('\n') {
        let paths: Vec<PathBuf> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| PathBuf::from(strip_quotes(line)))
            .collect();
        return (!paths.is_empty()).then_some(paths);
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 先按整段尝试，保留未加引号但本身含空格的真实路径。
    let whole = PathBuf::from(strip_quotes(trimmed));
    if is_supported_image_path(&whole) {
        return Some(vec![whole]);
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for character in trimmed.chars() {
        if escaped {
            current.push(character);
            escaped = false;
            continue;
        }
        match quote {
            Some('"') if character == '\\' => escaped = true,
            Some(active) if character == active => quote = None,
            Some(_) => current.push(character),
            None if character == '\\' => escaped = true,
            None if character == '"' || character == '\'' => quote = Some(character),
            None if character.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            None => current.push(character),
        }
    }
    if escaped || quote.is_some() {
        return None;
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    (!tokens.is_empty()).then(|| tokens.into_iter().map(PathBuf::from).collect())
}

/// 粘贴内容是一个或多个存在的受支持图片路径时，转成附件而不是写进输入框。
fn images_from_pasted_paths(text: &str) -> PastedPathOutcome {
    let Some(paths) = split_pasted_paths(text) else {
        return PastedPathOutcome::NotImages;
    };
    if !paths.iter().all(|path| is_supported_image_path(path)) {
        return PastedPathOutcome::NotImages;
    }
    // 先按元数据核对数量和总大小，再逐个有上限地读入，避免粘贴大量路径时先吃满内存。
    if paths.len() > dilu_core::IMAGE_MAX_COUNT {
        return PastedPathOutcome::TooMany;
    }
    let mut total_bytes = 0usize;
    for path in &paths {
        let Ok(metadata) = std::fs::metadata(path) else {
            return PastedPathOutcome::NotImages;
        };
        let Ok(size) = usize::try_from(metadata.len()) else {
            return PastedPathOutcome::TooLarge;
        };
        if size > dilu_core::IMAGE_MAX_BYTES {
            return PastedPathOutcome::TooLarge;
        }
        let Some(next_total) = total_bytes.checked_add(size) else {
            return PastedPathOutcome::TooLarge;
        };
        if next_total > dilu_core::IMAGE_MAX_TOTAL_BYTES {
            return PastedPathOutcome::TooLarge;
        }
        total_bytes = next_total;
    }
    let mut images = Vec::with_capacity(paths.len());
    let mut read_total = 0usize;
    for path in paths {
        let Ok(file) = std::fs::File::open(&path) else {
            return PastedPathOutcome::NotImages;
        };
        let mut bytes = Vec::new();
        if file
            .take(dilu_core::IMAGE_MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
        {
            return PastedPathOutcome::NotImages;
        }
        if bytes.len() > dilu_core::IMAGE_MAX_BYTES {
            return PastedPathOutcome::TooLarge;
        }
        let Some(next_total) = read_total.checked_add(bytes.len()) else {
            return PastedPathOutcome::TooLarge;
        };
        if next_total > dilu_core::IMAGE_MAX_TOTAL_BYTES {
            return PastedPathOutcome::TooLarge;
        }
        read_total = next_total;
        let Some(media_type) = dilu_core::detect_image_media_type(&bytes) else {
            return PastedPathOutcome::InvalidFormat;
        };
        images.push(ImageAttachment::from_bytes(
            media_type,
            path.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned),
            bytes,
        ));
    }
    PastedPathOutcome::Images(images)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        output.push(TABLE[usize::from(first >> 2)] as char);
        output.push(TABLE[usize::from(((first & 0x03) << 4) | (second >> 4))] as char);
        if chunk.len() > 1 {
            output.push(TABLE[usize::from(((second & 0x0f) << 2) | (third >> 6))] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(TABLE[usize::from(third & 0x3f)] as char);
        } else {
            output.push('=');
        }
    }
    output
}

/// OSC 52 复制序列：由终端把文本写入系统剪贴板，不依赖外部命令或新依赖。
fn osc52_sequence(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", base64_encode(text.as_bytes()))
}

fn flush_pending_clipboard<W: Write>(backend: &mut W, app: &mut AppState) {
    let Some(text) = app.pending_clipboard.take() else {
        return;
    };
    let sequence = osc52_sequence(&text);
    if backend
        .write_all(sequence.as_bytes())
        .and_then(|_| backend.flush())
        .is_err()
    {
        app.status = app
            .locale
            .text(
                "复制失败：终端不支持剪贴板写入",
                "Copy failed: terminal does not support clipboard",
            )
            .to_string();
    }
}

fn route_mouse(
    app: &mut AppState,
    mouse: MouseEvent,
    area: Rect,
    approval_channel: Option<&crate::approval_gate::ApprovalChannel>,
) {
    if mouse.kind != MouseEventKind::Down(MouseButton::Left) {
        return;
    }
    let areas = layout_areas(area, app);
    if app.pending_approval.is_some() {
        let Some(channel) = approval_channel else {
            return;
        };
        let Some(action_area) = approval_action_row(areas[2]) else {
            return;
        };
        let (deny_area, approve_area) = approval_action_regions_in(action_area, app.locale);
        let outcome = if point_in_rect(approve_area, mouse.column, mouse.row) {
            Some(dilu_core::approval::PromptOutcome::Approved)
        } else if point_in_rect(deny_area, mouse.column, mouse.row) {
            Some(dilu_core::approval::PromptOutcome::Declined)
        } else {
            None
        };
        if let Some(outcome) = outcome {
            resolve_approval(app, channel, outcome);
        }
        return;
    }
    // 审批冻结时问题不接收鼠标；只有问题当前可见才按渲染坐标命中。
    let Some(hit) = question_hit_test(areas[2], app, mouse.column, mouse.row) else {
        return;
    };
    match hit {
        QuestionHit::Option(index) => {
            let Some(form) = app.pending_question.as_mut() else {
                return;
            };
            let multi = form.current_question().multi_select;
            if multi {
                if let Some(selected) = form.selected.get_mut(index) {
                    *selected = !*selected;
                }
                form.cursor = index;
                form.focus = QuestionFocus::Fields;
            } else {
                form.selected.fill(false);
                if let Some(selected) = form.selected.get_mut(index) {
                    *selected = true;
                }
                form.other.clear();
                form.cursor = index;
                form.focus = QuestionFocus::Fields;
                confirm_current_question(app);
            }
        }
        QuestionHit::Other => {
            if let Some(form) = app.pending_question.as_mut() {
                form.focus = QuestionFocus::Fields;
                form.cursor = form.current_question().options.len();
            }
        }
        QuestionHit::Confirm => {
            if let Some(form) = app.pending_question.as_mut() {
                form.focus = QuestionFocus::Confirm;
            }
            confirm_current_question(app);
        }
        QuestionHit::Cancel => {
            settle_question(app, UserQuestionOutcome::Cancelled);
        }
    }
}

fn is_interrupt_key(key: KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Char('c' | 'i')))
}

/// 审批选择键只处理方向键、Enter 和 y/n；Esc 与 Ctrl+I 继续走硬打断路径。
fn handle_approval_key(
    app: &mut AppState,
    key: KeyEvent,
    channel: &crate::approval_gate::ApprovalChannel,
) -> bool {
    if app.pending_approval.is_none() {
        return false;
    }
    match key.code {
        KeyCode::Up | KeyCode::Down => {
            app.approval_focus = app.approval_focus.toggle();
        }
        KeyCode::Enter => {
            let outcome = match app.approval_focus {
                ApprovalFocus::Deny => dilu_core::approval::PromptOutcome::Declined,
                ApprovalFocus::Approve => dilu_core::approval::PromptOutcome::Approved,
            };
            resolve_approval(app, channel, outcome);
        }
        KeyCode::Char('y' | 'Y') => {
            resolve_approval(app, channel, dilu_core::approval::PromptOutcome::Approved);
        }
        KeyCode::Char('n' | 'N') => {
            resolve_approval(app, channel, dilu_core::approval::PromptOutcome::Declined);
        }
        _ => return false,
    }
    true
}

fn resolve_approval(
    app: &mut AppState,
    channel: &crate::approval_gate::ApprovalChannel,
    outcome: dilu_core::approval::PromptOutcome,
) {
    let approved = matches!(&outcome, dilu_core::approval::PromptOutcome::Approved);
    channel.reply(outcome);
    if let Some(text) = app.pending_approval.take() {
        let content = match app.locale {
            Locale::Zh => format!("{}：{}", if approved { "已批准" } else { "已拒绝" }, text),
            Locale::En => format!("{}: {}", if approved { "Approved" } else { "Denied" }, text),
        };
        app.messages.push(UiMessage {
            role: MessageRole::Approval,
            content,
            attachments: Vec::new(),
        });
    }
    app.approval_focus = ApprovalFocus::Deny;
    app.status = if app.busy {
        app.locale.text("处理中...", "Working...").to_string()
    } else {
        app.locale.text("就绪", "Ready").to_string()
    };
    // 审批结算后恢复冻结问题的显示与剩余计时。
    resume_question(app, Instant::now());
}

enum QuestionKeyAction {
    None,
    Confirm,
    Cancel,
}

/// 问题模态键盘：所有普通键都在这里消费，不触碰输入框草稿；硬打断键由 route_key
/// 在进入前先结算取消。仅支持前进，不回看已确认题目。
fn handle_question_key(app: &mut AppState, key: KeyEvent) {
    let action = {
        let Some(form) = app.pending_question.as_mut() else {
            return;
        };
        if key.code == KeyCode::Tab {
            let backward = key.modifiers.contains(KeyModifiers::SHIFT);
            form.focus = match (form.focus, backward) {
                (QuestionFocus::Fields, false) => QuestionFocus::Confirm,
                (QuestionFocus::Confirm, false) => QuestionFocus::Cancel,
                (QuestionFocus::Cancel, false) => QuestionFocus::Fields,
                (QuestionFocus::Fields, true) => QuestionFocus::Cancel,
                (QuestionFocus::Cancel, true) => QuestionFocus::Confirm,
                (QuestionFocus::Confirm, true) => QuestionFocus::Fields,
            };
            return;
        }
        match form.focus {
            QuestionFocus::Confirm => {
                if key.code == KeyCode::Enter {
                    QuestionKeyAction::Confirm
                } else {
                    QuestionKeyAction::None
                }
            }
            QuestionFocus::Cancel => {
                if key.code == KeyCode::Enter {
                    QuestionKeyAction::Cancel
                } else {
                    QuestionKeyAction::None
                }
            }
            QuestionFocus::Fields => {
                let question = &form.request.questions[form.current];
                let option_count = question.options.len();
                let multi = question.multi_select;
                match key.code {
                    KeyCode::Up => {
                        form.move_cursor(-1);
                        QuestionKeyAction::None
                    }
                    KeyCode::Down => {
                        form.move_cursor(1);
                        QuestionKeyAction::None
                    }
                    KeyCode::Char(' ') if form.cursor < option_count => {
                        if multi && let Some(selected) = form.selected.get_mut(form.cursor) {
                            *selected = !*selected;
                        }
                        QuestionKeyAction::None
                    }
                    KeyCode::Enter => {
                        if form.cursor < option_count && !multi {
                            form.selected.fill(false);
                            if let Some(selected) = form.selected.get_mut(form.cursor) {
                                *selected = true;
                            }
                            form.other.clear();
                            QuestionKeyAction::Confirm
                        } else {
                            QuestionKeyAction::Confirm
                        }
                    }
                    KeyCode::Backspace if form.cursor == option_count => {
                        form.other.pop();
                        QuestionKeyAction::None
                    }
                    KeyCode::Char(character)
                        if form.cursor == option_count
                            && !key
                                .modifiers
                                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        if form.other.chars().count() < 4000 {
                            if !multi {
                                form.selected.fill(false);
                            }
                            form.other.push(character);
                        }
                        QuestionKeyAction::None
                    }
                    _ => QuestionKeyAction::None,
                }
            }
        }
    };
    match action {
        QuestionKeyAction::Confirm => confirm_current_question(app),
        QuestionKeyAction::Cancel => settle_question(app, UserQuestionOutcome::Cancelled),
        QuestionKeyAction::None => {}
    }
}

/// 把当前题的选择整理成契约答案；无效时返回 None，界面留在原题等待。
fn build_current_answer(form: &QuestionForm) -> Option<UserQuestionAnswer> {
    let question = form.current_question();
    let selected: Vec<String> = question
        .options
        .iter()
        .enumerate()
        .filter(|(index, _)| form.selected.get(*index).copied().unwrap_or(false))
        .map(|(_, option)| option.id.clone())
        .collect();
    let other = if form.other.trim().is_empty() {
        None
    } else {
        Some(form.other.clone())
    };
    if question.multi_select {
        if selected.is_empty() && other.is_none() && question.options.is_empty() {
            return None;
        }
        Some(UserQuestionAnswer { selected, other })
    } else {
        if selected.len() > 1 {
            return None;
        }
        if selected.is_empty() {
            return other.map(|other| UserQuestionAnswer {
                selected: Vec::new(),
                other: Some(other),
            });
        }
        if other.is_some() {
            return None;
        }
        Some(UserQuestionAnswer {
            selected,
            other: None,
        })
    }
}

/// 确认当前题：非最后一题只记录并前进；最后一题先整份校验再一次性提交。
fn confirm_current_question(app: &mut AppState) {
    let Some(mut form) = app.pending_question.take() else {
        return;
    };
    let Some(answer) = build_current_answer(&form) else {
        app.pending_question = Some(form);
        return;
    };
    if form.is_last_question() {
        let mut answers = form.answers.clone();
        answers.push(answer);
        match form.request.validate_answer(answers) {
            Ok(answers) => {
                settle_question_form(app, form, UserQuestionOutcome::Answered { answers });
            }
            Err(_) => {
                app.pending_question = Some(form);
            }
        }
    } else {
        form.answers.push(answer);
        form.current += 1;
        let option_count = form
            .request
            .questions
            .get(form.current)
            .map_or(0, |question| question.options.len());
        form.selected = vec![false; option_count];
        form.other.clear();
        form.cursor = 0;
        form.focus = QuestionFocus::Fields;
        app.pending_question = Some(form);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QuestionHit {
    Option(usize),
    Other,
    Confirm,
    Cancel,
}

struct QuestionGeometry {
    content: Rect,
    prompt_height: u16,
    option_rows: Vec<(Rect, usize)>,
    other_row: Option<Rect>,
    confirm: Option<Rect>,
    cancel: Option<Rect>,
}

fn wrapped_rows(text: &str, width: u16) -> usize {
    wrap_to_width(text, usize::from(width.max(1))).len()
}

fn question_control_rects_in(area: Rect, is_last: bool, locale: Locale) -> (Rect, Rect) {
    // 与渲染一致：前缀 2 列 + 文案跳转宽度，间隔 2 列。
    let confirm_width = 2u16.saturating_add(display_width(question_confirm_label(locale, is_last)));
    let cancel_width = 2u16.saturating_add(display_width(question_cancel_label(locale)));
    let total = confirm_width.saturating_add(2).saturating_add(cancel_width);
    let (inner_x, inner_width, row_y) = (
        area.x,
        area.width,
        area.y.saturating_add(area.height.saturating_sub(1)),
    );
    let row_x = inner_x.saturating_add(inner_width.saturating_sub(total) / 2);
    let confirm = Rect {
        x: row_x,
        y: row_y,
        width: confirm_width.min(inner_width),
        height: 1,
    };
    let cancel_x = row_x.saturating_add(confirm_width).saturating_add(2);
    let cancel_rect_width =
        cancel_width.min(inner_x.saturating_add(inner_width).saturating_sub(cancel_x));
    let cancel = Rect {
        x: cancel_x,
        y: row_y,
        width: cancel_rect_width,
        height: 1,
    };
    (confirm, cancel)
}

fn question_geometry_in(area: Rect, form: &QuestionForm, locale: Locale) -> QuestionGeometry {
    let controls_present = area.height >= 2;
    let content_top = area.y.saturating_add(1);
    let content_bottom = if controls_present {
        area.y.saturating_add(area.height).saturating_sub(1)
    } else {
        area.y.saturating_add(area.height)
    };
    let indent = content_indent(area.width);
    let content = Rect {
        x: area.x.saturating_add(indent),
        y: content_top,
        width: area.width.saturating_sub(indent),
        height: content_bottom.saturating_sub(content_top),
    };
    let question = form.current_question();
    let prompt_height = u16::try_from(wrapped_rows(&question.question, content.width))
        .unwrap_or(u16::MAX)
        .min(content.height);
    let mut option_rows = Vec::with_capacity(question.options.len());
    let mut y = content_top.saturating_add(prompt_height);
    for index in 0..question.options.len() {
        if y < content_bottom {
            option_rows.push((
                Rect {
                    x: content.x,
                    y,
                    width: content.width,
                    height: 1,
                },
                index,
            ));
        }
        y = y.saturating_add(1);
    }
    let other_row = (y < content_bottom).then_some(Rect {
        x: content.x,
        y,
        width: content.width,
        height: 1,
    });
    let (confirm, cancel) = if controls_present {
        let (confirm, cancel) = question_control_rects_in(area, form.is_last_question(), locale);
        (Some(confirm), Some(cancel))
    } else {
        (None, None)
    };
    QuestionGeometry {
        content,
        prompt_height,
        option_rows,
        other_row,
        confirm,
        cancel,
    }
}

#[cfg(test)]
fn question_geometry(area: Rect, form: &QuestionForm) -> QuestionGeometry {
    question_geometry_in(area, form, Locale::Zh)
}

fn question_hit_test(area: Rect, app: &AppState, column: u16, row: u16) -> Option<QuestionHit> {
    let form = app.pending_question.as_ref()?;
    let geometry = question_geometry_in(area, form, app.locale);
    if geometry
        .confirm
        .is_some_and(|rect| point_in_rect(rect, column, row))
    {
        return Some(QuestionHit::Confirm);
    }
    if geometry
        .cancel
        .is_some_and(|rect| point_in_rect(rect, column, row))
    {
        return Some(QuestionHit::Cancel);
    }
    for (rect, index) in &geometry.option_rows {
        if point_in_rect(*rect, column, row) {
            return Some(QuestionHit::Option(*index));
        }
    }
    if geometry
        .other_row
        .is_some_and(|rect| point_in_rect(rect, column, row))
    {
        return Some(QuestionHit::Other);
    }
    None
}

/// 分叉 / 导出的能力探测句柄（由 run_tui 启动时对后端探测一次）。
#[derive(Clone, Copy)]
struct SessionActions;

impl AppState {
    fn refresh_branch(&mut self) {
        let locale = self.locale;
        self.branch = self
            .session_info
            .as_ref()
            .and_then(|info| read_git_branch(&info.workspace, locale));
    }

    fn request_git_status(&mut self, force: bool) {
        if !force
            && self
                .last_git_request
                .is_some_and(|requested| requested.elapsed() < Duration::from_millis(500))
        {
            return;
        }
        let (Some(sender), Some(workspace)) = (
            self.git_request_sender.as_ref(),
            self.session_info
                .as_ref()
                .map(|info| info.workspace.clone()),
        ) else {
            return;
        };
        if sender.send(workspace).is_ok() {
            self.last_git_request = Some(Instant::now());
        }
    }

    fn poll_git_status(&mut self) {
        let Some(receiver) = self.git_status_receiver.as_ref() else {
            return;
        };
        while let Ok(status) = receiver.try_recv() {
            if let Some(branch) = status.branch.clone() {
                self.branch = Some(branch);
            }
            self.git_state = status;
        }
    }

    fn poll_activity(&mut self) {
        let Some(store) = self.activity_store.as_ref() else {
            return;
        };
        let status = store.status();
        let completed_changed = status.completed_count != self.last_activity_completed;
        self.last_activity_completed = status.completed_count;
        self.activity = status;
        if completed_changed {
            self.request_git_status(false);
        }
    }

    fn turn_summary_text(&self, elapsed: Duration) -> String {
        let locale = self.locale;
        let mut parts = vec![format!(
            "{} {}",
            locale.text("耗时", "elapsed"),
            format_elapsed(elapsed)
        )];
        if let Some(status) = self.usage_store.as_ref().map(|store| store.status()) {
            if let Some(output) = status.latest_output_tokens {
                parts.push(format!(
                    "{} {}",
                    locale.text("输出", "out"),
                    compact_count(output)
                ));
            }
            if let Some(speed) = status.latest_output_tokens_per_second {
                parts.push(format!(
                    "{} {speed:.1} tok/s",
                    locale.text("请求均速", "avg")
                ));
            }
            if let Some(cost) = status.latest_usd_cost_microusd {
                parts.push(format!(
                    "{} ${}.{:06} USD",
                    locale.text("费用", "cost"),
                    cost / 1_000_000,
                    cost % 1_000_000
                ));
            }
        }
        format!("{} · {}", locale.text("完成", "Done"), parts.join(" · "))
    }

    fn copy_last_assistant(&mut self) {
        let last = self
            .messages
            .iter()
            .rev()
            .find(|message| {
                message.role == MessageRole::Assistant && !message.content.trim().is_empty()
            })
            .map(|message| message.content.clone());
        match last {
            Some(content) => {
                self.pending_clipboard = Some(content);
                self.status = self
                    .locale
                    .text("已复制最后一条回复", "Copied last reply")
                    .to_string();
            }
            None => {
                self.status = self
                    .locale
                    .text("没有可复制的回复", "No reply to copy")
                    .to_string();
            }
        }
    }

    fn image_input_supported(&self) -> bool {
        self.session_info
            .as_ref()
            .is_some_and(|info| info.image_input_supported)
    }

    fn add_attachment(&mut self, attachment: ImageAttachment) {
        self.add_attachments(vec![attachment]);
    }

    fn add_attachments(&mut self, attachments: Vec<ImageAttachment>) {
        let mut candidate = self.attachments.clone();
        candidate.extend(attachments);
        if let Err(error) = dilu_core::validate_image_attachments(&candidate) {
            let message = match error {
                dilu_core::ImageError::TooMany => self
                    .locale
                    .text("图片数量已达上限（10 张）。", "Image limit reached (10)."),
                dilu_core::ImageError::TooLarge | dilu_core::ImageError::TotalTooLarge => {
                    self.locale.text(
                        "图片过大，单张上限 5 MB、总计 20 MB。",
                        "Image too large (5 MB each, 20 MB total).",
                    )
                }
                _ => self
                    .locale
                    .text("不支持的图片格式。", "Unsupported image format."),
            };
            self.status = message.to_string();
            return;
        }
        self.attachments = candidate;
        self.status = match self.locale {
            Locale::Zh => format!("已添加图片（{} 张）", self.attachments.len()),
            Locale::En => format!("Image added ({} total)", self.attachments.len()),
        };
    }

    fn request_clipboard_image(&mut self) {
        if self.clipboard_rx.is_some() {
            return;
        }
        self.status = self
            .locale
            .text("正在读取剪贴板图片...", "Reading clipboard image...")
            .to_string();
        self.clipboard_rx = Some(crate::clipboard_image::spawn_clipboard_reader());
    }

    fn poll_clipboard(&mut self) {
        let Some(receiver) = self.clipboard_rx.as_ref() else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.clipboard_rx = None;
                self.status = self
                    .locale
                    .text(
                        "读取剪贴板图片失败：后台读取线程异常退出。",
                        "Failed to read clipboard image: reader thread stopped unexpectedly.",
                    )
                    .to_string();
                return;
            }
        };
        self.clipboard_rx = None;
        // 读取期间界面可能进入审批、问题、用量面板或已请求退出；迟到结果不再
        // 改动草稿，只提示用户图片被丢弃。
        if self.exit_requested
            || self.usage_panel_open
            || self.pending_approval.is_some()
            || self.pending_question.is_some()
        {
            self.status = self
                .locale
                .text(
                    "图片已读取，但当前界面不可编辑，已丢弃。",
                    "Image read but the current screen is not editable; discarded.",
                )
                .to_string();
            return;
        }
        self.handle_clipboard_result(result);
    }

    fn handle_clipboard_result(
        &mut self,
        result: Result<
            crate::clipboard_image::ClipboardImage,
            crate::clipboard_image::ClipboardError,
        >,
    ) {
        match result {
            Ok(crate::clipboard_image::ClipboardImage::Image(image)) => {
                let mut image = image;
                let index = self.clipboard_next_index;
                self.clipboard_next_index += 1;
                let extension = match image.media_type.as_str() {
                    "image/jpeg" => "jpg",
                    "image/gif" => "gif",
                    "image/webp" => "webp",
                    _ => "png",
                };
                image.name = Some(format!("clipboard-{index}.{extension}"));
                self.add_attachment(image);
            }
            Ok(crate::clipboard_image::ClipboardImage::NoImage) => {
                self.status = self
                    .locale
                    .text(
                        "剪贴板中没有图片，可粘贴图片文件路径。",
                        "No image in clipboard; paste an image file path instead.",
                    )
                    .to_string();
            }
            Err(crate::clipboard_image::ClipboardError::Unavailable) => {
                self.status = self
                    .locale
                    .text(
                        "当前平台无法读取剪贴板图片。",
                        "Clipboard image reading is unavailable on this platform.",
                    )
                    .to_string();
            }
            Err(crate::clipboard_image::ClipboardError::Failed(detail)) => {
                self.status = match self.locale {
                    Locale::Zh => format!("读取剪贴板图片失败：{detail}"),
                    Locale::En => format!("Failed to read clipboard image: {detail}"),
                };
            }
        }
    }

    /// 不忙时直接发出；忙时入队（转 Queued 显示），回合结束后按序投递。
    fn submit(&mut self) -> Option<UserInput> {
        if !self.backend_available
            || self.exit_requested
            || (self.input.trim().is_empty() && self.attachments.is_empty())
        {
            return None;
        }
        if !self.attachments.is_empty() {
            if !self.image_input_supported() {
                self.status = self
                    .locale
                    .text(
                        "当前模型不支持图片输入。",
                        "The current model does not support image input.",
                    )
                    .to_string();
                return None;
            }
            if dilu_core::validate_image_attachments(&self.attachments).is_err() {
                self.status = self
                    .locale
                    .text("图片附件无效。", "The image attachment is invalid.")
                    .to_string();
                return None;
            }
        }

        let prompt = std::mem::take(&mut self.input);
        let attachments = std::mem::take(&mut self.attachments);
        let input = UserInput::new(prompt.clone(), attachments);
        if self.busy {
            // 运行中注入：同一条排队消息同步进内核队列，工具边界即注入
            // （回合结束后 finish 照常 pop——若本轮未到边界，两边队列各有一份，
            // finish 投递进 journal 前内核 drain 会先消费注入份，结果仍一条）。
            let seq = self.next_injection_seq;
            self.next_injection_seq += 1;
            if let Some(queue) = self.injection_queue.as_ref()
                && let Ok(mut pending) = queue.lock()
            {
                pending.push_back(dilu_core::agent::QueuedInjection {
                    seq,
                    prompt: prompt.clone(),
                    attachments: input.attachments.clone(),
                });
            }
            self.queued.push_back((seq, input.clone()));
            self.messages.push(UiMessage {
                role: MessageRole::Queued,
                content: prompt,
                attachments: input.attachments,
            });
            self.status = match self.locale {
                Locale::Zh => format!("处理中...（{} 条排队）", self.queued.len()),
                Locale::En => format!("Working... ({} queued)", self.queued.len()),
            };
            return None;
        }

        self.messages.push(UiMessage {
            role: MessageRole::User,
            content: prompt,
            attachments: input.attachments.clone(),
        });
        self.busy = true;
        self.ctrl_c_armed = false;
        self.turn_started_at = Some(Instant::now());
        self.turn_summary = None;
        self.request_git_status(false);
        self.status = self.locale.text("处理中...", "Working...").to_string();
        Some(input)
    }

    /// 回合结束：展示结果；若有排队消息，取最早一条继续投递并返回它。
    fn finish(
        &mut self,
        result: Result<String, BackendError>,
        session_error: bool,
        unpersisted_response: Option<String>,
    ) -> Option<UserInput> {
        if !self.busy {
            return None;
        }

        self.busy = false;
        self.ctrl_c_armed = false;
        let elapsed = self.turn_started_at.take().map(|started| started.elapsed());
        match result {
            Ok(response) => {
                self.messages.push(UiMessage {
                    role: MessageRole::Assistant,
                    content: response,
                    attachments: Vec::new(),
                });
                self.turn_summary = elapsed.map(|elapsed| self.turn_summary_text(elapsed));
                self.status = self.locale.text("就绪", "Ready").to_string();
            }
            Err(error) => {
                self.turn_summary = None;
                if session_error {
                    self.backend_available = false;
                    self.queued.clear();
                    if let Some(response) = unpersisted_response {
                        self.messages.push(UiMessage {
                            role: MessageRole::Assistant,
                            content: response,
                            attachments: Vec::new(),
                        });
                    }
                }
                let message = match error {
                    BackendError::Unavailable => self
                        .locale
                        .text("后端不可用。", "Backend unavailable.")
                        .to_owned(),
                    BackendError::Failed if session_error => {
                        self.locale.session_error_text().to_owned()
                    }
                    BackendError::Failed => {
                        self.locale.text("请求失败。", "Request failed.").to_owned()
                    }
                    BackendError::ContextOverflow(text) => text,
                };
                self.messages.push(UiMessage {
                    role: MessageRole::Error,
                    content: message.to_string(),
                    attachments: Vec::new(),
                });
                self.status = message.to_string();
            }
        }
        if self.exit_requested {
            self.should_quit = true;
            return None;
        }

        // 排队消息接续投递 + 注入对账：busy 提交的镜像有两份（UI queued +
        // 注入队列）。内核 drain-all：镜像不在注入队列 = 已被内核工具边界消费，
        // 丢弃镜像、不作为新回合重发（规格硬语义）；镜像仍在注入队列 = 未消费，
        // 转正为下一回合投递并从注入队列移除（防同回合内再次注入重复）。
        // 后端不支持注入（句柄 None）时走既有接续投递。
        if self.injection_queue.is_some() {
            // 对账按序号（收敛J）：镜像与注入队列同 seq 生成，重复内容不再
            // 依赖内容相等比对（旧实现是已知歧义边界，已消除）。
            while let Some((seq, front)) = self.queued.front().cloned() {
                if self.injection_queue_contains(seq) {
                    self.queued.pop_front();
                    self.remove_from_injection_queue(seq);
                    self.busy = true;
                    self.turn_started_at = Some(Instant::now());
                    self.status = self.locale.text("处理中...", "Working...").to_string();
                    return Some(front);
                }
                self.queued.pop_front();
            }
            return None;
        }
        if let Some((_, next)) = self.queued.pop_front() {
            self.busy = true;
            self.turn_started_at = Some(Instant::now());
            self.status = self.locale.text("处理中...", "Working...").to_string();
            return Some(next);
        }
        None
    }

    /// 序号是否仍在注入队列中等待内核消费（对账按序号，收敛J）。
    fn injection_queue_contains(&self, seq: u64) -> bool {
        self.injection_queue
            .as_ref()
            .and_then(|queue| queue.lock().ok())
            .is_some_and(|pending| pending.iter().any(|queued| queued.seq == seq))
    }

    /// 从注入队列移除一条（转正投递时调用，防止该消息再被边界注入重复）。
    fn remove_from_injection_queue(&self, seq: u64) {
        if let Some(queue) = self.injection_queue.as_ref()
            && let Ok(mut pending) = queue.lock()
            && let Some(position) = pending.iter().position(|queued| queued.seq == seq)
        {
            pending.remove(position);
        }
    }
}

struct TerminalSession {
    raw_mode_enabled: bool,
    alternate_screen_enabled: bool,
    cursor_hidden: bool,
    mouse_capture_enabled: bool,
    bracketed_paste_enabled: bool,
    keyboard_enhancement_enabled: bool,
}

impl TerminalSession {
    fn enter() -> io::Result<Self> {
        let mut session = Self {
            raw_mode_enabled: false,
            alternate_screen_enabled: false,
            cursor_hidden: false,
            mouse_capture_enabled: false,
            bracketed_paste_enabled: false,
            keyboard_enhancement_enabled: false,
        };
        enable_raw_mode()?;
        session.raw_mode_enabled = true;
        let mut stdout = io::stdout();
        stdout.execute(EnterAlternateScreen)?;
        session.alternate_screen_enabled = true;
        stdout.execute(Hide)?;
        session.cursor_hidden = true;
        // 开启括号粘贴：多行粘贴作为一次事件送达，不触发 Enter 直接发送。
        if stdout.execute(EnableBracketedPaste).is_ok() {
            session.bracketed_paste_enabled = true;
        }
        // 让支持 Kitty 键盘协议的终端把 Shift+Enter 与普通 Enter 区分开；
        // 不支持的终端会忽略该序列，此时退化为普通 Enter，不能阻断启动。
        if stdout
            .execute(PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES,
            ))
            .is_ok()
        {
            session.keyboard_enhancement_enabled = true;
        }
        Ok(session)
    }

    fn set_mouse_capture(&mut self, enabled: bool) -> io::Result<()> {
        if self.mouse_capture_enabled == enabled {
            return Ok(());
        }
        let mut stdout = io::stdout();
        if enabled {
            self.mouse_capture_enabled = true;
            stdout.execute(EnableMouseCapture)?;
        } else {
            stdout.execute(DisableMouseCapture)?;
            self.mouse_capture_enabled = false;
        }
        Ok(())
    }

    fn restore(&mut self) -> io::Result<()> {
        let mut first_error = None;
        let mut stdout: Stdout = io::stdout();
        if self.mouse_capture_enabled {
            match stdout.execute(DisableMouseCapture) {
                Ok(_) => self.mouse_capture_enabled = false,
                Err(error) => first_error = Some(error),
            }
        }
        if self.bracketed_paste_enabled {
            match stdout.execute(DisableBracketedPaste) {
                Ok(_) => self.bracketed_paste_enabled = false,
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        if self.keyboard_enhancement_enabled {
            match stdout.execute(PopKeyboardEnhancementFlags) {
                Ok(_) => self.keyboard_enhancement_enabled = false,
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        if self.cursor_hidden {
            match stdout.execute(Show) {
                Ok(_) => self.cursor_hidden = false,
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        if self.alternate_screen_enabled {
            match stdout.execute(LeaveAlternateScreen) {
                Ok(_) => self.alternate_screen_enabled = false,
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        if self.raw_mode_enabled {
            match disable_raw_mode() {
                Ok(()) => self.raw_mode_enabled = false,
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

impl Drop for TerminalSession {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Arc;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use dilu_core::UserInput;
    use dilu_core::user_question::UserQuestionOutcome;
    use ratatui::style::Color;

    use super::TUI_SESSION_ERROR_TEXT as SESSION_ERROR_TEXT;
    use super::paint;
    use super::{
        AppState, BackendError, ContextWindowScope, CostKind, CostSummary, MessageRole, UsageStore,
        UsageSummary,
    };

    fn app_with_input(input: &str) -> AppState {
        AppState {
            input: input.to_string(),
            ..AppState::default()
        }
    }

    #[test]
    fn submits_the_original_nonblank_prompt_once() {
        let mut app = app_with_input("  fix this  ");

        assert_eq!(
            app.submit(),
            Some(UserInput::text("  fix this  ".to_string()))
        );
        assert_eq!(app.input, "");
        assert!(app.busy);
        assert_eq!(app.messages[0].role, MessageRole::User);
        assert_eq!(app.messages[0].content, "  fix this  ");
        assert_eq!(app.submit(), None);
    }

    #[test]
    fn ignores_blank_prompt_without_clearing_input() {
        let mut app = app_with_input(" \t ");

        assert_eq!(app.submit(), None);
        assert_eq!(app.input, " \t ");
        assert!(!app.busy);
        assert!(app.messages.is_empty());
    }

    #[test]
    fn queues_prompt_while_busy_and_delivers_after_turn_finishes() {
        let mut app = app_with_input("first");
        assert_eq!(app.submit(), Some(UserInput::text("first".to_string())));
        app.input = "second".to_string();

        // 忙时提交不再拒绝：入队、转 Queued 显示、不并发发请求
        assert_eq!(app.submit(), None);
        assert_eq!(app.input, "");
        assert_eq!(
            app.messages.last().map(|m| m.role),
            Some(MessageRole::Queued)
        );
        assert!(app.busy);

        // 回合结束：排队消息按序接续投递
        let next = app.finish(Ok("done".to_string()), false, None);
        assert_eq!(
            next.as_ref().map(|input| input.text.as_str()),
            Some("second")
        );
        assert!(app.busy);
        let next = app.finish(Ok("done 2".to_string()), false, None);
        assert_eq!(next, None);
        assert!(!app.busy);
    }

    #[test]
    fn queued_prompts_keep_submission_order() {
        let mut app = app_with_input("first");
        assert_eq!(app.submit(), Some(UserInput::text("first".to_string())));
        for prompt in ["second", "third"] {
            app.input = prompt.to_string();
            app.submit();
        }

        let next = app.finish(Ok("a".to_string()), false, None);
        assert_eq!(
            next.as_ref().map(|input| input.text.as_str()),
            Some("second")
        );
        let next = app.finish(Ok("b".to_string()), false, None);
        assert_eq!(
            next.as_ref().map(|input| input.text.as_str()),
            Some("third")
        );
        let next = app.finish(Ok("c".to_string()), false, None);
        assert_eq!(next, None);
    }

    #[test]
    fn interrupt_key_only_triggers_while_busy() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, _receiver) = mpsc::channel();
        let mut app = AppState::default();
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());

        // 不忙：触发无效果
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(!handle.is_triggered());

        // 忙：触发标志置位，状态提示打断中
        app.busy = true;
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(handle.is_triggered());
        assert_eq!(app.status, "正在打断...");
    }

    #[test]
    fn usage_panel_does_not_swallow_busy_interrupt_keys() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, _receiver) = mpsc::channel();
        for key in [
            super::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            super::KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
        ] {
            let handle = dilu_core::agent::InterruptFlag::new();
            let mut app = AppState {
                busy: true,
                interrupt_handle: Some(handle.clone()),
                usage_panel_open: true,
                ..AppState::default()
            };

            super::handle_key(&mut app, key, &commands);

            assert!(handle.is_triggered());
            assert!(app.usage_panel_open);
        }
    }

    #[test]
    fn ctrl_c_exits_when_idle_and_interrupts_then_exits_while_busy() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, _receiver) = mpsc::channel();
        let mut app = AppState::default();
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.exit_requested);
        assert!(app.should_quit);

        let mut app = AppState::default();
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());
        app.busy = true;
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(handle.is_triggered());
        assert!(app.ctrl_c_armed);
        assert!(!app.exit_requested);
        assert!(!app.should_quit);
        assert_eq!(app.status, "正在打断...（再按 Ctrl+C 退出）");

        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.exit_requested);
        assert!(app.should_quit);
        assert!(app.busy);
    }

    #[test]
    fn esc_interrupts_busy_turn_and_ctrl_d_exits_only_with_empty_idle_input() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, _receiver) = mpsc::channel();
        let mut app = AppState::default();
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());

        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &commands,
        );
        assert!(!handle.is_triggered());

        app.busy = true;
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &commands,
        );
        assert!(handle.is_triggered());
        assert_eq!(app.status, "正在打断...");

        let mut app = AppState {
            input: "draft".to_string(),
            ..AppState::default()
        };
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(!app.should_quit);
        assert_eq!(app.input, "draft");

        let mut app = AppState::default();
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.exit_requested);
        assert!(app.should_quit);
    }

    #[test]
    fn fork_and_export_keys_dispatch_only_when_idle_and_capable() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState::default();

        // 后端不支持动作：键位静默，不发命令。
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(receiver.try_recv().is_err());

        // 支持动作 + 空闲：Ctrl+F / Ctrl+E 分别发出分叉、导出命令。
        app.session_actions = Some(super::SessionActions);
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::ForkLastUser)
        ));
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::ExportTranscript)
        ));

        // 忙时忽略：不发命令（活跃 turn 不可改历史）。
        app.busy = true;
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL),
            &commands,
        );
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn session_error_clears_queued_prompts() {
        let mut app = app_with_input("first");
        app.submit();
        app.input = "second".to_string();
        app.submit();
        assert_eq!(app.queued.len(), 1);

        let next = app.finish(Err(BackendError::Failed), true, Some("partial".to_string()));
        assert_eq!(next, None);
        assert!(app.queued.is_empty());
        assert!(!app.backend_available);
    }

    #[test]
    fn persistent_status_bar_shows_model_usage_workspace_and_branch() {
        let temp = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(temp.path().join(".git")).expect("git dir");
        std::fs::write(
            temp.path().join(".git/HEAD"),
            "ref: refs/heads/ui-status-test\n",
        )
        .expect("git head");
        let store = Arc::new(UsageStore::new());
        send_usage_event(
            &store,
            "provider.openai",
            "gpt-5",
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        let mut app = AppState {
            session_info: Some(super::SessionInfo {
                model: "gpt-5".to_string(),
                workspace: temp.path().to_path_buf(),
                resources: super::SessionResources::default(),
                image_input_supported: false,
            }),
            usage_store: Some(Arc::clone(&store)),
            messages: vec![super::UiMessage {
                role: MessageRole::Assistant,
                content: "done".to_string(),
                attachments: Vec::new(),
            }],
            ..AppState::default()
        };
        app.refresh_branch();

        let text = render_tui_text(&app, 140, 32);
        for expected in [
            "gpt-5",
            "输入 200",
            "输出 100",
            "缓存命中 40%",
            "思考 20",
            "请求均速 100.0 tok/s",
            "上下文 0.2%",
            "200/128.0k",
            "ui-status-test",
        ] {
            assert!(text.contains(expected), "missing {expected:?}: {text}");
        }
        assert!(!text.contains("Last:"), "{text}");
        assert!(!text.contains("usage unknown"), "{text}");
        assert!(!text.contains("Prompt"), "{text}");

        // 无模型、无用量、无工作区时不伪造数值，也不展示占位横杠。
        let empty = render_tui_text(&AppState::default(), 140, 32);
        assert!(empty.contains("◆ 未提供"), "{empty}");
        assert!(!empty.contains("输入 —"), "{empty}");
        assert!(!empty.contains('—'), "{empty}");
        assert!(!empty.contains('─'), "{empty}");
        assert!(empty.contains("就绪"), "{empty}");
    }

    #[test]
    fn empty_session_hides_composer_rule_and_metrics_until_first_reply() {
        let mut app = AppState::default();
        let empty = render_tui_text(&app, 80, 24);
        assert!(!empty.contains('─'), "{empty}");
        assert!(!empty.contains('—'), "{empty}");
        assert!(!empty.contains("输入 "), "{empty}");

        app.messages.push(super::UiMessage {
            role: MessageRole::User,
            content: "hello".to_string(),
            attachments: Vec::new(),
        });
        let waiting = render_tui_text(&app, 80, 24);
        assert!(!waiting.contains('─'), "{waiting}");
        assert!(!waiting.contains("输入 "), "{waiting}");

        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "hi".to_string(),
            attachments: Vec::new(),
        });
        let replied = render_tui_text(&app, 80, 24);
        assert!(replied.contains('─'), "{replied}");
        assert!(!replied.contains('—'), "{replied}");
    }

    #[test]
    fn renders_input_transcript_and_status() {
        let mut app = app_with_input("next step");
        app.submit();

        let output = render_tui_text(&app, 60, 12);
        assert!(output.contains("next step"));
        assert!(output.contains("处理中..."));
        assert!(!output.contains("用户"));
        assert!(!output.contains("◆ dilu"));

        let resized_output = render_tui_text(&app, 80, 16);
        assert!(resized_output.contains("next step"));
    }

    #[test]
    fn wide_empty_tui_shows_branded_header_centered_hero_and_flat_composer() {
        let app = AppState::default();
        let text = render_tui_text(&app, 80, 24);

        for expected in ["◆ dilu", "终端 AI 编程助手", "❯", "▏", "◆ 未提供", "就绪"]
        {
            assert!(text.contains(expected), "missing {expected:?} in {text:?}");
        }
        for absent in [
            "╭",
            "╰",
            "对话",
            "❯ 输入",
            "在下方输入一条消息开始。",
            "在下方输入消息开始。",
            "输入消息...",
        ] {
            assert!(!text.contains(absent), "unexpected {absent:?} in {text:?}");
        }
    }

    #[test]
    fn empty_state_lists_only_loaded_resources() {
        let app = AppState {
            session_info: Some(super::SessionInfo {
                model: "gpt-5".to_string(),
                workspace: std::path::PathBuf::from("/tmp/work"),
                resources: super::SessionResources {
                    project_instructions: vec!["AGENTS.md".to_string()],
                    skills: vec!["commit-message".to_string()],
                    memory: true,
                    mcp_servers: vec!["fs".to_string()],
                    hooks: 2,
                    lsp: Some("rust-analyzer".to_string()),
                    trace: false,
                },
                image_input_supported: true,
            }),
            ..AppState::default()
        };
        let text = render_tui_text(&app, 80, 24);
        assert!(text.contains("[上下文] AGENTS.md · 记忆"), "{text}");
        assert!(text.contains("[技能] commit-message"), "{text}");
        assert!(
            text.contains("[扩展] fs · LSP rust-analyzer · 2 个钩子"),
            "{text}"
        );
        assert!(!text.contains("跟踪"), "{text}");

        let empty = render_tui_text(&AppState::default(), 80, 24);
        assert!(!empty.contains("[上下文]"), "{empty}");
        assert!(!empty.contains("[技能]"), "{empty}");
        assert!(!empty.contains("[扩展]"), "{empty}");

        let english = AppState {
            locale: super::Locale::En,
            session_info: app.session_info.clone(),
            ..AppState::default()
        };
        let text = render_tui_text(&english, 80, 24);
        assert!(text.contains("[Context] AGENTS.md · memory"), "{text}");
        assert!(text.contains("[Skills] commit-message"), "{text}");
        assert!(
            text.contains("[Extensions] fs · LSP rust-analyzer · 2 hooks"),
            "{text}"
        );
        assert!(!text.contains("上下文"), "{text}");
    }

    #[test]
    fn user_messages_render_as_full_width_tinted_blocks() {
        use ratatui::{Terminal, backend::TestBackend};

        let app = AppState {
            messages: vec![
                super::UiMessage {
                    role: MessageRole::User,
                    content: "hello".to_string(),
                    attachments: Vec::new(),
                },
                super::UiMessage {
                    role: MessageRole::Assistant,
                    content: "world".to_string(),
                    attachments: Vec::new(),
                },
            ],
            ..AppState::default()
        };
        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw UI");
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        let cells = buffer.content();
        let user_row = cells
            .chunks(width)
            .find(|row| row.iter().any(|cell| cell.symbol() == "h"))
            .expect("user message row");
        assert!(
            user_row
                .iter()
                .all(|cell| cell.bg == super::USER_MESSAGE_BG)
        );
        let assistant_row = cells
            .chunks(width)
            .find(|row| row.iter().any(|cell| cell.symbol() == "w"))
            .expect("assistant row");
        assert!(
            assistant_row
                .iter()
                .all(|cell| cell.bg == paint(Color::Reset))
        );
    }

    #[test]
    fn wide_decision_panels_render_flat_surfaces() {
        let app = AppState {
            pending_approval: Some("write file".to_string()),
            ..Default::default()
        };
        let approval = render_tui_text(&app, 60, 12);
        assert!(approval.contains("▌ 批准请求"));
        assert!(approval.contains("批准"));
        assert!(approval.contains("> 拒绝"));
        assert!(!approval.contains("╭"), "{approval}");
        assert!(!approval.contains("╰"), "{approval}");

        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "Alpha"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let _receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
        let question = render_tui_text(&app, 80, 24);
        assert!(question.contains("▌ 问题 1/1"), "{question}");
        assert!(question.contains("问题 1/1"), "{question}");
        assert!(!question.contains("╭"), "{question}");
        assert!(!question.contains("╰"), "{question}");
    }

    #[test]
    fn renderer_labels_message_roles_and_approval_state() {
        let mut app = AppState::default();
        for (role, content) in [
            (MessageRole::User, "user body"),
            (MessageRole::Assistant, "assistant body"),
            (MessageRole::System, "system body"),
            (MessageRole::Approval, "approval body"),
            (MessageRole::Error, "error body"),
        ] {
            app.messages.push(super::UiMessage {
                role,
                content: content.to_string(),
                attachments: Vec::new(),
            });
        }

        let output = render_tui_text(&app, 60, 30);

        for label in ["系统", "批准", "错误"] {
            assert!(
                output.contains(label),
                "missing role label {label:?}: {output:?}"
            );
        }
        for body in ["user body", "assistant body"] {
            assert!(output.contains(body), "missing body {body:?}: {output:?}");
        }
        assert!(!output.contains("用户"), "{output:?}");
        assert!(!output.contains("助手"), "{output:?}");
    }

    #[test]
    fn pending_approval_shows_request_and_decision_actions() {
        let app = AppState {
            pending_approval: Some("approve file write to REQUEST-7FD2".to_string()),
            status: "需要批准。".to_string(),
            ..AppState::default()
        };

        for (width, height) in [(60, 12), (24, 8)] {
            let output = render_tui_text(&app, width, height);
            assert!(
                output.contains("REQUEST-7FD2"),
                "approval request missing at {width}x{height}: {output:?}"
            );
            assert!(
                output.contains("批准") && output.contains("拒绝"),
                "approval actions missing at {width}x{height}: {output:?}"
            );
            let request_position = output.find("REQUEST-7FD2").expect("approval request");
            let prompt_position = output.find('❯').expect("prompt region");
            assert!(
                request_position < prompt_position,
                "approval request should appear above the composer at {width}x{height}: {output:?}"
            );
        }
    }

    #[test]
    fn pending_approval_shows_deny_as_the_default_focus() {
        let app = AppState {
            pending_approval: Some("approve file write".to_string()),
            ..AppState::default()
        };

        let output = render_tui_text(&app, 60, 12);

        assert!(
            output.contains("> 拒绝"),
            "default deny focus missing: {output:?}"
        );
        assert!(
            output.contains("批准"),
            "approve action missing: {output:?}"
        );
        assert!(
            !output.contains("> 批准"),
            "approve must not be focused by default: {output:?}"
        );
    }

    fn run_approval_with_keys(
        keys: &[crossterm::event::KeyEvent],
    ) -> dilu_core::approval::PromptOutcome {
        use dilu_core::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome, PromptRequest,
        };
        use dilu_core::tools::PermissionTier;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }

        let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 1);
        let channel = gate.test_channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || {
            ApprovalGateway::prompt(
                waiting_gate.as_ref(),
                PromptRequest {
                    action_kind: "test".to_string(),
                    target_digest: None,
                    summary: "write a file".to_string(),
                    rationale: None,
                },
            )
        });
        let started = Instant::now();
        let request = loop {
            if let Some(request) = channel.try_recv_request() {
                break request;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "approval request was not sent"
            );
            std::thread::yield_now();
        };

        let mut app = AppState {
            pending_approval: Some(request),
            ..AppState::default()
        };
        let (commands, _receiver) = mpsc::channel();
        for key in keys.iter().copied() {
            super::route_key(&mut app, key, &commands, Some(&channel));
        }
        let outcome = waiting.join().expect("approval prompt thread");
        assert!(
            !matches!(outcome, PromptOutcome::TimedOut),
            "approval selection did not resolve before timeout"
        );
        outcome
    }

    #[test]
    fn approval_keys_keep_shortcuts_and_enter_uses_the_focused_action() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use dilu_core::approval::PromptOutcome;

        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
        let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);

        assert!(matches!(
            run_approval_with_keys(&[enter]),
            PromptOutcome::Declined
        ));
        assert!(matches!(
            run_approval_with_keys(&[down, enter]),
            PromptOutcome::Approved
        ));
        assert!(matches!(
            run_approval_with_keys(&[up, enter]),
            PromptOutcome::Approved
        ));
        assert!(matches!(
            run_approval_with_keys(&[down, up, enter]),
            PromptOutcome::Declined
        ));
        assert!(matches!(
            run_approval_with_keys(&[KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE)]),
            PromptOutcome::Approved
        ));
        assert!(matches!(
            run_approval_with_keys(&[KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE)]),
            PromptOutcome::Declined
        ));
        assert!(matches!(
            run_approval_with_keys(&[KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)]),
            PromptOutcome::Declined
        ));
    }

    #[test]
    fn escape_declines_and_interrupts_approval_without_closing_usage_panel() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use dilu_core::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome, PromptRequest,
        };
        use dilu_core::tools::PermissionTier;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }

        let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 1);
        let channel = gate.test_channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || {
            ApprovalGateway::prompt(
                waiting_gate.as_ref(),
                PromptRequest {
                    action_kind: "test".to_string(),
                    target_digest: None,
                    summary: "write a file".to_string(),
                    rationale: None,
                },
            )
        });
        let started = Instant::now();
        let request = loop {
            if let Some(request) = channel.try_recv_request() {
                break request;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "approval request was not sent"
            );
            std::thread::yield_now();
        };
        let mut app = AppState {
            busy: true,
            pending_approval: Some(request),
            usage_panel_open: true,
            interrupt_handle: Some(dilu_core::agent::InterruptFlag::new()),
            ..AppState::default()
        };
        let interrupt_handle = app.interrupt_handle.clone().expect("interrupt handle");
        let (commands, _receiver) = mpsc::channel();

        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &commands,
            Some(&channel),
        );

        assert!(app.pending_approval.is_none());
        assert!(app.usage_panel_open);
        assert!(interrupt_handle.is_triggered());
        assert!(matches!(
            waiting.join().expect("approval prompt thread"),
            PromptOutcome::Declined
        ));
    }

    #[test]
    fn ctrl_i_declines_pending_approval_before_interrupting_with_usage_open() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use dilu_core::approval::{ApprovalDecision, ApprovalInterceptor};
        use std::sync::mpsc;

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: dilu_core::tools::PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }

        let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 1);
        let channel = gate.test_channel();
        let handle = dilu_core::agent::InterruptFlag::new();
        let mut app = AppState {
            busy: true,
            pending_approval: Some("write a file".to_string()),
            usage_panel_open: true,
            interrupt_handle: Some(handle.clone()),
            ..AppState::default()
        };
        let (commands, _receiver) = mpsc::channel();

        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
            &commands,
            Some(&channel),
        );

        assert!(handle.is_triggered());
        assert!(app.pending_approval.is_none());
        assert!(app.usage_panel_open);
        assert!(
            app.messages
                .last()
                .is_some_and(|message| { message.content == "已拒绝：write a file" })
        );
    }

    fn run_approval_with_mouse_click(
        width: u16,
        height: u16,
        click: Option<bool>,
    ) -> (bool, dilu_core::approval::PromptOutcome) {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use dilu_core::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptRequest,
        };
        use dilu_core::tools::PermissionTier;
        use std::time::{Duration, Instant};

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }

        let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 1);
        let channel = gate.test_channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = std::thread::spawn(move || {
            ApprovalGateway::prompt(
                waiting_gate.as_ref(),
                PromptRequest {
                    action_kind: "test".to_string(),
                    target_digest: None,
                    summary: "write a file".to_string(),
                    rationale: None,
                },
            )
        });
        let started = Instant::now();
        let request = loop {
            if let Some(request) = channel.try_recv_request() {
                break request;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "approval request was not sent"
            );
            std::thread::yield_now();
        };
        let mut app = AppState {
            pending_approval: Some(request),
            ..AppState::default()
        };
        let area = ratatui::layout::Rect::new(0, 0, width, height);
        let decision_area = super::layout_areas(area, &app)[2];
        let action_row = super::approval_action_row(decision_area).expect("approval action row");
        let (deny, approve) = super::approval_action_regions(action_row);
        let (column, row) = match click {
            Some(true) => (approve.x + 1, approve.y),
            Some(false) => (deny.x + 1, deny.y),
            None => (0, 0),
        };
        super::route_mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: KeyModifiers::NONE,
            },
            ratatui::layout::Rect::new(0, 0, width, height),
            Some(&channel),
        );
        let still_pending = app.pending_approval.is_some();
        let outcome = waiting.join().expect("approval prompt thread");
        (still_pending, outcome)
    }

    #[test]
    fn mouse_clicks_select_the_matching_approval_action() {
        use dilu_core::approval::PromptOutcome;

        let (pending, approved) = run_approval_with_mouse_click(60, 12, Some(true));
        assert!(!pending);
        assert!(matches!(approved, PromptOutcome::Approved));

        let (pending, denied) = run_approval_with_mouse_click(60, 12, Some(false));
        assert!(!pending);
        assert!(matches!(denied, PromptOutcome::Declined));

        let (pending, approved) = run_approval_with_mouse_click(24, 8, Some(true));
        assert!(!pending);
        assert!(matches!(approved, PromptOutcome::Approved));

        let (pending, denied) = run_approval_with_mouse_click(24, 8, Some(false));
        assert!(!pending);
        assert!(matches!(denied, PromptOutcome::Declined));
    }

    #[test]
    fn mouse_click_outside_approval_actions_keeps_the_request_pending() {
        use dilu_core::approval::PromptOutcome;

        let (pending, outcome) = run_approval_with_mouse_click(60, 12, None);

        assert!(pending);
        assert!(matches!(outcome, PromptOutcome::TimedOut));
    }

    #[test]
    fn ordinary_message_bodies_keep_terminal_default_colors() {
        for role in [
            MessageRole::User,
            MessageRole::Queued,
            MessageRole::BtwQuestion,
            MessageRole::Assistant,
            MessageRole::System,
        ] {
            assert_eq!(role.content_style(), ratatui::style::Style::default());
        }
        assert_eq!(
            MessageRole::Approval.content_style(),
            ratatui::style::Style::default().fg(paint(Color::Yellow))
        );
        assert_eq!(
            MessageRole::Error.content_style(),
            ratatui::style::Style::default().fg(paint(Color::Red))
        );
    }

    #[test]
    fn shows_the_end_of_a_long_prompt_with_a_caret() {
        use ratatui::{Terminal, backend::TestBackend};

        let app = app_with_input("a prompt longer than the input width and ending here");
        let backend = TestBackend::new(25, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw UI");
        let output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        assert!(output.contains("ending here▏"));
        assert!(!output.contains("a prompt longer"));
    }

    /// 3 列终端去掉侧边框后可完整显示短输入与插入符。
    #[test]
    fn keeps_the_prompt_ending_visible_in_a_three_column_terminal() {
        use ratatui::{Terminal, backend::TestBackend};

        let app = app_with_input("hi");
        let backend = TestBackend::new(3, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw UI");
        let buffer = terminal.backend().buffer();
        let prompt_row = buffer
            .content()
            .chunks_exact(buffer.area().width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .find(|text| text.contains("hi"))
            .expect("prompt content row");

        assert!(prompt_row.contains("hi▏"), "prompt row: {prompt_row:?}");
    }

    #[test]
    fn keeps_the_latest_message_visible_when_transcript_grows() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = AppState::default();
        for content in [
            "old request",
            "old response",
            "recent request",
            "latest response",
        ] {
            let role = if content.contains("response") {
                MessageRole::Assistant
            } else {
                MessageRole::User
            };
            app.messages.push(super::UiMessage {
                role,
                content: content.to_string(),
                attachments: Vec::new(),
            });
        }

        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw UI");
        let output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        assert!(output.contains("latest response"));
    }

    #[test]
    fn long_wrapped_transcript_keeps_latest_line_visible() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = AppState::default();
        for index in 0..6 {
            app.messages.push(super::UiMessage {
                role: MessageRole::Assistant,
                content: format!("{index:02}{}LATEST", "x".repeat(30)),
                attachments: Vec::new(),
            });
        }

        let backend = TestBackend::new(22, 10);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw UI");
        let output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        assert!(output.contains("LATEST"), "output: {output:?}");
    }

    #[test]
    fn short_terminal_keeps_status_latest_reply_and_prompt_visible() {
        let mut app = app_with_input("keep prompt");
        app.busy = true;
        app.status = "处理中...".to_string();
        app.messages = vec![
            super::UiMessage {
                role: MessageRole::User,
                content: "old request".to_string(),
                attachments: Vec::new(),
            },
            super::UiMessage {
                role: MessageRole::Assistant,
                content: "latest reply".to_string(),
                attachments: Vec::new(),
            },
        ];

        let output = render_tui_text(&app, 18, 6);
        for expected in ["处理中...", "latest reply", "keep prompt"] {
            assert!(
                output.contains(expected),
                "missing {expected:?}: {output:?}"
            );
        }
    }

    #[test]
    fn narrow_footer_keeps_action_hints_and_drops_usage_summary() {
        let mut app = app_with_input("prompt");
        app.busy = true;
        app.status = "处理中...".to_string();

        let output = render_tui_text(&app, 24, 8);

        assert!(output.contains("处理中..."), "output: {output:?}");
        assert!(output.contains("Esc 打断"), "output: {output:?}");
        assert!(!output.contains("Last: usage"), "output: {output:?}");
    }

    #[test]
    fn ctrl_c_while_approval_pending_declines_and_interrupts() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use dilu_core::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome, PromptRequest,
        };
        use std::sync::mpsc;

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: dilu_core::tools::PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }
        let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 5);
        let channel = gate.test_channel();
        let waiting = std::thread::spawn(move || {
            ApprovalGateway::prompt(
                gate.as_ref(),
                PromptRequest {
                    action_kind: "test".to_string(),
                    target_digest: None,
                    summary: "write a".to_string(),
                    rationale: None,
                },
            )
        });

        let (commands, _receiver) = mpsc::channel();
        let mut app = AppState {
            busy: true,
            ..AppState::default()
        };
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());
        app.pending_approval = Some("write a".to_string());
        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
            Some(&channel),
        );
        assert!(handle.is_triggered());
        assert!(app.pending_approval.is_none());
        assert!(app.ctrl_c_armed);
        assert!(!app.exit_requested);
        assert_eq!(app.status, "正在打断...（再按 Ctrl+C 退出）");
        let outcome = waiting.join().expect("approval thread");
        assert!(matches!(outcome, PromptOutcome::Declined));
    }

    #[test]
    fn keyboard_events_edit_submit_and_exit() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState::default();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE),
            &commands,
        );
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            &commands,
        );
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(
            receiver.try_recv().ok(),
            Some(super::BackendCommand::Prompt(UserInput::text(
                "hi".to_owned()
            )))
        );

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.ctrl_c_armed);
        assert!(!app.exit_requested);
        assert!(app.busy);

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.exit_requested);
        assert!(app.busy);
        assert!(app.should_quit);
    }

    #[test]
    fn shift_enter_inserts_newline_without_sending() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState::default();
        for character in "first".chars() {
            super::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                &commands,
            );
        }
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT),
            &commands,
        );
        assert_eq!(app.input, "first\n");
        assert!(app.messages.is_empty());
        assert!(receiver.try_recv().is_err());

        for character in "second".chars() {
            super::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                &commands,
            );
        }
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(
            receiver.try_recv().ok(),
            Some(super::BackendCommand::Prompt(UserInput::text(
                "first\nsecond".to_owned()
            )))
        );
    }

    #[test]
    fn multiline_input_expands_composer_and_keeps_both_lines_visible() {
        let app = app_with_input("first line\nsecond line");
        let output = render_tui_text(&app, 80, 24);
        assert!(output.contains("first line"), "output: {output:?}");
        assert!(output.contains("second line▏"), "output: {output:?}");
    }

    #[test]
    fn compact_multiline_input_keeps_all_lines_without_reserving_rule_row() {
        let mut app = app_with_input("first\nsecond");
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "reply".to_string(),
            attachments: Vec::new(),
        });
        let output = render_tui_text(&app, 24, 8);
        assert!(output.contains("first"), "output: {output:?}");
        assert!(output.contains("second▏"), "output: {output:?}");
        assert!(!output.contains('─'), "output: {output:?}");
    }

    #[test]
    fn delayed_backend_runs_while_ui_state_remains_usable() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct DelayedBackend;
        impl super::ConversationBackend for DelayedBackend {
            fn respond(&mut self, prompt: String) -> Result<String, BackendError> {
                std::thread::sleep(Duration::from_millis(50));
                Ok(format!("response to {prompt}"))
            }
        }

        let (command_sender, command_receiver) = mpsc::channel();
        let (result_sender, result_receiver) = mpsc::channel();
        let worker = super::spawn_backend(DelayedBackend, command_receiver, result_sender)
            .expect("start backend worker");
        let mut app = app_with_input("first");
        command_sender
            .send(super::BackendCommand::Prompt(
                app.submit().expect("submit prompt"),
            ))
            .expect("send prompt");
        app.input = "second".to_string();
        assert_eq!(app.submit(), None);

        let response = result_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("backend result");
        // finish 返回排队消息的下一条投递；assistant 回复后紧随 Queued 消息
        let next = app.finish(
            response.result,
            response.session_error,
            response.unpersisted_response,
        );
        assert_eq!(app.messages[2].content, "response to first");
        assert_eq!(
            next.as_ref().map(|input| input.text.as_str()),
            Some("second")
        );
        command_sender
            .send(super::BackendCommand::Prompt(next.expect("queued prompt")))
            .expect("send queued");
        let response = result_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("second backend result");
        assert_eq!(app.finish(response.result, false, None), None);
        assert!(!app.busy);
        assert!(
            app.messages
                .iter()
                .any(|message| message.content == "response to second")
        );
        assert_eq!(app.input, "");
        drop(command_sender);
        worker.join().expect("backend worker");
    }

    #[test]
    fn session_failure_is_reported_separately_from_request_failure() {
        use std::sync::mpsc;
        use std::time::Duration;

        struct SessionFailureBackend;
        impl super::ConversationBackend for SessionFailureBackend {
            fn respond(&mut self, _: String) -> Result<String, BackendError> {
                Err(BackendError::Failed)
            }

            fn is_session_error(&self) -> bool {
                true
            }

            fn take_unpersisted_response(&mut self) -> Option<String> {
                Some("answer not saved".to_owned())
            }
        }

        let (command_sender, command_receiver) = mpsc::channel();
        let (result_sender, result_receiver) = mpsc::channel();
        let worker = super::spawn_backend(SessionFailureBackend, command_receiver, result_sender)
            .expect("start backend worker");
        let mut app = app_with_input("first");
        command_sender
            .send(super::BackendCommand::Prompt(
                app.submit().expect("submit prompt"),
            ))
            .expect("send prompt");
        let response = result_receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("backend result");
        app.finish(
            response.result,
            response.session_error,
            response.unpersisted_response,
        );

        assert!(!app.busy);
        assert_eq!(app.messages[1].role, MessageRole::Assistant);
        assert_eq!(app.messages[1].content, "answer not saved");
        assert_eq!(app.messages[2].role, MessageRole::Error);
        assert_eq!(app.messages[2].content, SESSION_ERROR_TEXT);
        assert_eq!(app.status, SESSION_ERROR_TEXT);
        assert!(!app.backend_available);
        app.input = "another prompt".to_owned();
        assert_eq!(app.submit(), None);
        drop(command_sender);
        worker.join().expect("backend worker");
    }

    #[test]
    fn finish_skips_injected_mirror_and_keeps_queue_hint() {
        // 有注入句柄的后端：busy 提交进 UI queued + 注入队列；finish 弹出镜像时
        // 发现内核还没消费（仍在注入队列队首）→ 不重复投递，但保持排队提示。
        let queue: std::sync::Arc<
            std::sync::Mutex<std::collections::VecDeque<dilu_core::agent::QueuedInjection>>,
        > = std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
        let mut app = AppState {
            backend_available: true,
            busy: true,
            injection_queue: Some(std::sync::Arc::clone(&queue)),
            ..AppState::default()
        };
        app.input = "mid-turn nudge".to_string();
        assert_eq!(app.submit(), None);
        assert_eq!(app.queued.len(), 1);
        assert_eq!(queue.lock().expect("queue").len(), 1);

        // 内核未消费注入（镜像仍在注入队列）→ finish 转正投递并从注入队列移除
        //（防同回合重复注入），busy 转正。
        let next = app.finish(Ok("answer".to_string()), false, None);
        assert_eq!(
            next.as_ref().map(|input| input.text.as_str()),
            Some("mid-turn nudge")
        );
        assert!(app.busy);
        assert_eq!(queue.lock().expect("queue").len(), 0);
        assert_eq!(app.queued.len(), 0);

        // 内核已消费注入（镜像不在注入队列）→ 镜像丢弃，不作为新回合重发。
        app.busy = true;
        app.queued
            .push_back((1, UserInput::text("already injected".to_owned())));
        let next = app.finish(Ok("answer 2".to_string()), false, None);
        assert_eq!(next, None);
        assert!(!app.busy);
        assert_eq!(app.queued.len(), 0);
    }

    #[test]
    fn response_and_failure_restore_ready_state() {
        let mut app = app_with_input("first");
        app.submit();
        app.finish(Ok("answer".to_string()), false, None);
        assert!(!app.busy);
        assert_eq!(app.messages[1].role, MessageRole::Assistant);
        assert_eq!(app.messages[1].content, "answer");

        app.input = "second".to_string();
        app.submit();
        app.finish(Err(BackendError::Failed), false, None);
        assert!(!app.busy);
        assert_eq!(app.messages[3].role, MessageRole::Error);
        assert_eq!(app.messages[3].content, "请求失败。");
    }

    #[test]
    fn context_overflow_error_is_shown_verbatim() {
        let mut app = app_with_input("huge");
        app.submit();
        let text = "Context exceeds the hard window limit even after guard eviction \
                    (estimated 123456 tokens, trigger line 90000); start a new session \
                    or shorten the input."
            .to_owned();
        app.finish(
            Err(BackendError::ContextOverflow(text.clone())),
            false,
            None,
        );
        assert!(!app.busy);
        assert_eq!(app.messages[1].role, MessageRole::Error);
        assert_eq!(app.messages[1].content, text);
    }

    #[test]
    fn ctrl_b_submits_btw_while_busy() {
        use super::{BackendCommand, handle_key};
        use crossterm::event::{KeyCode, KeyModifiers};

        let (sender, receiver) = std::sync::mpsc::channel();
        let mut app = app_with_input("what does this error mean?");
        app.busy = true;

        handle_key(
            &mut app,
            crossterm::event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            &sender,
        );
        // busy 也可提交：命令发出、输入框清空、transcript 有 [btw] 问题行。
        assert_eq!(
            receiver.try_recv().ok(),
            Some(BackendCommand::AskBtw(
                "what does this error mean?".to_owned()
            ))
        );
        assert!(app.input.is_empty());
        assert!(
            app.messages
                .iter()
                .any(|message| message.role == MessageRole::BtwQuestion
                    && message.content == "what does this error mean?")
        );

        // 空输入被拒：无命令发出。
        app.input = "   ".to_owned();
        handle_key(
            &mut app,
            crossterm::event::KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            &sender,
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(app.input, "   ");
    }

    #[test]
    fn ctrl_u_and_ctrl_w_dispatch_retract_and_edit() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState {
            input: "edited text".to_owned(),
            ..AppState::default()
        };

        // Ctrl+U：发撤回命令（busy 也可用——先打断语义）。
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::RetractLastUser)
        ));

        // Ctrl+W：带输入框文本发编辑命令。
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::EditLastUser(content))
                if content.text == "edited text"
        ));
        assert!(app.input.is_empty());

        // 空输入 Ctrl+W：不发（无可编辑文本）。
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(receiver.try_recv().is_err());

        // busy 下 Ctrl+U 仍发命令（先打断，与 btw 同款 busy 可用）。
        app.busy = true;
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::RetractLastUser)
        ));
    }

    #[test]
    fn retract_response_notice_carries_retracted_text() {
        use std::sync::mpsc;

        let (sender, receiver) = mpsc::channel();
        let mut app = AppState::default();

        // turn:false 动作响应：notice 含被撤文本，不进 finish。
        super::drain_one_response(
            &mut app,
            super::BackendResponse {
                result: Ok("second question".to_owned()),
                notice: Some(super::Notice::Text("Retracted: second question".to_owned())),
                turn: false,
                session_error: false,
                unpersisted_response: None,
                interrupt_handle: None,
            },
            &sender,
        );
        assert!(
            app.messages
                .iter()
                .any(|message| message.role == MessageRole::System
                    && message.content.contains("Retracted: second question"))
        );
        let _ = receiver.try_recv();
    }

    #[test]
    fn ctrl_r_dispatches_rewind_only_when_idle_and_capable() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState::default();

        // 不支持会话动作：键位静默（无命令）。
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(receiver.try_recv().is_err());

        // 支持动作 + 空闲：发出回溯命令。
        app.session_actions = Some(super::SessionActions);
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::Rewind)
        ));

        // 忙时忽略：不发命令（活跃 turn 不可改历史）。
        app.busy = true;
        super::handle_key(
            &mut app,
            super::KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn rewind_response_is_notice_only_and_keeps_state() {
        use std::sync::mpsc;

        let (sender, receiver) = mpsc::channel();
        let mut app = AppState::default();

        // turn:false 动作响应：成功只推 notice，不进 finish；busy 保持 false。
        super::drain_one_response(
            &mut app,
            super::BackendResponse {
                result: Ok("Rewound; the last exchange stays in the session file.".to_owned()),
                notice: Some(super::Notice::Text(
                    "Rewound; the last exchange stays in the session file.".to_owned(),
                )),
                turn: false,
                session_error: false,
                unpersisted_response: None,
                interrupt_handle: None,
            },
            &sender,
        );
        assert!(app.messages.iter().any(|message| {
            message.role == MessageRole::System
                && message
                    .content
                    .contains("Rewound; the last exchange stays in the session file.")
        }));
        let _ = receiver.try_recv();
    }

    #[test]
    fn ctrl_g_brings_back_latest_btw_as_notice() {
        use super::{BackendCommand, handle_key};
        use crossterm::event::{KeyCode, KeyModifiers};

        let (sender, receiver) = std::sync::mpsc::channel();
        let mut app = app_with_input("");
        app.busy = true;

        handle_key(
            &mut app,
            crossterm::event::KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL),
            &sender,
        );
        assert_eq!(receiver.try_recv().ok(), Some(BackendCommand::BringBackBtw));

        // 动作响应（turn=false）只推 notice 行，不进 finish、不动 busy。
        let mut app2 = app_with_input("");
        app2.busy = true;
        super::drain_backend_results_test_hook(
            &mut app2,
            &[super::BackendResponse {
                result: Ok("Brought the latest btw answer back; it will join the conversation at the next tool boundary.".to_owned()),
                notice: Some(super::Notice::Text("Brought the latest btw answer back; it will join the conversation at the next tool boundary.".to_owned())),
                turn: false,
                session_error: false,
                unpersisted_response: None,
                interrupt_handle: None,
            }],
        );
        assert!(app2.busy);
        assert!(app2.messages.iter().any(|message| {
            message.role == MessageRole::System
                && message
                    .content
                    .contains("Brought the latest btw answer back")
        }));
        assert!(
            !app2
                .messages
                .iter()
                .any(|message| message.role == MessageRole::Assistant)
        );
    }

    fn render_tui_text(app: &AppState, width: u16, height: u16) -> String {
        use ratatui::{Terminal, backend::TestBackend};

        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, app))
            .expect("draw UI");
        // ratatui 为宽字符预留的续格符号为空白；测试文本还原可视字符，跳过续格。
        let mut text = String::new();
        let mut cells = terminal.backend().buffer().content().iter();
        while let Some(cell) = cells.next() {
            let symbol = cell.symbol();
            text.push_str(symbol);
            if super::Line::from(symbol).width() > 1 {
                cells.next();
            }
        }
        text
    }

    fn send_usage_event(
        store: &UsageStore,
        provider: &str,
        model: &str,
        usage: Option<UsageSummary>,
    ) {
        use dilu_core::events::{EventSubscriber, LifecycleEvent};

        store.on_event(&LifecycleEvent::provider_completed(
            provider, model, 1000, usage,
        ));
    }

    fn known_usage(scope: ContextWindowScope) -> UsageSummary {
        let usage = dilu_core::TokenUsage {
            input_tokens: 200,
            output_tokens: 100,
            cache_read_tokens: Some(80),
            cache_creation_tokens: Some(30),
            cache_write_1h_tokens: Some(10),
            reasoning_tokens: Some(20),
            reported_cost_microusd: None,
        };
        let metadata = dilu_core::ModelMetadata {
            context_window: Some(128_000),
            context_window_scope: Some(scope),
            ..dilu_core::ModelMetadata::default()
        };
        UsageSummary::from_token_usage(&usage, &metadata, 1000).expect("valid summary")
    }

    #[test]
    fn usage_flow_stays_consistent_across_event_jsonl_and_tui() {
        let usage = dilu_core::TokenUsage {
            input_tokens: 120,
            output_tokens: 10,
            cache_read_tokens: Some(100),
            cache_creation_tokens: Some(20),
            cache_write_1h_tokens: Some(5),
            reasoning_tokens: Some(4),
            reported_cost_microusd: None,
        };
        let metadata = dilu_core::ModelMetadata {
            context_window: Some(128_000),
            context_window_scope: Some(ContextWindowScope::InputOnly),
            context_window_source: Some("https://example.test/models"),
            context_window_verified_at: Some("2026-12-29"),
            ..dilu_core::ModelMetadata::default()
        };
        let summary = UsageSummary::from_token_usage(&usage, &metadata, 1000).expect("summary");
        let event = dilu_core::events::LifecycleEvent::provider_completed(
            "provider.anthropic",
            "claude-test",
            1000,
            Some(summary.clone()),
        );
        let event_json = event.to_json();
        assert_eq!(event_json["usage_summary"]["total_tokens"], 130);
        assert_eq!(event_json["usage_summary"]["input_tokens"], 120);
        assert_eq!(event_json["usage_summary"]["cache_read_tokens"], 100);
        assert_eq!(event_json["usage_summary"]["cache_write_tokens"], 20);
        assert_eq!(event_json["usage_summary"]["cache_write_1h_tokens"], 5);
        assert_eq!(event_json["usage_summary"]["reasoning_tokens"], 4);
        assert_eq!(
            event_json["usage_summary"],
            serde_json::to_value(&summary).expect("summary json")
        );

        let store = UsageStore::new();
        dilu_core::events::EventSubscriber::on_event(&store, &event);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.requests.len(), 1);
        assert_eq!(snapshot.unknown_requests, 0);
        let text = super::usage_line(&summary);
        assert!(text.contains("总计 130"), "{text}");
        assert!(text.contains("输入 120"), "{text}");
        assert!(text.contains("输出 10"), "{text}");
        assert!(text.contains("缓存读 100 (83.3%)"), "{text}");
        assert!(text.contains("缓存写 20"), "{text}");
        assert!(text.contains("缓存写1h 5"), "{text}");
        assert!(text.contains("思考 4"), "{text}");
        assert!(text.contains("本次输入占 0.1%"), "{text}");
        assert!(text.contains("窗口 128000（仅输入）"), "{text}");
        let detail = super::usage_detail_line(&summary);
        assert!(detail.contains("耗时 1000 ms"), "{detail}");
        assert!(detail.contains("窗口 128000 来源"), "{detail}");
        assert!(detail.contains("核验于 2026-12-29"), "{detail}");
        let totals = dilu_core::usage::UsageTotals::from_requests(&snapshot.requests);
        assert_eq!(totals.total_tokens, Some(130));
        let totals_text = super::totals_line(&snapshot);
        assert!(totals_text.contains("总计 130"), "{totals_text}");
        assert!(totals_text.contains("思考 4"), "{totals_text}");
        assert!(!totals_text.contains("170"), "{totals_text}");
    }

    #[test]
    fn cost_detail_shows_provenance_and_never_pollutes_footer_or_state() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::mpsc;

        let cost = CostSummary {
            amount_microusd: 2_992_500,
            currency: "USD".to_owned(),
            kind: CostKind::LocalEstimate,
            source: "https://example.test/pricing".to_owned(),
            verified_at: Some("2026-12-29".to_owned()),
            conditions: vec![
                "service_tier:standard".to_owned(),
                "input_tier:standard".to_owned(),
            ],
        };
        let summary = known_usage(ContextWindowScope::InputOnly).with_cost(Some(cost.clone()));
        let store = Arc::new(UsageStore::new());
        send_usage_event(
            &store,
            "provider.anthropic",
            "claude-sonnet-4-5-20250929",
            Some(summary.clone()),
        );
        let mut app = app_with_input("keep this prompt");
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "keep this transcript".to_string(),
            attachments: Vec::new(),
        });
        app.usage_store = Some(Arc::clone(&store));
        let (sender, _receiver) = mpsc::channel();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &sender,
        );
        let output = render_tui_text(&app, 140, 32);
        let flat = output.split_whitespace().collect::<Vec<_>>().join(" ");
        for expected in [
            "费用 $2.992500 USD",
            "本地估算（非账单）",
            "来源",
            "https://example.test/pricing",
            "核验于 2026-12-29",
            "service_tier:standard",
            "input_tier:standard",
        ] {
            assert!(flat.contains(expected), "missing {expected:?}: {flat}");
        }
        assert!(!AppState::default().usage_panel_open);
        assert_eq!(app.input, "keep this prompt");
        assert!(
            app.messages
                .iter()
                .any(|message| message.content == "keep this transcript")
        );

        let detail = super::usage_detail_line(&summary);
        assert!(detail.contains("费用 $2.992500 USD"), "{detail}");
        assert!(detail.contains("本地估算（非账单）"), "{detail}");
        let totals = super::totals_line(&store.snapshot());
        assert!(totals.contains("费用 $2.992500 USD"), "{totals}");
        let footer = super::usage_line(&summary);
        assert!(!footer.contains("费用"), "{footer}");

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &sender,
        );
        assert!(!app.usage_panel_open);
        let closed = render_tui_text(&app, 140, 32);
        assert!(!closed.contains("local estimate"), "{closed}");
        assert!(closed.contains("keep this prompt"));
        assert!(closed.contains("keep this transcript"));

        let unknown = known_usage(ContextWindowScope::InputOnly);
        let unknown_detail = super::usage_detail_line(&unknown);
        assert!(unknown_detail.ends_with("费用未上报"), "{unknown_detail}");
        assert!(!unknown_detail.contains("$0.000000"));
        let unknown_store = UsageStore::new();
        send_usage_event(
            &unknown_store,
            "provider.anthropic",
            "claude",
            Some(unknown),
        );
        let unknown_totals = super::totals_line(&unknown_store.snapshot());
        assert!(!unknown_totals.contains("费用"), "{unknown_totals}");
    }

    #[test]
    fn provider_reported_cost_is_labelled_distinctly_from_estimate() {
        let reported = known_usage(ContextWindowScope::InputOnly).with_cost(Some(CostSummary {
            amount_microusd: 0,
            currency: "USD".to_owned(),
            kind: CostKind::ProviderReported,
            source: "openai_chat response usage cost".to_owned(),
            verified_at: None,
            conditions: Vec::new(),
        }));
        let detail = super::usage_detail_line(&reported);
        assert!(
            detail.contains("费用 $0.000000 USD（服务商上报"),
            "{detail}"
        );
        assert!(!detail.contains("本地估算"), "{detail}");
        assert!(detail.contains("条件 无条件"), "{detail}");
    }

    #[test]
    fn footer_marks_unknown_latest_request_instead_of_reusing_previous_usage() {
        let store = UsageStore::new();
        send_usage_event(
            &store,
            "provider.openai",
            "gpt-5",
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        send_usage_event(&store, "provider.anthropic", "claude", None);
        let status = store.status();
        assert_eq!(status.request_count, 2);
        assert_eq!(status.unknown_requests, 1);
        assert_eq!(status.input_tokens, Some(200));
    }

    #[test]
    fn usage_panel_lists_known_and_unknown_requests_without_double_counting() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::mpsc;

        let store = Arc::new(UsageStore::new());
        send_usage_event(
            &store,
            "provider.openai",
            "gpt-5",
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        send_usage_event(&store, "provider.anthropic", "claude", None);
        let mut app = app_with_input("keep this prompt");
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "keep this transcript".to_string(),
            attachments: Vec::new(),
        });
        app.usage_store = Some(Arc::clone(&store));
        let (sender, _receiver) = mpsc::channel();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &sender,
        );
        assert!(app.usage_panel_open);
        assert_eq!(app.input, "keep this prompt");
        assert!(
            app.messages
                .iter()
                .any(|message| message.content == "keep this transcript")
        );

        let output = render_tui_text(&app, 120, 30);
        let flat = output.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains("范围：仅本进程，包含子代理与摘要调用；不持久化。"));
        assert!(flat.contains("累计：2 次请求（未上报 1 次），总计 300，输入 200，输出 100"));
        assert!(flat.contains("缓存读 80，缓存写 30，缓存写1h 10，思考 20"));
        assert!(flat.contains("#1 provider.openai/gpt-5 · 总计 300，输入 200，输出 100"));
        assert!(flat.contains("缓存读 80 (40.0%)，缓存写 30，缓存写1h 10，思考 20"));
        assert!(flat.contains("窗口 128000"));
        assert!(flat.contains("本次输入占 0.2%"));
        assert!(flat.contains("#2 provider.anthropic/claude · 用量未上报"));
        assert!(flat.contains("keep this prompt"));

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &sender,
        );
        assert!(!app.usage_panel_open);
        assert_eq!(app.input, "keep this prompt");
        assert!(
            app.messages
                .iter()
                .any(|message| message.content == "keep this transcript")
        );
        let closed_output = render_tui_text(&app, 120, 30);
        assert!(closed_output.contains("keep this prompt"));
        assert!(closed_output.contains("keep this transcript"));
    }

    #[test]
    fn non_input_only_context_window_scope_never_prints_a_ratio() {
        let line = super::usage_line(&known_usage(ContextWindowScope::InputOutputTotal));
        assert!(line.contains("窗口 128000（输入输出合计），输入占比未知"));
        assert!(!line.contains("本次输入占"));
        let line = super::usage_line(&known_usage(ContextWindowScope::Unspecified));
        assert!(line.contains("窗口 128000（未说明），输入占比未知"));
        assert!(!line.contains("本次输入占"));
    }

    #[test]
    fn local_context_limit_never_becomes_a_vendor_window() {
        use std::collections::HashMap;

        let mut variables = HashMap::new();
        variables.insert("protocol".to_owned(), "gemini".to_owned());
        variables.insert("GEMINI_API_KEY".to_owned(), "dummy-key".to_owned());
        variables.insert("context_token_limit".to_owned(), "64000".to_owned());
        let config =
            crate::config::RuntimeConfig::from_config_values(&variables, false).expect("config");
        assert_eq!(config.context_token_limit(), Some(64000));

        let metadata = dilu_core::ModelMetadata::default();

        let token_usage = dilu_core::TokenUsage {
            input_tokens: 10,
            output_tokens: 2,
            ..dilu_core::TokenUsage::default()
        };
        let summary =
            UsageSummary::from_token_usage(&token_usage, &metadata, 1000).expect("summary");
        assert!(summary.context_window.is_none());
        assert!(summary.context_window_scope.is_none());
        let value = serde_json::to_value(&summary).expect("summary json");
        assert!(value.get("context_window").is_none());
        assert!(!super::usage_detail_line(&summary).contains("窗口"));
    }

    #[test]
    fn usage_panel_scroll_stays_inside_content_without_changing_transcript() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::mpsc;

        let store = Arc::new(UsageStore::new());
        for index in 0..20 {
            send_usage_event(
                &store,
                "provider.openai",
                &format!("model-{index}"),
                Some(known_usage(ContextWindowScope::InputOnly)),
            );
        }
        let mut app = app_with_input("prompt");
        app.usage_store = Some(store);
        app.usage_panel_open = true;
        let (sender, _receiver) = mpsc::channel();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
            &sender,
        );
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &sender,
        );
        assert_eq!(app.usage_scroll, 9);
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
            &sender,
        );
        assert_eq!(app.usage_scroll, 0);
        assert_eq!(app.input, "prompt");
    }

    #[test]
    fn usage_panel_swallows_editing_and_session_shortcuts() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use std::sync::mpsc;

        let mut app = app_with_input("keep prompt");
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "keep transcript".to_string(),
            attachments: Vec::new(),
        });
        app.usage_panel_open = true;
        let (sender, receiver) = mpsc::channel();
        let mut keys = vec![
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        ];
        for letter in ['b', 'i', 'g', 'u', 'w', 'f', 'e', 'r'] {
            keys.push(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL));
        }
        for key in keys {
            super::handle_key(&mut app, key, &sender);
        }
        assert_eq!(app.input, "keep prompt");
        assert_eq!(app.messages.len(), 1);
        assert_eq!(app.messages[0].content, "keep transcript");
        assert!(receiver.try_recv().is_err());
        assert!(!app.exit_requested);
        assert!(app.usage_panel_open);

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &sender,
        );
        assert_eq!(app.usage_scroll, 1);
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &sender,
        );
        assert!(!app.usage_panel_open);

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &sender,
        );
        assert!(app.usage_panel_open);
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &sender,
        );
        assert!(!app.usage_panel_open);
    }

    #[test]
    fn footer_hints_match_idle_busy_and_usage_panel_state() {
        let mut app = AppState::default();
        let idle = render_tui_text(&app, 80, 12);
        assert!(!idle.contains("Enter 发送"), "{idle}");
        assert!(!idle.contains("Esc 打断"), "{idle}");

        app.busy = true;
        let busy = render_tui_text(&app, 80, 12);
        assert!(busy.contains("Esc 打断"), "{busy}");
        assert!(busy.contains("Ctrl+C 打断 / 退出"), "{busy}");

        app.busy = false;
        app.usage_panel_open = true;
        let panel = render_tui_text(&app, 80, 12);
        assert!(panel.contains("Ctrl+O / Esc 关闭"), "{panel}");

        app.busy = true;
        let busy_panel = render_tui_text(&app, 80, 12);
        assert!(busy_panel.contains("Esc 打断"), "{busy_panel}");
        assert!(busy_panel.contains("Ctrl+O 关闭"), "{busy_panel}");
    }

    fn serve_json_once(
        body: &'static str,
    ) -> std::io::Result<(String, std::thread::JoinHandle<std::io::Result<()>>)> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let worker = std::thread::spawn(move || {
            let (stream, _) = listener.accept()?;
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let mut content_length = 0usize;
            loop {
                line.clear();
                reader.read_line(&mut line)?;
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap_or(0);
                }
            }
            let mut request_body = vec![0u8; content_length];
            reader.read_exact(&mut request_body)?;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            reader.get_mut().write_all(response.as_bytes())
        });
        Ok((format!("http://{address}/"), worker))
    }

    #[test]
    fn provider_response_flow_reaches_event_jsonl_tui_and_keeps_unknowns() {
        use dilu_core::{ModelRequest, Provider};
        use dilu_providers::AnthropicProvider;

        let (endpoint, worker) = serve_json_once(
            r#"{"content":[{"type":"text","text":"done"}],"usage":{"input_tokens":0,"output_tokens":12,"cache_read_input_tokens":90,"cache_creation_input_tokens":20,"cache_creation":{"ephemeral_1h_input_tokens":5},"output_tokens_details":{"thinking_tokens":4}}}"#,
        )
        .expect("mock server");
        let provider = AnthropicProvider::with_endpoint(&endpoint, "test-key").expect("provider");
        let request = ModelRequest {
            model: "claude-sonnet-4-5-20250929".to_owned(),
            messages: Vec::new(),
            tools: Vec::new(),
            max_output_tokens: None,
            temperature: None,
        };
        let response = provider.complete(&request).expect("completion");
        worker.join().expect("server thread").expect("server");
        let metadata = provider.metadata("claude-sonnet-4-5-20250929");
        assert_eq!(
            metadata.context_window_scope,
            Some(ContextWindowScope::InputOnly)
        );
        let summary = UsageSummary::from_token_usage(
            response.usage.as_ref().expect("usage"),
            &metadata,
            1000,
        )
        .expect("summary");
        assert_eq!(summary.input_tokens, Some(110));
        assert_eq!(summary.output_tokens, Some(12));
        assert_eq!(summary.total_tokens, Some(122));
        assert_eq!(summary.cache_read_tokens, Some(90));
        assert_eq!(summary.cache_write_tokens, Some(20));
        assert_eq!(summary.cache_write_1h_tokens, Some(5));
        assert_eq!(summary.reasoning_tokens, Some(4));

        let event = dilu_core::events::LifecycleEvent::provider_completed(
            "provider.anthropic",
            "claude-sonnet-4-5-20250929",
            1000,
            Some(summary.clone()),
        );
        let event_json = event.to_json();
        let jsonl = serde_json::json!({
            "schema_version": 1,
            "type": "lifecycle",
            "event": event_json,
        });
        assert_eq!(jsonl["event"]["usage_summary"]["total_tokens"], 122);
        assert_eq!(jsonl["event"]["usage_summary"]["input_tokens"], 110);
        assert_eq!(jsonl["event"]["usage_summary"]["reasoning_tokens"], 4);
        assert_eq!(jsonl["event"]["usage_summary"]["cache_write_1h_tokens"], 5);
        assert!(jsonl["event"].get("prompt").is_none());
        assert!(jsonl["event"].get("response").is_none());

        let store = UsageStore::new();
        dilu_core::events::EventSubscriber::on_event(&store, &event);
        // 同一回合续步再次完成：每次调用分别记录，不合并。
        dilu_core::events::EventSubscriber::on_event(&store, &event);
        let unknown = dilu_core::events::LifecycleEvent::provider_completed(
            "provider.openai_responses",
            "gpt-5",
            10,
            None,
        );
        dilu_core::events::EventSubscriber::on_event(&store, &unknown);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.requests.len(), 3);
        assert_eq!(snapshot.unknown_requests, 1);
        let totals = dilu_core::usage::UsageTotals::from_requests(&snapshot.requests);
        assert_eq!(totals.total_tokens, Some(244));
        assert_eq!(totals.reasoning_tokens, Some(8));
        let status = store.status();
        assert_eq!(status.request_count, 3);
        assert_eq!(status.unknown_requests, 1);
        let detail = super::usage_detail_line(&summary);
        assert!(detail.contains("窗口 200000"), "{detail}");
        assert!(detail.contains("本次输入占 0.1%"), "{detail}");
        assert!(super::usage_line(&summary).contains("思考 4"));
        assert!(!super::usage_line(&summary).contains("思考 8"));
    }

    #[test]
    fn cost_rule_flow_reaches_event_jsonl_trace_and_tui() {
        use dilu_core::VendorId;
        use dilu_core::usage::{BillingConditions, CacheMode, ServiceTier, UsageRecord};

        let token_usage = dilu_core::TokenUsage {
            input_tokens: 200,
            output_tokens: 100,
            cache_read_tokens: Some(80),
            cache_creation_tokens: Some(30),
            cache_write_1h_tokens: Some(10),
            reasoning_tokens: Some(20),
            reported_cost_microusd: None,
        };
        let record = UsageRecord::from_token_usage(&token_usage);
        let conditions = BillingConditions {
            service_tier: Some(ServiceTier::Standard),
            cache_mode: Some(CacheMode::Implicit),
            request_start_unix_seconds: Some(1_798_502_400),
            evaluation_unix_seconds: Some(1_798_502_400),
            ..BillingConditions::default()
        };
        let cost = dilu_providers::pricing::estimate_cost(
            &VendorId::from_static("anthropic"),
            "claude-sonnet-4-5-20250929",
            Some(&record),
            &conditions,
        )
        .expect("local estimate");
        assert_eq!(cost.amount_microusd, 1_929);
        assert_eq!(cost.kind, CostKind::LocalEstimate);

        let metadata = dilu_core::ModelMetadata {
            context_window: Some(200_000),
            context_window_scope: Some(ContextWindowScope::InputOnly),
            ..dilu_core::ModelMetadata::default()
        };
        let summary = UsageSummary::from_token_usage(&token_usage, &metadata, 1000)
            .expect("summary")
            .with_cost(Some(cost));
        let event = dilu_core::events::LifecycleEvent::provider_completed(
            "provider.anthropic",
            "claude-sonnet-4-5-20250929",
            1000,
            Some(summary),
        );
        let event_json = event.to_json();
        let jsonl = serde_json::json!({
            "schema_version": 1,
            "type": "lifecycle",
            "event": event_json,
        });
        assert_eq!(
            jsonl["event"]["usage_summary"]["cost_summary"]["amount_microusd"],
            1_929
        );
        assert_eq!(
            jsonl["event"]["usage_summary"]["cost_summary"]["kind"],
            "local_estimate"
        );
        assert_eq!(
            jsonl["event"]["usage_summary"]["cost_summary"]["currency"],
            "USD"
        );
        assert_eq!(jsonl["event"]["usage_summary"]["total_tokens"], 300);

        let temp = tempfile::tempdir().expect("temp");
        let trace_path = temp.path().join("trace.jsonl");
        let trace = dilu_core::trace::TraceSubscriber::open(&trace_path).expect("trace");
        dilu_core::events::EventSubscriber::on_event(&trace, &event);
        drop(trace);
        let trace_text = std::fs::read_to_string(&trace_path).expect("trace text");
        let trace_line: serde_json::Value =
            serde_json::from_str(trace_text.trim()).expect("trace json");
        assert_eq!(
            trace_line["usage_summary"]["cost_summary"]["amount_microusd"],
            1_929
        );
        assert_eq!(
            trace_line["usage_summary"]["cost_summary"]["currency"],
            "USD"
        );
        assert!(!trace_text.contains("prompt"));
        assert!(!trace_text.contains("response"));

        let store = UsageStore::new();
        dilu_core::events::EventSubscriber::on_event(&store, &event);
        let snapshot = store.snapshot();
        let detail = super::usage_detail_line(snapshot.requests[0].usage.as_ref().expect("usage"));
        assert!(
            detail.contains("费用 $0.001929 USD（本地估算（非账单）"),
            "{detail}"
        );
        assert!(
            detail.contains("来源 https://platform.claude.com/docs/en/about-claude/pricing"),
            "{detail}"
        );
        assert!(detail.contains("核验于 2026-12-29"), "{detail}");
        assert!(detail.contains("service_tier:standard"), "{detail}");
        let totals = super::totals_line(&snapshot);
        assert!(totals.contains("费用 $0.001929 USD"), "{totals}");
        let footer = super::usage_line(snapshot.requests[0].usage.as_ref().expect("usage"));
        assert!(!footer.contains("费用"), "{footer}");
    }

    fn question_request(
        questions: serde_json::Value,
        mode: dilu_core::user_question::UserQuestionWaitMode,
    ) -> dilu_core::user_question::UserQuestionRequest {
        dilu_core::user_question::UserQuestionRequest::parse(&questions, mode)
            .expect("valid test question request")
    }

    fn wait_forever_policy() -> dilu_core::user_question::UserQuestionPolicy {
        dilu_core::user_question::UserQuestionPolicy::default()
    }

    fn timed_policy(timeout_secs: u64) -> dilu_core::user_question::UserQuestionPolicy {
        dilu_core::user_question::UserQuestionPolicy {
            mode: dilu_core::user_question::UserQuestionWaitMode::RecommendedAfterTimeout,
            timeout_secs,
        }
    }

    fn open_question(
        app: &mut AppState,
        request: dilu_core::user_question::UserQuestionRequest,
        policy: dilu_core::user_question::UserQuestionPolicy,
        now: Instant,
    ) -> std::sync::mpsc::Receiver<UserQuestionOutcome> {
        let (prompt, receiver) =
            crate::question_gate::QuestionPrompt::for_test("call-1", request, policy);
        app.pending_question = Some(super::QuestionForm::new(prompt, now));
        receiver
    }

    fn question_key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn send_question_keys(app: &mut AppState, keys: &[KeyCode]) {
        let (commands, _receiver) = mpsc::channel();
        for code in keys {
            super::route_key(app, question_key(*code), &commands, None);
        }
    }

    #[test]
    fn question_panel_renders_all_required_copy_and_dynamic_control_label() {
        let request = question_request(
            serde_json::json!({
                "questions": [
                    {
                        "question": "Choose deployment target",
                        "options": [{"id": "prod", "label": "Production"}],
                        "recommended": ["prod"]
                    },
                    {
                        "question": "Pick extras",
                        "options": [{"id": "logs", "label": "Logs"}],
                        "multi_select": true
                    }
                ]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let _receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());

        let text = render_tui_text(&app, 80, 24);
        for expected in [
            "▌ 问题 1/2",
            "问题 1/2",
            "Choose deployment target",
            "Production",
            "（推荐）",
            "其他：",
            "等待策略：永久等待（未启用超时）",
            "回答会保存到本地会话",
            "确认",
            "取消",
            "[ ]",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text:?}");
        }
        assert!(!text.contains("提交"));
        // 推荐项只标记不预选。
        assert!(text.contains("[ ] Production（推荐）") || text.contains("[ ] Production"));

        send_question_keys(&mut app, &[KeyCode::Enter]);
        let text = render_tui_text(&app, 80, 24);
        assert!(text.contains("问题 2/2"));
        assert!(text.contains("提交"));
        assert!(!text.contains("确认"));
    }

    #[test]
    fn timed_question_panel_shows_remaining_time_without_preselecting() {
        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick one",
                    "options": [{"id": "a", "label": "Alpha"}],
                    "recommended": ["a"]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::RecommendedAfterTimeout,
        );
        let mut app = AppState::default();
        let _receiver = open_question(&mut app, request, timed_policy(5), Instant::now());
        let text = render_tui_text(&app, 80, 24);
        assert!(text.contains("等待策略：超时后采用推荐项；剩余"));
        assert!(text.contains("[ ] Alpha（推荐）"));
    }

    #[test]
    fn keyboard_flow_advances_forward_only_and_preserves_other_text() {
        let request = question_request(
            serde_json::json!({
                "questions": [
                    {
                        "question": "First",
                        "options": [
                            {"id": "a", "label": "A"},
                            {"id": "b", "label": "B"}
                        ]
                    },
                    {
                        "question": "Second",
                        "multi_select": true,
                        "options": [
                            {"id": "x", "label": "X"},
                            {"id": "y", "label": "Y"}
                        ]
                    }
                ]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());

        send_question_keys(&mut app, &[KeyCode::Down, KeyCode::Enter]);
        let form = app.pending_question.as_ref().expect("second question");
        assert_eq!(form.current, 1);
        assert_eq!(form.answers.len(), 1);
        assert_eq!(form.answers[0].selected, vec!["b".to_string()]);
        assert!(receiver.try_recv().is_err());

        // 已确认题目不能回退。
        send_question_keys(&mut app, &[KeyCode::Up, KeyCode::Up]);
        assert_eq!(
            app.pending_question
                .as_ref()
                .expect("still pending")
                .current,
            1
        );

        // 选中第二题 Y 并输入带首尾空格的 Other，再按 Enter 提交。
        let mut keys = vec![
            KeyCode::Down,
            KeyCode::Char(' '),
            KeyCode::Down,
            KeyCode::Char(' '),
            KeyCode::Char('n'),
            KeyCode::Char('o'),
            KeyCode::Char('t'),
            KeyCode::Char('e'),
            KeyCode::Char(' '),
            KeyCode::Char(' '),
        ];
        keys.push(KeyCode::Enter);
        let (commands, _receiver) = mpsc::channel();
        for code in keys {
            super::route_key(&mut app, question_key(code), &commands, None);
        }
        let outcome = receiver.try_recv().expect("question submitted");
        let UserQuestionOutcome::Answered { answers } = outcome else {
            panic!("expected answered outcome");
        };
        assert_eq!(answers.len(), 2);
        assert_eq!(answers[1].selected, vec!["y".to_string()]);
        assert_eq!(answers[1].other.as_deref(), Some(" note  "));
    }

    #[test]
    fn other_validation_limit_and_multi_empty_submission() {
        // 单选 Other 仅空白不能确认，题目保持不变。
        let single = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let receiver = open_question(&mut app, single, wait_forever_policy(), Instant::now());
        send_question_keys(&mut app, &[KeyCode::Down]);
        for _ in 0..3 {
            send_question_keys(&mut app, &[KeyCode::Char(' ')]);
        }
        send_question_keys(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.pending_question.as_ref().expect("pending").current, 0);
        assert!(receiver.try_recv().is_err());

        // 多选有选项时允许空集合确认。
        let multi = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick any",
                    "multi_select": true,
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let receiver = open_question(&mut app, multi, wait_forever_policy(), Instant::now());
        send_question_keys(&mut app, &[KeyCode::Enter]);
        assert!(matches!(
            receiver.try_recv().expect("multi empty submitted"),
            UserQuestionOutcome::Answered { answers }
                if answers[0].selected.is_empty() && answers[0].other.is_none()
        ));

        // Other 上限 4000 个 Unicode 标量，超限字符被忽略，Backspace 可删。
        let free = question_request(
            serde_json::json!({
                "questions": [{"question": "Explain", "options": []}]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let receiver = open_question(&mut app, free, wait_forever_policy(), Instant::now());
        for _ in 0..4000 {
            super::handle_question_key(&mut app, question_key(KeyCode::Char('a')));
        }
        super::handle_question_key(&mut app, question_key(KeyCode::Char('b')));
        let form = app.pending_question.as_ref().expect("pending");
        assert_eq!(form.other.chars().count(), 4000);
        assert!(form.other.chars().all(|character| character == 'a'));
        super::handle_question_key(&mut app, question_key(KeyCode::Backspace));
        super::handle_question_key(&mut app, question_key(KeyCode::Enter));
        assert!(matches!(
            receiver.try_recv().expect("free text submitted"),
            UserQuestionOutcome::Answered { answers }
                if answers[0].other.as_deref() == Some(&"a".repeat(3999))
        ));
    }

    #[test]
    fn question_arrival_closes_usage_panel_and_cancel_preserves_draft() {
        use dilu_core::user_question::UserQuestionGateway;
        use std::thread;
        use std::time::Duration;

        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let state = Arc::new(crate::question_gate::InteractionState::default());
        let gate = Arc::new(crate::question_gate::QuestionGate::new(
            wait_forever_policy(),
            state,
        ));
        let channel = Arc::clone(&gate).channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting_request = request.clone();
        let waiting = thread::spawn(move || waiting_gate.ask("call-1", waiting_request));
        let mut app = AppState {
            input: "draft text".to_string(),
            usage_panel_open: true,
            ..AppState::default()
        };
        let started = Instant::now();
        loop {
            super::drain_question_requests(
                &mut app,
                Some(&channel),
                started + Duration::from_millis(1),
            );
            if app.pending_question.is_some() {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        assert!(!app.usage_panel_open);

        let (commands, _receiver) = mpsc::channel();
        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL),
            &commands,
            None,
        );
        assert!(!app.usage_panel_open);
        assert!(app.pending_question.is_some());

        // Tab 到 Cancel 并 Enter：只取消问题，不打断回合、不改普通输入草稿。
        for code in [KeyCode::Tab, KeyCode::Tab, KeyCode::Enter] {
            super::route_key(&mut app, question_key(code), &commands, None);
        }
        assert!(app.pending_question.is_none());
        assert_eq!(app.input, "draft text");
        assert_eq!(
            waiting.join().expect("question thread"),
            UserQuestionOutcome::Cancelled
        );
    }

    #[test]
    fn timeout_uses_shared_timer_and_recommended_answers() {
        let request = question_request(
            serde_json::json!({
                "questions": [
                    {
                        "question": "First",
                        "options": [{"id": "a", "label": "A"}],
                        "recommended": ["a"]
                    },
                    {
                        "question": "Second",
                        "multi_select": true,
                        "options": [{"id": "y", "label": "Y"}],
                        "recommended": []
                    }
                ]
            }),
            dilu_core::user_question::UserQuestionWaitMode::RecommendedAfterTimeout,
        );
        let mut app = AppState::default();
        let t0 = Instant::now();
        let receiver = open_question(&mut app, request, timed_policy(10), t0);
        assert!(!super::tick_question_timeout(&mut app, t0));
        send_question_keys(&mut app, &[KeyCode::Enter]);
        assert_eq!(app.pending_question.as_ref().expect("pending").current, 1);
        // 切题不重置整组计时。
        assert!(!super::tick_question_timeout(
            &mut app,
            t0 + Duration::from_secs(9)
        ));
        assert!(super::tick_question_timeout(
            &mut app,
            t0 + Duration::from_secs(10)
        ));
        assert!(app.pending_question.is_none());
        assert_eq!(
            receiver.try_recv().expect("timeout outcome"),
            UserQuestionOutcome::RecommendedTimeout
        );
    }

    #[test]
    fn approval_freezes_and_resumes_question_timer_state() {
        use dilu_core::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptRequest,
        };
        use dilu_core::tools::PermissionTier;
        use std::thread;
        use std::time::Duration;

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }

        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "A"}],
                    "recommended": ["a"]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::RecommendedAfterTimeout,
        );
        let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 1);
        let channel = gate.test_channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting = thread::spawn(move || {
            ApprovalGateway::prompt(
                waiting_gate.as_ref(),
                PromptRequest {
                    action_kind: "test".to_string(),
                    target_digest: None,
                    summary: "write a file".to_string(),
                    rationale: None,
                },
            )
        });
        let t0 = Instant::now();
        let mut app = AppState {
            busy: true,
            ..AppState::default()
        };
        let receiver = open_question(&mut app, request, timed_policy(10), t0);
        // 冻结期间计时暂停，审批界面的硬打断由后续测试覆盖；这里让审批到达并恢复。
        let frozen_at = t0 + Duration::from_secs(4);
        let started = Instant::now();
        loop {
            super::drain_approval_requests(&mut app, Some(&channel), frozen_at);
            if app.pending_approval.is_some() {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        let form = app.pending_question.as_ref().expect("frozen question");
        assert_eq!(form.remaining_at(frozen_at), Duration::from_secs(6));
        assert!(form.timer_started_at.is_none());
        // 审批冻结时不会超时。
        assert!(!super::tick_question_timeout(
            &mut app,
            frozen_at + Duration::from_secs(100)
        ));
        // 审批优先展示，问题面板隐藏。
        let text = render_tui_text(&app, 80, 24);
        assert!(text.contains("批准"));
        assert!(!text.contains("问题 1/1"));

        let (commands, _receiver) = mpsc::channel();
        super::route_key(
            &mut app,
            question_key(KeyCode::Char('y')),
            &commands,
            Some(&channel),
        );
        let approval = waiting.join().expect("approval thread");
        assert!(matches!(
            approval,
            dilu_core::approval::PromptOutcome::Approved
        ));
        assert!(app.pending_approval.is_none());
        let form = app.pending_question.as_ref().expect("resumed question");
        let resumed_at = form.timer_started_at.expect("timer resumed");
        assert_eq!(
            form.remaining_at(resumed_at + Duration::from_secs(3)),
            Duration::from_secs(3)
        );
        assert!(!super::tick_question_timeout(
            &mut app,
            resumed_at + Duration::from_secs(5)
        ));
        assert!(super::tick_question_timeout(
            &mut app,
            resumed_at + Duration::from_secs(6)
        ));
        assert_eq!(
            receiver.try_recv().expect("timeout outcome"),
            UserQuestionOutcome::RecommendedTimeout
        );
    }

    #[test]
    fn hard_interrupt_cancels_question_then_triggers_interrupt() {
        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState {
            input: "draft".to_string(),
            busy: true,
            ..AppState::default()
        };
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());
        let receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
        let (commands, _receiver) = mpsc::channel();
        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &commands,
            None,
        );
        assert!(handle.is_triggered());
        assert!(app.pending_question.is_none());
        assert_eq!(app.input, "draft");
        assert_eq!(
            receiver.try_recv().expect("cancel outcome"),
            UserQuestionOutcome::Cancelled
        );
    }

    #[test]
    fn mouse_clicks_route_only_to_visible_question_surface() {
        use ratatui::layout::Rect;

        let area = Rect::new(0, 0, 80, 24);
        let click = |column: u16, row: u16| MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick many",
                    "multi_select": true,
                    "options": [
                        {"id": "a", "label": "Alpha"},
                        {"id": "b", "label": "Beta"}
                    ]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
        let geometry = super::question_geometry(
            super::layout_areas(area, &app)[2],
            app.pending_question.as_ref().expect("form"),
        );
        let first = geometry.option_rows[0].0;
        let second = geometry.option_rows[1].0;
        super::route_mouse(&mut app, click(first.x + 2, first.y), area, None);
        super::route_mouse(&mut app, click(second.x + 2, second.y), area, None);
        let form = app.pending_question.as_ref().expect("still multi");
        assert_eq!(form.selected, vec![true, true]);

        let other = geometry.other_row.expect("other row");
        super::route_mouse(&mut app, click(other.x + 2, other.y), area, None);
        let form = app.pending_question.as_ref().expect("focused other");
        assert_eq!(form.focus, super::QuestionFocus::Fields);
        assert_eq!(form.cursor, 2);
        send_question_keys(&mut app, &[KeyCode::Char('h'), KeyCode::Char('i')]);
        let geometry = super::question_geometry(
            super::layout_areas(area, &app)[2],
            app.pending_question.as_ref().expect("form"),
        );
        let submit = geometry.confirm.expect("submit");
        super::route_mouse(&mut app, click(submit.x + 1, submit.y), area, None);
        let UserQuestionOutcome::Answered { answers } = receiver.try_recv().expect("mouse submit")
        else {
            panic!("expected answered outcome");
        };
        assert_eq!(answers[0].selected, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(answers[0].other.as_deref(), Some("hi"));

        // 单选点击选项立即前进；冻结在审批下时不接收任何点击。
        let request = question_request(
            serde_json::json!({
                "questions": [
                    {
                        "question": "First",
                        "options": [
                            {"id": "a", "label": "A"},
                            {"id": "b", "label": "B"}
                        ]
                    },
                    {
                        "question": "Second",
                        "options": [{"id": "c", "label": "C"}]
                    }
                ]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let _receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
        let geometry = super::question_geometry(
            super::layout_areas(area, &app)[2],
            app.pending_question.as_ref().expect("form"),
        );
        let second_option = geometry.option_rows[1].0;
        super::route_mouse(
            &mut app,
            click(second_option.x + 2, second_option.y),
            area,
            None,
        );
        assert_eq!(app.pending_question.as_ref().expect("next").current, 1);

        let Some(form) = app.pending_question.as_mut() else {
            return;
        };
        form.other = "kept".to_string();
        app.pending_approval = Some("approval".to_string());
        let geometry = super::question_geometry(
            super::layout_areas(area, &app)[2],
            app.pending_question.as_ref().expect("frozen"),
        );
        // 点击原本会取消的 Cancel 区也不生效：冻结问题不接收点击。
        let cancel = geometry.cancel.expect("cancel");
        super::route_mouse(&mut app, click(cancel.x + 1, cancel.y), area, None);
        let frozen = app.pending_question.as_ref().expect("still frozen");
        assert_eq!(frozen.current, 1);
        assert_eq!(frozen.other, "kept");
    }

    #[test]
    fn ctrl_c_first_press_and_ctrl_i_cancel_question_then_interrupt() {
        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState {
            input: "draft".to_string(),
            busy: true,
            ..AppState::default()
        };
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());
        let receiver = open_question(
            &mut app,
            request.clone(),
            wait_forever_policy(),
            Instant::now(),
        );
        let (commands, _receiver) = mpsc::channel();
        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
            None,
        );
        assert!(handle.is_triggered());
        assert!(app.pending_question.is_none());
        assert!(app.busy);
        assert!(!app.should_quit);
        assert_eq!(app.input, "draft");
        assert_eq!(
            receiver.try_recv().expect("cancel outcome"),
            UserQuestionOutcome::Cancelled
        );
        assert!(app.status.contains("再按 Ctrl+C"));
        // 第二次 Ctrl+C 仍按既有两段式退出。
        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &commands,
            None,
        );
        assert!(app.should_quit);
        assert!(app.exit_requested);

        // Ctrl+I 同样先取消问题，再触发既有硬打断；问题本身不触发打断。
        let mut app = AppState {
            input: "keep".to_string(),
            busy: true,
            ..AppState::default()
        };
        let handle = dilu_core::agent::InterruptFlag::new();
        app.interrupt_handle = Some(handle.clone());
        let receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
        super::route_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
            &commands,
            None,
        );
        assert!(handle.is_triggered());
        assert!(app.pending_question.is_none());
        assert_eq!(app.input, "keep");
        assert_eq!(
            receiver.try_recv().expect("cancel outcome"),
            UserQuestionOutcome::Cancelled
        );
    }

    #[test]
    fn hard_interrupt_under_approval_declines_approval_and_cancels_question() {
        use dilu_core::approval::{
            ApprovalDecision, ApprovalGateway, ApprovalInterceptor, PromptOutcome, PromptRequest,
        };
        use dilu_core::tools::PermissionTier;
        use std::thread;
        use std::time::Duration;

        struct AskAll;
        impl ApprovalInterceptor for AskAll {
            fn decide(
                &self,
                _: &dilu_core::tools::ToolAction,
                _: PermissionTier,
            ) -> ApprovalDecision {
                ApprovalDecision::Ask(None)
            }
        }

        for key in [
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
        ] {
            let request = question_request(
                serde_json::json!({
                    "questions": [{
                        "question": "Pick",
                        "options": [{"id": "a", "label": "A"}]
                    }]
                }),
                dilu_core::user_question::UserQuestionWaitMode::WaitForever,
            );
            let gate = crate::approval_gate::ApprovalGate::for_test(Box::new(AskAll), 1);
            let channel = gate.test_channel();
            let waiting_gate = Arc::clone(&gate);
            let waiting = thread::spawn(move || {
                ApprovalGateway::prompt(
                    waiting_gate.as_ref(),
                    PromptRequest {
                        action_kind: "test".to_string(),
                        target_digest: None,
                        summary: "write a file".to_string(),
                        rationale: None,
                    },
                )
            });
            let mut app = AppState {
                busy: true,
                ..AppState::default()
            };
            let interrupt = dilu_core::agent::InterruptFlag::new();
            app.interrupt_handle = Some(interrupt.clone());
            let receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
            let started = Instant::now();
            loop {
                super::drain_approval_requests(&mut app, Some(&channel), Instant::now());
                if app.pending_approval.is_some() {
                    break;
                }
                assert!(started.elapsed() < Duration::from_secs(1));
                thread::yield_now();
            }
            let (commands, _receiver) = mpsc::channel();
            super::route_key(&mut app, key, &commands, Some(&channel));
            let outcome = waiting.join().expect("approval thread");
            assert!(matches!(outcome, PromptOutcome::Declined));
            assert!(app.pending_approval.is_none());
            assert!(app.pending_question.is_none());
            assert!(interrupt.is_triggered());
            assert_eq!(
                receiver.try_recv().expect("cancel outcome"),
                UserQuestionOutcome::Cancelled
            );
            // 第二次 Ctrl+C 才退出，与既有两段式一致。
            if key.code == KeyCode::Char('c') {
                assert!(!app.should_quit);
                super::route_key(&mut app, key, &commands, Some(&channel));
                assert!(app.should_quit);
            }
        }
    }

    #[test]
    fn question_arrival_during_pending_or_frozen_state_replies_busy() {
        use dilu_core::user_question::UserQuestionGateway;
        use std::thread;
        use std::time::Duration;

        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "A"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let state = Arc::new(crate::question_gate::InteractionState::default());
        let gate = Arc::new(crate::question_gate::QuestionGate::new(
            wait_forever_policy(),
            state,
        ));
        let channel = Arc::clone(&gate).channel();
        let waiting_gate = Arc::clone(&gate);
        let waiting_request = request.clone();
        let waiting = thread::spawn(move || waiting_gate.ask("first", waiting_request));
        let mut app = AppState::default();
        let started = Instant::now();
        loop {
            super::drain_question_requests(&mut app, Some(&channel), Instant::now());
            if app.pending_question.is_some() {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(1));
            thread::yield_now();
        }
        // 问题待答时第二个请求立即 Busy；冻结期间同样 Busy。
        assert_eq!(
            gate.ask("second", request.clone()),
            UserQuestionOutcome::Busy
        );
        app.pending_approval = Some("approval".to_string());
        assert_eq!(gate.ask("third", request), UserQuestionOutcome::Busy);
        app.pending_approval = None;
        super::settle_question(&mut app, UserQuestionOutcome::Cancelled);
        assert_eq!(
            waiting.join().expect("first question"),
            UserQuestionOutcome::Cancelled
        );
    }
    #[test]
    fn locale_resolution_uses_startup_override_before_system_language() {
        use super::Locale;

        assert_eq!(
            Locale::resolve(Some("zh-CN"), Some("en_US.UTF-8")),
            Locale::Zh
        );
        assert_eq!(Locale::resolve(Some("en-US"), Some("zh_CN")), Locale::En);
        assert_eq!(Locale::resolve(None, Some("zh_CN")), Locale::Zh);
        assert_eq!(Locale::resolve(None, Some("en_GB")), Locale::En);
        assert_eq!(Locale::resolve(None, Some("C.UTF-8")), Locale::En);
        assert_eq!(Locale::resolve(Some("auto"), Some("zh_CN")), Locale::Zh);
    }

    #[test]
    fn normal_text_reaches_the_model_without_a_slash_command_match() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState {
            input: "你好".to_string(),
            locale: super::Locale::En,
            status: "Ready".to_string(),
            ..AppState::default()
        };
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::Prompt(prompt)) if prompt.text == "你好"
        ));
        assert_eq!(app.status, "Working...");
    }

    #[test]
    fn slash_suggestions_filter_and_hide_unavailable_session_actions() {
        let mut app = AppState {
            input: "/".to_string(),
            slash_menu_open: true,
            session_actions: Some(super::SessionActions),
            ..AppState::default()
        };
        let labels = super::slash_suggestions(&app)
            .into_iter()
            .map(|suggestion| suggestion.label)
            .collect::<Vec<_>>();
        assert_eq!(labels.len(), 14);

        app.input = "/btw b".to_string();
        let labels = super::slash_suggestions(&app)
            .into_iter()
            .map(|suggestion| suggestion.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, vec!["/btw back"]);

        app.input = "/".to_string();
        app.busy = true;
        let labels = super::slash_suggestions(&app)
            .into_iter()
            .map(|suggestion| suggestion.label)
            .collect::<Vec<_>>();
        assert!(labels.contains(&"/btw <question>"));
        assert!(!labels.contains(&"/fork"));
        assert!(!labels.contains(&"/export"));
        assert!(!labels.contains(&"/rewind"));
    }

    #[test]
    fn slash_menu_keyboard_completes_and_dismisses_without_losing_draft() {
        let (commands, receiver) = mpsc::channel();
        let mut app = AppState::default();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            &commands,
        );
        assert!(app.slash_menu_open);

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &commands,
        );
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(app.input, "/btw ");
        assert!(!app.slash_menu_open);

        for character in "what is happening?".chars() {
            super::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE),
                &commands,
            );
        }
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::AskBtw(question)) if question == "what is happening?"
        ));

        let mut app = AppState::default();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE),
            &commands,
        );
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(app.input, "/");
        assert!(!app.slash_menu_open);
        assert!(!app.should_quit);
    }

    #[test]
    fn slash_actions_dispatch_existing_usage_btw_and_session_operations() {
        let (commands, receiver) = mpsc::channel();
        let mut app = AppState {
            ..AppState::default()
        };
        arm_slash_input(&mut app, "/usage");
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert!(app.usage_panel_open);
        assert!(receiver.try_recv().is_err());

        app.usage_panel_open = false;
        app.busy = true;
        arm_slash_input(&mut app, "/btw check this");
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::AskBtw(question)) if question == "check this"
        ));

        arm_slash_input(&mut app, "/btw back");
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(receiver.try_recv(), Ok(super::BackendCommand::BringBackBtw));

        app.busy = false;
        app.session_actions = Some(super::SessionActions);
        for (input, expected) in [
            ("/fork", super::BackendCommand::ForkLastUser),
            ("/export", super::BackendCommand::ExportTranscript),
            ("/rewind", super::BackendCommand::Rewind),
        ] {
            arm_slash_input(&mut app, input);
            super::handle_key(
                &mut app,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &commands,
            );
            assert_eq!(receiver.try_recv(), Ok(expected));
        }

        arm_slash_input(&mut app, "/unsupported");
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::Prompt(prompt)) if prompt.text == "/unsupported"
        ));
    }

    #[test]
    fn slash_commands_preserve_pending_attachments_and_reject_btw_images() {
        let (commands, receiver) = mpsc::channel();
        let mut app = image_app(true);
        app.locale = super::Locale::En;
        app.attachments.push(tiny_png_attachment());
        arm_slash_input(&mut app, "/mcp");
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert!(app.input.is_empty());
        assert_eq!(app.attachments.len(), 1);
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::Management(
                super::ManagementAction::McpList
            ))
        ));

        arm_slash_input(&mut app, "/btw describe this");
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(app.input, "/btw describe this");
        assert_eq!(app.attachments.len(), 1);
        assert!(app.status.contains("remove images first"));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn skill_slash_starts_a_turn_and_preserves_unsupported_image_draft() {
        let (commands, receiver) = mpsc::channel();
        let mut app = image_app(true);
        app.session_info
            .as_mut()
            .unwrap()
            .resources
            .skills
            .push("team:review".to_owned());
        app.input = "/skill team:review summarize".to_owned();
        app.attachments.push(tiny_png_attachment());

        super::run_slash_command(
            &mut app,
            &commands,
            super::SlashCommand::SkillInvoke {
                name: "team:review".to_owned(),
                request: "summarize".to_owned(),
            },
        );

        assert!(app.busy);
        assert!(app.input.is_empty());
        assert!(app.attachments.is_empty());
        assert!(matches!(
            receiver.try_recv(),
            Ok(super::BackendCommand::PromptWithSkill { name, input })
                if name == "team:review" && input.text == "summarize" && input.attachments.len() == 1
        ));
        app.finish(Ok("done".to_owned()), false, None);
        assert_eq!(app.messages.last().unwrap().content, "done");

        let mut unsupported = image_app(false);
        unsupported.locale = super::Locale::En;
        unsupported
            .session_info
            .as_mut()
            .unwrap()
            .resources
            .skills
            .push("team:review".to_owned());
        unsupported.input = "/skill team:review summarize".to_owned();
        unsupported.attachments.push(tiny_png_attachment());
        super::run_slash_command(
            &mut unsupported,
            &commands,
            super::SlashCommand::SkillInvoke {
                name: "team:review".to_owned(),
                request: "summarize".to_owned(),
            },
        );
        assert!(!unsupported.busy);
        assert_eq!(unsupported.input, "/skill team:review summarize");
        assert_eq!(unsupported.attachments.len(), 1);
        assert!(unsupported.status.contains("does not support image input"));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn slash_suggestions_render_localized_and_fit_narrow_composers() {
        let app = AppState {
            input: "/".to_string(),
            slash_menu_open: true,
            ..AppState::default()
        };
        let output = render_tui_text(&app, 100, 20);
        assert!(output.contains("/usage"));
        assert!(output.contains("查看请求用量明细"));
        let narrow = render_tui_text(&app, 20, 8);
        assert!(narrow.contains("/usage"));

        let mut english = app;
        english.locale = super::Locale::En;
        let output = render_tui_text(&english, 100, 20);
        assert!(output.contains("View request usage details"));
    }

    #[test]
    fn english_screen_covers_header_hero_composer_footer_and_approval_copy() {
        let mut app = AppState {
            locale: super::Locale::En,
            status: "Ready".to_string(),
            ..AppState::default()
        };
        let output = render_tui_text(&app, 100, 24);
        for expected in [
            "Ready",
            "Terminal AI coding assistant",
            "▏",
            "◆ not provided",
        ] {
            assert!(
                output.contains(expected),
                "missing {expected:?} in:\n{output}"
            );
        }
        for unexpected in [
            "就绪",
            "终端 AI 编程助手",
            "输入消息",
            "Enter 发送",
            "Type a message below to get started.",
            "Type a message...",
        ] {
            assert!(
                !output.contains(unexpected),
                "unexpected {unexpected:?} in:\n{output}"
            );
        }

        app.pending_approval = Some("write file".to_string());
        let approval = render_tui_text(&app, 80, 12);
        for expected in [
            "Approval required",
            "Deny",
            "Approve",
            "y approve · n / Esc deny",
        ] {
            assert!(
                approval.contains(expected),
                "missing {expected:?} in:\n{approval}"
            );
        }
        assert!(!approval.contains("批准请求"));

        let rect = super::question_control_rects_in(
            ratatui::layout::Rect::new(0, 0, 80, 3),
            true,
            super::Locale::En,
        );
        let approve = super::approval_action_regions_in(
            ratatui::layout::Rect::new(0, 0, 80, 1),
            super::Locale::En,
        );
        assert!(
            rect.0.width > 6,
            "English Submit button width should include the longer label"
        );
        assert!(
            approve.1.width > 7,
            "English Approve button width should match its label"
        );
    }

    #[test]
    fn english_question_and_usage_panels_render_in_english() {
        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick one",
                    "options": [{"id": "a", "label": "A"}],
                    "recommended": ["a"]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::RecommendedAfterTimeout,
        );
        let mut app = AppState {
            locale: super::Locale::En,
            ..AppState::default()
        };
        let _receiver = open_question(&mut app, request, timed_policy(300), Instant::now());
        let output = render_tui_text(&app, 80, 24);
        for expected in [
            "Question 1/1",
            "(recommended)",
            "Other:",
            "Wait policy: use recommended on timeout",
            "Answers are saved to the local session",
            "Submit",
            "Cancel",
        ] {
            assert!(
                output.contains(expected),
                "missing {expected:?} in:\n{output}"
            );
        }
        for unexpected in ["问题 1/1", "（推荐）", "其他：", "等待策略", "提交", "取消"]
        {
            assert!(
                !output.contains(unexpected),
                "unexpected {unexpected:?} in:\n{output}"
            );
        }
        let (confirm, cancel) = super::question_control_rects_in(
            super::layout_areas(ratatui::layout::Rect::new(0, 0, 80, 24), &app)[2],
            true,
            super::Locale::En,
        );
        assert_eq!(confirm.width, 8);
        assert_eq!(cancel.width, 8);
        assert!(super::point_in_rect(confirm, confirm.x, confirm.y));
        assert!(super::point_in_rect(cancel, cancel.x, cancel.y));

        let mut usage = AppState {
            locale: super::Locale::En,
            usage_panel_open: true,
            ..AppState::default()
        };
        let panel = render_tui_text(&usage, 80, 12);
        assert!(panel.contains("Usage"), "{panel}");
        assert!(panel.contains("Ctrl+O / Esc close"), "{panel}");
        assert!(
            panel.contains("The current backend does not provide usage information."),
            "{panel}"
        );
        assert!(!panel.contains("用量"));

        usage.usage_panel_open = false;
        usage.busy = true;
        usage.status = "Working...".to_string();
        usage.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "hi".to_string(),
            attachments: Vec::new(),
        });
        let output = render_tui_text(&usage, 80, 12);
        assert!(output.contains("hi"), "{output}");
        assert!(output.contains("Working..."), "{output}");
        assert!(!output.contains("助手"), "{output}");
        assert!(!output.contains("Assistant"), "{output}");
    }

    #[test]
    fn branch_is_found_from_nested_workspace_directory() {
        let temp = tempfile::tempdir().expect("temp workspace");
        std::fs::create_dir_all(temp.path().join(".git")).expect("git dir");
        std::fs::write(
            temp.path().join(".git/HEAD"),
            "ref: refs/heads/feature/nested\n",
        )
        .expect("git head");
        let nested = temp.path().join("crates/dilu");
        std::fs::create_dir_all(&nested).expect("nested dir");

        assert_eq!(
            super::read_git_branch(&nested, super::Locale::Zh).as_deref(),
            Some("feature/nested")
        );
    }

    #[test]
    fn branch_is_found_through_relative_gitdir_file() {
        let temp = tempfile::tempdir().expect("temp workspace");
        let workspace = temp.path().join("worktree");
        let gitdir = temp.path().join("gitdir");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::create_dir_all(&gitdir).expect("gitdir");
        std::fs::write(workspace.join(".git"), "gitdir: ../gitdir\n").expect("git file");
        std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/worktree\n").expect("git head");

        assert_eq!(
            super::read_git_branch(&workspace, super::Locale::Zh).as_deref(),
            Some("worktree")
        );
    }

    #[test]
    fn usage_panel_scroll_reaches_wrapped_last_request() {
        let store = Arc::new(UsageStore::new());
        let model = format!("start-{}-END", "x".repeat(240));
        send_usage_event(
            &store,
            "provider.openai",
            &model,
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        let mut app = app_with_input("prompt");
        app.usage_store = Some(store);
        app.usage_panel_open = true;
        app.usage_scroll = u16::MAX;

        let output = render_tui_text(&app, 50, 12);
        assert!(output.contains("-END"), "{output}");
    }

    #[test]
    fn question_prompt_wrap_keeps_tail_visible() {
        let prompt = format!("{}TAIL", "word ".repeat(80));
        let request = question_request(
            serde_json::json!({
                "questions": [
                    {
                        "question": prompt,
                        "options": [{"id": "ok", "label": "OK"}]
                    }
                ]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let _receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());

        let output = render_tui_text(&app, 40, 20);
        assert!(output.contains("TAIL"), "{output}");
    }

    #[test]
    fn transcript_wrap_keeps_latest_message_tail_visible() {
        let mut app = AppState::default();
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: format!("{}TAIL", "word ".repeat(80)),
            attachments: Vec::new(),
        });

        let output = render_tui_text(&app, 30, 8);
        assert!(output.contains("TAIL"), "{output}");
    }
    #[test]
    fn git_status_parser_handles_dirty_ahead_behind_and_detached_head() {
        let status = super::parse_git_status_output(
            "## main...origin/main [ahead 2, behind 1]\n M src/lib.rs\n?? notes.txt\n",
        )
        .expect("parse status");
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert!(status.dirty);
        assert_eq!((status.ahead, status.behind), (2, 1));

        let clean = super::parse_git_status_output("## feature/x...origin/feature/x\n")
            .expect("parse clean");
        assert_eq!(clean.branch.as_deref(), Some("feature/x"));
        assert!(!clean.dirty);

        let detached =
            super::parse_git_status_output("## HEAD (no branch)\n").expect("parse detached");
        assert!(detached.branch.is_none());
    }

    #[test]
    fn context_bar_tracks_thresholds_and_fills() {
        assert_eq!(super::context_bar(0.0).0, "░░░░░");
        assert_eq!(super::context_bar(0.21).0, "█░░░░");
        assert_eq!(super::context_bar(0.21).1, Color::Green);
        assert_eq!(super::context_bar(0.75).1, Color::Yellow);
        assert_eq!(super::context_bar(0.95).1, Color::Red);
        assert_eq!(super::context_bar(1.2).0, "█████");
    }

    #[test]
    fn status_mode_parses_known_values_and_falls_back() {
        assert_eq!(
            super::TuiStatusMode::parse(Some("full")),
            super::TuiStatusMode::Full
        );
        assert_eq!(
            super::TuiStatusMode::parse(Some(" Compact ")),
            super::TuiStatusMode::Compact
        );
        assert_eq!(
            super::TuiStatusMode::parse(Some("minimal")),
            super::TuiStatusMode::Minimal
        );
        assert_eq!(
            super::TuiStatusMode::parse(Some("unknown")),
            super::TuiStatusMode::Full
        );
    }

    #[test]
    fn paint_with_respects_no_color() {
        assert_eq!(super::paint_with(false, Color::Cyan), Color::Cyan);
        assert_eq!(super::paint_with(true, Color::Cyan), Color::Reset);
    }

    #[test]
    fn minimal_status_hides_secondary_metrics_but_keeps_context() {
        let mut app = app_with_input("hi");
        let store = Arc::new(UsageStore::new());
        send_usage_event(
            &store,
            "p",
            "m",
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        app.usage_store = Some(store);
        app.status_mode = super::TuiStatusMode::Minimal;
        app.submit();
        app.finish(Ok("done".to_string()), false, None);

        let output = render_tui_text(&app, 100, 20);
        assert!(output.contains("上下文"), "{output}");
        assert!(!output.contains("缓存命中"), "{output}");
        assert!(!output.contains("思考"), "{output}");
    }

    #[test]
    fn busy_footer_shows_active_tool_activity() {
        use dilu_core::events::{EventSubscriber, LifecycleEvent};

        let mut app = app_with_input("hi");
        app.submit();
        let store = Arc::new(dilu_core::activity::ToolActivityStore::new());
        store.on_event(&LifecycleEvent::pre_tool_use("bash", None));
        app.activity = store.status();
        app.activity_store = Some(store);

        let output = render_tui_text(&app, 60, 14);
        assert!(output.contains("工具 bash"), "{output}");
    }

    #[test]
    fn turn_summary_appears_in_transcript_and_is_not_persisted() {
        let mut app = app_with_input("hi");
        let store = Arc::new(UsageStore::new());
        send_usage_event(
            &store,
            "p",
            "m",
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        app.usage_store = Some(store);
        app.submit();
        app.finish(Ok("done".to_string()), false, None);

        assert_eq!(app.messages.len(), 2);
        let summary = app.turn_summary.clone().expect("turn summary");
        assert!(summary.contains("完成"), "{summary}");
        assert!(summary.contains("输出"), "{summary}");
        let output = render_tui_text(&app, 100, 20);
        assert!(output.contains("完成"), "{output}");
    }

    #[test]
    fn usage_panel_shows_latest_context_with_progress_bar() {
        let mut app = AppState::default();
        let store = Arc::new(UsageStore::new());
        send_usage_event(
            &store,
            "p",
            "m",
            Some(known_usage(ContextWindowScope::InputOnly)),
        );
        app.usage_store = Some(store);
        app.usage_panel_open = true;

        let output = render_tui_text(&app, 100, 24);
        assert!(output.contains("最近上下文"), "{output}");
        assert!(output.contains('█') || output.contains('░'), "{output}");
    }

    #[test]
    fn ctrl_y_queues_last_reply_without_dispatching() {
        use crossterm::event::{KeyCode, KeyModifiers};
        use std::sync::mpsc;

        let (commands, receiver) = mpsc::channel();
        let mut app = AppState::default();
        app.messages.push(super::UiMessage {
            role: MessageRole::User,
            content: "question".to_string(),
            attachments: Vec::new(),
        });
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "first answer".to_string(),
            attachments: Vec::new(),
        });
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "last answer".to_string(),
            attachments: Vec::new(),
        });
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
            &commands,
        );
        assert_eq!(app.pending_clipboard.as_deref(), Some("last answer"));
        assert_eq!(app.status, "已复制最后一条回复");
        assert!(receiver.try_recv().is_err());

        app.pending_clipboard = None;
        app.usage_panel_open = true;
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.pending_clipboard.is_none());
    }

    #[test]
    fn ctrl_y_without_assistant_reply_reports_nothing_to_copy() {
        let mut app = AppState::default();
        app.messages.push(super::UiMessage {
            role: MessageRole::User,
            content: "question".to_string(),
            attachments: Vec::new(),
        });
        app.copy_last_assistant();
        assert!(app.pending_clipboard.is_none());
        assert_eq!(app.status, "没有可复制的回复");
    }

    #[test]
    fn bracketed_paste_normalizes_newlines_without_sending() {
        let mut app = app_with_input("draft ");
        super::route_paste(&mut app, "line1\r\nline2\rline3\n");
        assert_eq!(app.input, "draft line1\nline2\nline3");
        assert!(!app.busy);
        assert!(app.messages.is_empty());

        super::route_paste(&mut app, "\x1b[31mred\x07\tend");
        assert_eq!(app.input, "draft line1\nline2\nline3[31mred end");

        app.usage_panel_open = true;
        super::route_paste(&mut app, "ignored");
        assert_eq!(app.input, "draft line1\nline2\nline3[31mred end");
        app.usage_panel_open = false;
        app.pending_approval = Some("approval".to_string());
        super::route_paste(&mut app, "ignored");
        assert_eq!(app.input, "draft line1\nline2\nline3[31mred end");
    }

    #[test]
    fn bracketed_paste_fills_focused_other_field_up_to_limit() {
        let request = question_request(
            serde_json::json!({
                "questions": [{
                    "question": "Pick",
                    "options": [{"id": "a", "label": "Alpha"}]
                }]
            }),
            dilu_core::user_question::UserQuestionWaitMode::WaitForever,
        );
        let mut app = AppState::default();
        let _receiver = open_question(&mut app, request, wait_forever_policy(), Instant::now());
        super::route_paste(&mut app, "ignored on option");
        {
            let form = app.pending_question.as_mut().unwrap();
            assert!(form.other.is_empty());
            form.cursor = 1;
            form.selected = vec![true];
        }
        let long = "a".repeat(4100);
        super::route_paste(&mut app, &long);
        let form = app.pending_question.as_ref().unwrap();
        assert_eq!(form.other.chars().count(), 4000);
        assert!(!form.selected[0]);

        // 已达上限时再次粘贴不改变已选选项。
        app.pending_question.as_mut().unwrap().selected = vec![true];
        super::route_paste(&mut app, "more");
        let form = app.pending_question.as_ref().unwrap();
        assert_eq!(form.other.chars().count(), 4000);
        assert!(form.selected[0]);
    }

    #[test]
    fn osc52_copy_sequence_uses_base64_and_flushes_pending_text() {
        use super::{base64_encode, flush_pending_clipboard, osc52_sequence};

        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"abc"), "YWJj");
        assert_eq!(base64_encode("héllo".as_bytes()), "aMOpbGxv");
        assert_eq!(osc52_sequence("hi"), "\x1b]52;c;aGk=\x07");

        let mut app = AppState::default();
        app.messages.push(super::UiMessage {
            role: MessageRole::Assistant,
            content: "héllo".to_string(),
            attachments: Vec::new(),
        });
        app.copy_last_assistant();
        let mut output = Vec::new();
        flush_pending_clipboard(&mut output, &mut app);
        assert!(app.pending_clipboard.is_none());
        assert_eq!(String::from_utf8(output).unwrap(), "\x1b]52;c;aMOpbGxv\x07");
    }

    const TINY_PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x01\x02\x03\x04";

    fn image_app(supported: bool) -> AppState {
        AppState {
            session_info: Some(super::SessionInfo {
                model: "vision-model".to_string(),
                workspace: std::path::PathBuf::from("/tmp/work"),
                resources: super::SessionResources::default(),
                image_input_supported: supported,
            }),
            ..AppState::default()
        }
    }

    fn tiny_png_attachment() -> dilu_core::ImageAttachment {
        dilu_core::ImageAttachment::from_bytes(
            "image/png",
            Some("clipboard.png".to_string()),
            TINY_PNG.to_vec(),
        )
    }

    fn arm_slash_input(app: &mut AppState, input: &str) {
        app.input = input.to_owned();
        app.slash_execution_armed = true;
    }

    #[test]
    fn ctrl_v_is_ignored_while_approval_is_pending() {
        use std::sync::mpsc;

        let mut app = AppState {
            pending_approval: Some("write file".to_string()),
            ..image_app(true)
        };
        let before = app.status.clone();
        let (commands, _rx) = mpsc::channel::<super::BackendCommand>();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.clipboard_rx.is_none());
        assert!(app.attachments.is_empty());
        assert_eq!(app.status, before);
    }

    #[test]
    fn clipboard_results_add_images_and_late_results_are_discarded() {
        use std::sync::mpsc;

        let mut app = image_app(true);
        app.handle_clipboard_result(Ok(crate::clipboard_image::ClipboardImage::Image(
            tiny_png_attachment(),
        )));
        assert_eq!(app.attachments.len(), 1);
        assert_eq!(app.attachments[0].name.as_deref(), Some("clipboard-1.png"));
        assert!(app.status.contains("已添加图片（1 张）"), "{}", app.status);
        app.handle_clipboard_result(Ok(crate::clipboard_image::ClipboardImage::Image(
            tiny_png_attachment(),
        )));
        assert_eq!(app.attachments[1].name.as_deref(), Some("clipboard-2.png"));

        app.handle_clipboard_result(Ok(crate::clipboard_image::ClipboardImage::NoImage));
        assert!(app.status.contains("剪贴板中没有图片"), "{}", app.status);
        app.handle_clipboard_result(Err(crate::clipboard_image::ClipboardError::Failed(
            "boom".to_string(),
        )));
        assert!(app.status.contains("boom"), "{}", app.status);

        // 读取期间弹出了审批框：结果返回时丢弃，不改动现有附件。
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(crate::clipboard_image::ClipboardImage::Image(
            tiny_png_attachment(),
        )))
        .unwrap();
        app.clipboard_rx = Some(rx);
        app.pending_approval = Some("write file".to_string());
        app.poll_clipboard();
        assert!(app.clipboard_rx.is_none());
        assert_eq!(app.attachments.len(), 2);
        assert!(app.status.contains("已丢弃"), "{}", app.status);
    }

    #[test]
    fn clipboard_disconnected_reader_clears_pending_state() {
        use std::sync::mpsc;

        let mut app = image_app(true);
        let (tx, rx) = mpsc::channel();
        drop(tx);
        app.clipboard_rx = Some(rx);
        app.poll_clipboard();
        assert!(app.clipboard_rx.is_none());
        assert!(app.status.contains("失败"), "{}", app.status);
    }

    #[test]
    fn image_only_submit_queue_and_unsupported_model_guards() {
        let mut app = image_app(true);
        app.add_attachment(tiny_png_attachment());
        let submitted = app.submit().expect("image-only submit");
        assert!(submitted.text.is_empty());
        assert_eq!(submitted.attachments.len(), 1);
        assert!(app.attachments.is_empty());
        assert_eq!(app.messages.last().map(|m| m.role), Some(MessageRole::User));
        assert_eq!(app.messages.last().map(|m| m.attachments.len()), Some(1));

        // 忙碌时带图片排队，附件随排队消息保存。
        app.add_attachment(tiny_png_attachment());
        assert!(app.submit().is_none());
        assert_eq!(app.queued.len(), 1);
        assert_eq!(app.queued[0].1.attachments.len(), 1);
        assert_eq!(
            app.messages.last().map(|m| m.role),
            Some(MessageRole::Queued)
        );
        assert_eq!(app.messages.last().map(|m| m.attachments.len()), Some(1));

        let mut unsupported = image_app(false);
        unsupported.input = "describe".to_string();
        unsupported.add_attachment(tiny_png_attachment());
        assert!(unsupported.submit().is_none());
        assert_eq!(unsupported.input, "describe");
        assert_eq!(unsupported.attachments.len(), 1);
        assert!(
            unsupported.status.contains("不支持图片输入"),
            "{}",
            unsupported.status
        );
    }

    #[test]
    fn backspace_removes_last_attachment_and_btw_or_edit_reject_images() {
        use std::sync::mpsc;

        let mut app = image_app(true);
        app.add_attachment(tiny_png_attachment());
        app.add_attachment(tiny_png_attachment());
        let (commands, rx) = mpsc::channel::<super::BackendCommand>();
        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            &commands,
        );
        assert_eq!(app.attachments.len(), 1);
        assert!(
            app.status.contains("已移除图片（剩余 1 张）"),
            "{}",
            app.status
        );

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL),
            &commands,
        );
        assert_eq!(app.attachments.len(), 1);
        assert!(app.status.contains("旁问不支持图片"), "{}", app.status);
        assert!(rx.try_recv().is_err());

        let mut unsupported = image_app(false);
        unsupported.input = "edit me".to_string();
        unsupported.add_attachment(tiny_png_attachment());
        super::handle_key(
            &mut unsupported,
            KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL),
            &commands,
        );
        assert_eq!(unsupported.input, "edit me");
        assert_eq!(unsupported.attachments.len(), 1);
        assert!(
            unsupported.status.contains("不支持图片输入"),
            "{}",
            unsupported.status
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn pasted_image_paths_become_attachments_and_bad_pastes_stay_text() {
        let dir = tempfile::tempdir().expect("temp dir");
        let one = dir.path().join("one.png");
        let two = dir.path().join("my image.png");
        let bad = dir.path().join("bad.png");
        let big = dir.path().join("big.png");
        std::fs::write(&one, TINY_PNG).unwrap();
        std::fs::write(&two, TINY_PNG).unwrap();
        std::fs::write(&bad, b"not an image").unwrap();
        std::fs::write(&big, TINY_PNG).unwrap();
        let big_file = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
        big_file
            .set_len((dilu_core::IMAGE_MAX_BYTES + 1) as u64)
            .unwrap();
        drop(big_file);

        let mut app = image_app(true);
        super::route_paste(&mut app, one.to_str().unwrap());
        assert_eq!(app.attachments.len(), 1);
        assert_eq!(app.attachments[0].name.as_deref(), Some("one.png"));
        assert!(app.input.is_empty());

        // 带引号、含空格的路径也能识别。
        super::route_paste(&mut app, &format!("\"{}\"", two.display()));
        assert_eq!(app.attachments.len(), 2);
        assert_eq!(app.attachments[1].name.as_deref(), Some("my image.png"));

        // 多行路径一次添加多张图片。
        let multi = format!("{}\n{}", one.display(), two.display());
        super::route_paste(&mut app, &multi);
        assert_eq!(app.attachments.len(), 4);

        // 普通文字仍是输入；损坏图片和超大图片给出提示且不改动已有附件。
        super::route_paste(&mut app, "hello");
        assert_eq!(app.input, "hello");
        super::route_paste(&mut app, bad.to_str().unwrap());
        assert_eq!(app.attachments.len(), 4);
        assert!(app.status.contains("不支持的图片格式"), "{}", app.status);
        super::route_paste(&mut app, big.to_str().unwrap());
        assert_eq!(app.attachments.len(), 4);
        assert!(app.status.contains("图片过大"), "{}", app.status);

        let many =
            vec![one.to_str().unwrap().to_string(); dilu_core::IMAGE_MAX_COUNT + 1].join("\n");
        super::route_paste(&mut app, &many);
        assert_eq!(app.attachments.len(), 4);
        assert!(app.status.contains("数量已达上限"), "{}", app.status);
    }

    #[test]
    fn attachment_summary_renders_in_composer_and_submitted_message() {
        let mut app = image_app(true);
        app.add_attachment(tiny_png_attachment());
        let draft = render_tui_text(&app, 80, 24);
        assert!(draft.contains("图片 1: PNG 12 B"), "{draft}");

        assert!(app.submit().is_some());
        let sent = render_tui_text(&app, 80, 24);
        assert!(sent.contains("图片 1: PNG 12 B"), "{sent}");

        let english = AppState {
            locale: super::Locale::En,
            attachments: vec![tiny_png_attachment()],
            ..image_app(true)
        };
        let text = render_tui_text(&english, 80, 24);
        assert!(text.contains("Image 1: PNG 12 B"), "{text}");
    }
}
