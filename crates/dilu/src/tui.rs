use std::io::{self, Stdout};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossterm::ExecutableCommand;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use dilu_core::agent::InterruptFlag;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackendError {
    Unavailable,
    Failed,
}

pub trait ConversationBackend: Send + 'static {
    fn respond(&mut self, prompt: String) -> Result<String, BackendError>;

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
    ) -> Option<std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>> {
        None
    }

    /// 审批问答桥（approval-engine）：启动时探测一次；None = 后端不开审批门。
    fn approval_channel(&self) -> Option<crate::runtime::ApprovalChannel> {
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
}

#[derive(Debug, PartialEq, Eq)]
enum BackendCommand {
    Prompt(String),
    ForkLastUser,
    ExportTranscript,
    AskBtw(String),
    BringBackBtw,
    Rewind,
    RetractLastUser,
    EditLastUser(String),
}

#[derive(Clone)]
struct BackendResponse {
    result: Result<String, BackendError>,
    /// fork / export 动作的用户可读提示（成功与失败都给文本，System 行展示）。
    notice: Option<String>,
    /// true = 真实模型回合（走 finish 收尾）；false = 动作响应（只推 notice，
    /// 不进 finish，防止空闲窗内吞掉已提交回合的回复）。
    turn: bool,
    session_error: bool,
    unpersisted_response: Option<String>,
    interrupt_handle: Option<InterruptFlag>,
}

pub fn run_tui<B: ConversationBackend>(backend: B) -> io::Result<()> {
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
    let worker = spawn_backend(backend, command_receiver, result_sender)?;
    let mut app = AppState {
        interrupt_handle: initial_interrupt,
        session_actions: session_actions.then_some(SessionActions),
        injection_queue,
        pending_approval: None,
        ..AppState::default()
    };

    loop {
        terminal.draw(|frame| render(frame, &app))?;
        drain_backend_results(&mut app, &result_receiver, &command_sender);
        drain_approval_requests(&mut app, approval_channel.as_ref());
        if app.should_quit {
            break;
        }
        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            // 审批键位（approval-engine 3.3）：y / n / Esc 即刻回发结局；
            // worker 在 prompt() 里阻塞等答案，UI 不卡。待审批时先于
            // handle_key 消费，避免 y/n 被当普通输入压进输入框（双消费）。
            if let Some(channel) = approval_channel.as_ref()
                && app.pending_approval.is_some()
                && matches!(
                    key.code,
                    KeyCode::Char('y' | 'Y' | 'n' | 'N') | KeyCode::Esc
                )
            {
                handle_approval_key(&mut app, key, channel);
            } else {
                handle_key(&mut app, key, &command_sender);
            }
        }
    }

    drop(command_sender);
    if app.busy {
        drop(worker);
    } else {
        join_backend(worker)?;
    }
    terminal_session.restore()?;
    Ok(())
}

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
                    BackendCommand::Prompt(prompt) => BackendResponse {
                        result: backend.respond(prompt),
                        notice: None,
                        turn: true,
                        session_error: backend.is_session_error(),
                        unpersisted_response: backend.take_unpersisted_response(),
                        interrupt_handle: backend.interrupt_handle(),
                    },
                    BackendCommand::ForkLastUser => {
                        let (result, notice) = match backend.fork_last_user_message() {
                            Ok(text) => (Ok(text.clone()), Some(text)),
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
                    BackendCommand::ExportTranscript => {
                        let (result, notice) = match backend.export_transcript() {
                            Ok(text) => (Ok(text.clone()), Some(text)),
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
                    BackendCommand::Rewind => {
                        let (result, notice) = match backend.rewind_conversation() {
                            Ok(text) => (Ok(text.clone()), Some(text)),
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
                    BackendCommand::RetractLastUser => {
                        // 打断已在键位处即时触发（UI 线程）；这里只执行撤回。
                        let (result, notice) = match backend.retract_last_message() {
                            Ok(text) => (Ok(text.clone()), Some(format!("Retracted: {text}"))),
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
                    BackendCommand::EditLastUser(content) => {
                        // 打断已在键位处即时触发（UI 线程）；这里只执行编辑。
                        let (result, notice) = match backend.edit_last_message(content) {
                            Ok(text) => (Ok(text.clone()), Some(text)),
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
                    BackendCommand::AskBtw(question) => {
                        let (result, notice) = match backend.ask_btw(question) {
                            // 答案文本直接上屏（notice 模式），result 只作成败信号。
                            Ok(answer) => {
                                (Ok(answer.clone()), Some(format!("[btw answer] {answer}")))
                            }
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
                    BackendCommand::BringBackBtw => {
                        let (result, notice) = match backend.bring_back_btw() {
                            Ok(text) => (Ok(text.clone()), Some(text)),
                            Err(text) => (Err(BackendError::Failed), Some(text)),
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
    if let Some(notice) = response.notice {
        app.messages.push(UiMessage {
            role: MessageRole::System,
            content: notice,
        });
    }
    // 动作响应（fork/export/btw）不是回合：不进 finish，避免空闲窗内把
    // 已提交回合的回复吞掉（review P2-2）；毒化则立即禁用后端，
    // 不等下一次注定失败的尝试（复评 notes）。
    if !response.turn {
        if response.session_error {
            app.backend_available = false;
            app.queued.clear();
            app.status = "Session error; conversation may be incomplete.".to_string();
        }
        return;
    }
    if let Some(next) = app.finish(
        response.result,
        response.session_error,
        response.unpersisted_response,
    ) && commands.send(BackendCommand::Prompt(next)).is_err()
    {
        app.backend_available = false;
        app.finish(Err(BackendError::Unavailable), false, None);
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
                if app.busy {
                    app.finish(Err(BackendError::Unavailable), false, None);
                } else {
                    app.status = "Backend unavailable.".to_string();
                }
                return;
            }
        }
    }
}

fn handle_key(app: &mut AppState, key: KeyEvent, commands: &Sender<BackendCommand>) {
    if key.code == KeyCode::Char('q') && key.modifiers.contains(KeyModifiers::CONTROL) {
        app.exit_requested = true;
        app.should_quit = true;
        return;
    }
    // 硬打断：用户主权，忙时触发即生效，不忙无操作；不可被退出确认拦截。
    if key.code == KeyCode::Char('i') && key.modifiers.contains(KeyModifiers::CONTROL) {
        if app.busy
            && let Some(handle) = app.interrupt_handle.as_ref()
        {
            handle.trigger();
            app.status = "Interrupting...".to_string();
        }
        return;
    }
    // btw 旁路（btw-side-channel）：busy 也可用——插问不干扰主任务；
    // 空输入不发（无问题可问）；命令在 worker 通道排队，主回合结束后处理。
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('b') {
        if !app.backend_available || app.exit_requested || app.input.trim().is_empty() {
            return;
        }
        let question = std::mem::take(&mut app.input);
        app.messages.push(UiMessage {
            role: MessageRole::BtwQuestion,
            content: question.clone(),
        });
        if commands.send(BackendCommand::AskBtw(question)).is_err() {
            app.backend_available = false;
            app.finish(Err(BackendError::Unavailable), false, None);
        }
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('g') {
        if !app.backend_available || app.exit_requested {
            return;
        }
        if commands.send(BackendCommand::BringBackBtw).is_err() {
            app.backend_available = false;
            app.finish(Err(BackendError::Unavailable), false, None);
        }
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
            app.status = "Interrupting; retract queued...".to_string();
        }
        if commands.send(BackendCommand::RetractLastUser).is_err() {
            app.backend_available = false;
            app.finish(Err(BackendError::Unavailable), false, None);
        }
        return;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('w') {
        if !app.backend_available || app.exit_requested || app.input.trim().is_empty() {
            return;
        }
        // 编辑 = 用输入框文本替换最近一条 user 消息（新分支新记录，原文永存）。
        // 空输入不发（无可编辑文本）。
        if app.busy
            && let Some(handle) = app.interrupt_handle.as_ref()
        {
            handle.trigger();
            app.status = "Interrupting; edit queued...".to_string();
        }
        let content = std::mem::take(&mut app.input);
        if commands
            .send(BackendCommand::EditLastUser(content))
            .is_err()
        {
            app.backend_available = false;
            app.finish(Err(BackendError::Unavailable), false, None);
        }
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
        if let Some(command) = command
            && commands.send(command).is_err()
        {
            app.backend_available = false;
            app.finish(Err(BackendError::Unavailable), false, None);
        }
        return;
    }
    if app.exit_requested {
        return;
    }

    match key.code {
        KeyCode::Enter => {
            if let Some(prompt) = app.submit()
                && commands.send(BackendCommand::Prompt(prompt)).is_err()
            {
                app.backend_available = false;
                app.finish(Err(BackendError::Unavailable), false, None);
            }
        }
        KeyCode::Backspace => {
            app.input.pop();
        }
        KeyCode::Char(character)
            if !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            app.input.push(character);
        }
        _ => {}
    }
}

fn render(frame: &mut Frame<'_>, app: &AppState) {
    let areas = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(frame.area());

    frame.render_widget(
        Paragraph::new("dilu").style(Style::default().fg(Color::Cyan)),
        areas[0],
    );

    let mut transcript = Vec::new();
    for message in &app.messages {
        transcript.push(Line::from(Span::styled(
            message.role.label(),
            Style::default().fg(message.role.color()),
        )));
        transcript.extend(message.content.lines().map(Line::from));
        transcript.push(Line::from(""));
    }
    let content_width = usize::from(areas[1].width.saturating_sub(2).max(1));
    let content_height = usize::from(areas[1].height.saturating_sub(2));
    let total_lines = transcript
        .iter()
        .map(|line| line.width().max(1).div_ceil(content_width))
        .sum::<usize>();
    let scroll = u16::try_from(total_lines.saturating_sub(content_height)).unwrap_or(u16::MAX);
    frame.render_widget(
        Paragraph::new(transcript)
            .block(Block::default().borders(Borders::ALL).title("Conversation"))
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        areas[1],
    );
    let input_width = usize::from(areas[2].width.saturating_sub(2));
    // 插入符占 1 列：可视宽只剩 1 列时它会把提示词结尾完全挤出去，此时不追加；
    // 其余宽度照常追加，滚动量保持结尾 + 插入符可见。
    let mut input_line = app.input.clone();
    if input_width >= 2 {
        input_line.push('▏');
    }
    let input_scroll = if input_width == 0 {
        0
    } else {
        u16::try_from(
            Line::from(input_line.as_str())
                .width()
                .saturating_sub(input_width),
        )
        .unwrap_or(u16::MAX)
    };
    frame.render_widget(
        Paragraph::new(input_line)
            .block(Block::default().borders(Borders::ALL))
            .scroll((0, input_scroll)),
        areas[2],
    );
    frame.render_widget(
        Paragraph::new(format!(
            "{}  |  Enter sends  |  Ctrl+Q exits  [Prompt]",
            app.status
        )),
        areas[3],
    );
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MessageRole {
    User,
    Queued,
    BtwQuestion,
    Assistant,
    System,
    Error,
}

impl MessageRole {
    const fn label(self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Queued => "Queued",
            Self::BtwQuestion => "btw",
            Self::Assistant => "Agent",
            Self::System => "Session",
            Self::Error => "Error",
        }
    }

    const fn color(self) -> Color {
        match self {
            Self::User => Color::Green,
            Self::Queued => Color::Yellow,
            Self::BtwQuestion => Color::Yellow,
            Self::Assistant => Color::Cyan,
            Self::System => Color::DarkGray,
            Self::Error => Color::Red,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct UiMessage {
    role: MessageRole,
    content: String,
}

struct AppState {
    input: String,
    messages: Vec<UiMessage>,
    busy: bool,
    queued: std::collections::VecDeque<String>,
    interrupt_handle: Option<InterruptFlag>,
    backend_available: bool,
    exit_requested: bool,
    should_quit: bool,
    status: String,
    /// 后端是否支持分叉 / 导出（不支持时键位忽略，不刷错误）。
    session_actions: Option<SessionActions>,
    /// 运行中注入队列句柄（None = 后端不支持，busy 提交走回合后投递）。
    injection_queue: Option<std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>>,
    /// 待审批文案（approval-engine）：Some 时 y/n/Esc 即答；轮询自审批通道。
    pending_approval: Option<String>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            input: String::new(),
            messages: Vec::new(),
            busy: false,
            queued: std::collections::VecDeque::new(),
            interrupt_handle: None,
            backend_available: true,
            exit_requested: false,
            should_quit: false,
            status: "Ready.".to_string(),
            session_actions: None,
            injection_queue: None,
            pending_approval: None,
        }
    }
}

/// 非阻塞拉取审批请求（approval-engine）：文案上屏并置待答态。
fn drain_approval_requests(app: &mut AppState, channel: Option<&crate::runtime::ApprovalChannel>) {
    let Some(channel) = channel else {
        return;
    };
    while app.pending_approval.is_none()
        && let Some(text) = channel.try_recv_request()
    {
        app.pending_approval = Some(text);
        app.messages.push(UiMessage {
            role: MessageRole::System,
            content: "Approval needed: approve? [y]es / [n]o".to_string(),
        });
        app.status = "Approval needed (y/n).".to_string();
    }
}

/// 审批键位（approval-engine 3.3）：有请求在等时 y/n/Esc 即答；无请求不拦键。
fn handle_approval_key(
    app: &mut AppState,
    key: KeyEvent,
    channel: &crate::runtime::ApprovalChannel,
) {
    if app.pending_approval.is_none() {
        return;
    }
    let outcome = match key.code {
        KeyCode::Char('y') | KeyCode::Char('Y') => {
            Some(dilu_core::approval::PromptOutcome::Approved)
        }
        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
            Some(dilu_core::approval::PromptOutcome::Declined)
        }
        _ => None,
    };
    if let Some(outcome) = outcome {
        let approved = matches!(outcome, dilu_core::approval::PromptOutcome::Approved);
        channel.reply(outcome);
        if let Some(text) = app.pending_approval.take() {
            app.messages.push(UiMessage {
                role: MessageRole::System,
                content: format!(
                    "Approval {} : {}",
                    if approved { "granted" } else { "denied" },
                    text
                ),
            });
        }
        app.status = if app.busy {
            "Working...".to_string()
        } else {
            "Ready.".to_string()
        };
    }
}

/// 分叉 / 导出的能力探测句柄（由 run_tui 启动时对后端探测一次）。
#[derive(Clone, Copy)]
struct SessionActions;

impl AppState {
    /// 不忙时直接发出；忙时入队（转 Queued 显示），回合结束后按序投递。
    fn submit(&mut self) -> Option<String> {
        if !self.backend_available || self.exit_requested || self.input.trim().is_empty() {
            return None;
        }

        let prompt = std::mem::take(&mut self.input);
        if self.busy {
            // 运行中注入：同一条排队消息同步进内核队列，工具边界即注入
            // （回合结束后 finish 照常 pop——若本轮未到边界，两边队列各有一份，
            // finish 投递进 journal 前内核 drain 会先消费注入份，结果仍一条）。
            if let Some(queue) = self.injection_queue.as_ref()
                && let Ok(mut pending) = queue.lock()
            {
                pending.push_back(prompt.clone());
            }
            self.queued.push_back(prompt.clone());
            self.messages.push(UiMessage {
                role: MessageRole::Queued,
                content: prompt,
            });
            self.status = format!("Working... ({} queued)", self.queued.len());
            return None;
        }

        self.messages.push(UiMessage {
            role: MessageRole::User,
            content: prompt.clone(),
        });
        self.busy = true;
        self.status = "Working...".to_string();
        Some(prompt)
    }

    /// 回合结束：展示结果；若有排队消息，取最早一条继续投递并返回它。
    fn finish(
        &mut self,
        result: Result<String, BackendError>,
        session_error: bool,
        unpersisted_response: Option<String>,
    ) -> Option<String> {
        if !self.busy {
            return None;
        }

        self.busy = false;
        match result {
            Ok(response) => {
                self.messages.push(UiMessage {
                    role: MessageRole::Assistant,
                    content: response,
                });
                self.status = "Ready.".to_string();
            }
            Err(error) => {
                if session_error {
                    self.backend_available = false;
                    self.queued.clear();
                    if let Some(response) = unpersisted_response {
                        self.messages.push(UiMessage {
                            role: MessageRole::Assistant,
                            content: response,
                        });
                    }
                }
                let message = match error {
                    BackendError::Unavailable => "Backend unavailable.",
                    BackendError::Failed if session_error => {
                        "Session error; conversation may be incomplete."
                    }
                    BackendError::Failed => "Request failed.",
                };
                self.messages.push(UiMessage {
                    role: MessageRole::Error,
                    content: message.to_string(),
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
            while let Some(front) = self.queued.front().cloned() {
                if self.injection_queue_contains(&front) {
                    self.queued.pop_front();
                    self.remove_from_injection_queue(&front);
                    self.busy = true;
                    self.status = "Working...".to_string();
                    return Some(front);
                }
                self.queued.pop_front();
            }
            return None;
        }
        if let Some(next) = self.queued.pop_front() {
            self.busy = true;
            self.status = "Working...".to_string();
            return Some(next);
        }
        None
    }

    /// 消息是否仍在注入队列中等待内核消费。内容比对在无重复内容时精确；
    /// 重复内容跨边界并存是已知边界情形（观察等价或少数一条），不做计数对账。
    fn injection_queue_contains(&self, prompt: &str) -> bool {
        self.injection_queue
            .as_ref()
            .and_then(|queue| queue.lock().ok())
            .is_some_and(|pending| pending.iter().any(|queued| queued == prompt))
    }

    /// 从注入队列移除一条（转正投递时调用，防止该消息再被边界注入重复）。
    fn remove_from_injection_queue(&self, prompt: &str) {
        if let Some(queue) = self.injection_queue.as_ref()
            && let Ok(mut pending) = queue.lock()
            && let Some(position) = pending.iter().position(|queued| queued == prompt)
        {
            pending.remove(position);
        }
    }
}

struct TerminalSession {
    raw_mode_enabled: bool,
    alternate_screen_enabled: bool,
    cursor_hidden: bool,
}

impl TerminalSession {
    fn enter() -> io::Result<Self> {
        let mut session = Self {
            raw_mode_enabled: false,
            alternate_screen_enabled: false,
            cursor_hidden: false,
        };
        enable_raw_mode()?;
        session.raw_mode_enabled = true;
        let mut stdout = io::stdout();
        stdout.execute(EnterAlternateScreen)?;
        session.alternate_screen_enabled = true;
        stdout.execute(Hide)?;
        session.cursor_hidden = true;
        Ok(session)
    }

    fn restore(&mut self) -> io::Result<()> {
        let mut first_error = None;
        let mut stdout: Stdout = io::stdout();
        if self.cursor_hidden {
            match stdout.execute(Show) {
                Ok(_) => self.cursor_hidden = false,
                Err(error) => first_error = Some(error),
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

    use super::{AppState, BackendError, MessageRole};

    fn app_with_input(input: &str) -> AppState {
        AppState {
            input: input.to_string(),
            ..AppState::default()
        }
    }

    #[test]
    fn submits_the_original_nonblank_prompt_once() {
        let mut app = app_with_input("  fix this  ");

        assert_eq!(app.submit(), Some("  fix this  ".to_string()));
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
        assert_eq!(app.submit(), Some("first".to_string()));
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
        assert_eq!(next.as_deref(), Some("second"));
        assert!(app.busy);
        let next = app.finish(Ok("done 2".to_string()), false, None);
        assert_eq!(next, None);
        assert!(!app.busy);
    }

    #[test]
    fn queued_prompts_keep_submission_order() {
        let mut app = app_with_input("first");
        assert_eq!(app.submit(), Some("first".to_string()));
        for prompt in ["second", "third"] {
            app.input = prompt.to_string();
            app.submit();
        }

        let next = app.finish(Ok("a".to_string()), false, None);
        assert_eq!(next.as_deref(), Some("second"));
        let next = app.finish(Ok("b".to_string()), false, None);
        assert_eq!(next.as_deref(), Some("third"));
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
        assert_eq!(app.status, "Interrupting...");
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
    fn renders_input_transcript_and_status() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = app_with_input("next step");
        app.submit();

        let backend = TestBackend::new(60, 12);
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

        assert!(output.contains("Conversation"));
        assert!(output.contains("Prompt"));
        assert!(output.contains("next step"));
        assert!(output.contains("Working..."));

        terminal.backend_mut().resize(80, 16);
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("redraw resized UI");
        let resized_output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(resized_output.contains("next step"));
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

    /// 评审缺陷回归：3 列终端里输入框只有 1 列内容宽，插入符不得遮住提示词结尾。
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
            .find(|text| text.contains("│i"))
            .expect("prompt content row");

        assert!(!prompt_row.contains("▏"), "prompt row: {prompt_row:?}");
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
            Some(super::BackendCommand::Prompt("hi".to_owned()))
        );

        super::handle_key(
            &mut app,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL),
            &commands,
        );
        assert!(app.exit_requested);
        assert!(app.busy);
        assert!(app.should_quit);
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
        assert_eq!(next.as_deref(), Some("second"));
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
        assert_eq!(
            app.messages[2].content,
            "Session error; conversation may be incomplete."
        );
        assert_eq!(app.status, "Session error; conversation may be incomplete.");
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
        let queue: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>> =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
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
        assert_eq!(next.as_deref(), Some("mid-turn nudge"));
        assert!(app.busy);
        assert_eq!(queue.lock().expect("queue").len(), 0);
        assert_eq!(app.queued.len(), 0);

        // 内核已消费注入（镜像不在注入队列）→ 镜像丢弃，不作为新回合重发。
        app.busy = true;
        app.queued.push_back("already injected".to_owned());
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
        assert_eq!(app.messages[3].content, "Request failed.");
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
                if content == "edited text"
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
                notice: Some("Retracted: second question".to_owned()),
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
                notice: Some("Rewound; the last exchange stays in the session file.".to_owned()),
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
                notice: Some("Brought the latest btw answer back; it will join the conversation at the next tool boundary.".to_owned()),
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
}
