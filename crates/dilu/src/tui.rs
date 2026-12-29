use std::io::{self, Stdout};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crossterm::ExecutableCommand;
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, HorizontalAlignment, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};

use dilu_core::agent::InterruptFlag;
use dilu_core::usage::{
    ContextWindowScope, CostKind, CostSummary, UsageRequest, UsageSnapshot, UsageStore,
    UsageSummary, UsageTotals,
};
use dilu_core::user_question::{
    UserQuestionAnswer, UserQuestionOutcome, UserQuestionPolicy, UserQuestionRequest,
    UserQuestionWaitMode,
};

use crate::SESSION_ERROR_TEXT;
use crate::question_gate::{QuestionChannel, QuestionPrompt as IncomingQuestionPrompt};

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

    /// 当前进程用量账本；None 表示后端不报告用量。
    fn usage_store(&self) -> Option<Arc<UsageStore>> {
        None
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
    let question_channel = backend.question_channel();
    let usage_store = backend.usage_store();
    let worker = spawn_backend(backend, command_receiver, result_sender)?;
    let mut app = AppState {
        interrupt_handle: initial_interrupt,
        session_actions: session_actions.then_some(SessionActions),
        injection_queue,
        pending_approval: None,
        usage_store,
        ..AppState::default()
    };

    loop {
        let now = Instant::now();
        drain_backend_results(&mut app, &result_receiver, &command_sender);
        // 审批到达优先：问题被冻结隐藏，计时暂停；随后才判断问题请求与超时。
        drain_approval_requests(&mut app, approval_channel.as_ref(), now);
        drain_question_requests(&mut app, question_channel.as_ref(), now);
        tick_question_timeout(&mut app, now);
        if app.should_quit {
            break;
        }
        let decision_visible = app.pending_approval.is_some() || app.pending_question.is_some();
        terminal_session.set_mouse_capture(decision_visible)?;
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
    terminal_session.restore()?;
    Ok(())
}

/// 非回合动作的延迟调用与通知变换：动作体在 match 末尾统一执行。
type SideEffectCall<B> = Box<dyn FnOnce(&mut B) -> Result<String, String> + Send>;
type NoticeTransform = Box<dyn FnOnce(&str) -> String + Send>;

fn spawn_backend<B: ConversationBackend>(
    mut backend: B,
    commands: Receiver<BackendCommand>,
    results: Sender<BackendResponse>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("dilu-tui-backend".to_string())
        .spawn(move || {
            for command in commands {
                // 命令统一形态（收敛J）：turn 与非 turn 都是 (callable,
                // transform, is_turn, clears_unpersisted) 四元组，单一出口组装。
                let is_turn = matches!(command, BackendCommand::Prompt(_));
                let (call, transform): (SideEffectCall<B>, NoticeTransform) = match command {
                    BackendCommand::Prompt(prompt) => (
                        // respond 的 BackendError 文本化进统一形态（收敛J）：
                        // Err 文本走 notice 上屏，result 只作成败信号（同非 turn）。
                        Box::new(move |b: &mut B| {
                            b.respond(prompt).map_err(|error| match error {
                                BackendError::Unavailable => {
                                    String::from("The backend is unavailable.")
                                }
                                BackendError::Failed => {
                                    String::from("The backend failed to handle this command.")
                                }
                                BackendError::ContextOverflow(detail) => detail,
                            })
                        }),
                        Box::new(|text: &str| text.to_owned()) as NoticeTransform,
                    ),
                    BackendCommand::ForkLastUser => (
                        Box::new(|b| b.fork_last_user_message()),
                        Box::new(|text| text.to_owned()),
                    ),
                    BackendCommand::ExportTranscript => (
                        Box::new(|b| b.export_transcript()),
                        Box::new(|text| text.to_owned()),
                    ),
                    BackendCommand::Rewind => (
                        Box::new(|b| b.rewind_conversation()),
                        Box::new(|text| text.to_owned()),
                    ),
                    // 打断已在键位处即时触发（UI 线程）；这里只执行撤回。
                    BackendCommand::RetractLastUser => (
                        Box::new(|b| b.retract_last_message()),
                        Box::new(|text| format!("Retracted: {text}")),
                    ),
                    BackendCommand::EditLastUser(content) => (
                        Box::new(move |b| b.edit_last_message(content)),
                        Box::new(|text| text.to_owned()),
                    ),
                    // 答案文本直接上屏（notice 模式），result 只作成败信号。
                    BackendCommand::AskBtw(question) => (
                        Box::new(|b| b.ask_btw(question)),
                        Box::new(|answer| format!("[btw answer] {answer}")),
                    ),
                    BackendCommand::BringBackBtw => (
                        Box::new(|b| b.bring_back_btw()),
                        Box::new(|text| text.to_owned()),
                    ),
                };
                let (result, notice) = match call(&mut backend) {
                    Ok(text) => (Ok(text.clone()), Some(transform(&text))),
                    Err(text) => (Err(BackendError::Failed), Some(text)),
                };
                let response = BackendResponse {
                    result,
                    notice,
                    turn: is_turn,
                    session_error: backend.is_session_error(),
                    // turn 路 clear（收敛J 同口径）；非 turn 不触碰未持久化响应面。
                    unpersisted_response: if is_turn {
                        backend.take_unpersisted_response()
                    } else {
                        None
                    },
                    interrupt_handle: backend.interrupt_handle(),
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
    }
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
            app.status = SESSION_ERROR_TEXT.to_string();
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
                    app.status = "Backend unavailable.".to_string();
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
            app.status = "Interrupting... (Ctrl+C again to exit)".to_string();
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
        app.usage_panel_open = !app.usage_panel_open;
        app.usage_scroll = 0;
        return;
    }
    // 硬打断优先于用量面板；Esc 仅在空闲时关闭面板，忙时必须停下当前回合。
    if key.code == KeyCode::Esc {
        if app.busy {
            if let Some(handle) = app.interrupt_handle.as_ref() {
                handle.trigger();
            }
            app.status = "Interrupting...".to_string();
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
            app.status = "Interrupting...".to_string();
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
            app.status = "Interrupting; retract queued...".to_string();
        }
        dispatch(app, commands, BackendCommand::RetractLastUser);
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
        dispatch(app, commands, BackendCommand::EditLastUser(content));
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

    match key.code {
        KeyCode::Enter => {
            if let Some(prompt) = app.submit() {
                dispatch(app, commands, BackendCommand::Prompt(prompt));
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
    let area = frame.area();
    let approval_request = app.pending_approval.as_deref();
    let question = approval_request
        .is_none()
        .then_some(app.pending_question.as_ref())
        .flatten();
    let areas = layout_areas(area, app);
    let snapshot = app.usage_store.as_ref().map(|store| store.snapshot());

    render_header(frame, areas[0], app);
    render_transcript(frame, areas[1], app);
    if let Some(request) = approval_request {
        render_approval_panel(frame, areas[2], request, app.approval_focus);
    } else if let Some(form) = question {
        render_question_panel(frame, areas[2], form);
    }
    render_input(frame, areas[3], app);
    render_footer(frame, areas[4], app, snapshot.as_ref());
    if app.usage_panel_open {
        render_usage_panel(
            frame,
            areas[1],
            snapshot.as_ref(),
            app.usage_scroll,
            app.busy,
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
    let footer_height = if decision_visible {
        0
    } else if area.height >= 8 && area.width >= 40 {
        2
    } else if area.height >= 7 && area.width >= 20 {
        1
    } else {
        0
    };
    let input_height = if area.height >= 4 {
        2
    } else if area.height >= 2 {
        1
    } else {
        0
    };
    let header_height = u16::from(area.height >= 3 && !decision_visible);
    let decision_height = if approval_request.is_some() {
        approval_panel_height(area, input_height, approval_request)
    } else if let Some(form) = question {
        question_panel_height(area, input_height, form)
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

const QUESTION_NOTICE: &str =
    "Answers are saved to the local session and sent to the current model.";

fn question_panel_height(area: Rect, input_height: u16, form: &QuestionForm) -> u16 {
    let question = form.current_question();
    let prompt_rows = wrapped_rows(&question.question, area.width);
    let notice_rows = wrapped_rows(QUESTION_NOTICE, area.width);
    let content_rows = prompt_rows
        .saturating_add(question.options.len())
        .saturating_add(1) // Other
        .saturating_add(1) // wait policy
        .saturating_add(notice_rows);
    let required = content_rows.saturating_add(2); // top border + controls
    u16::try_from(required)
        .unwrap_or(u16::MAX)
        .min(area.height.saturating_sub(input_height))
}

fn question_policy_text(form: &QuestionForm) -> String {
    match form.policy.mode {
        UserQuestionWaitMode::WaitForever => {
            "Wait policy: wait_forever (no timeout active)".to_string()
        }
        UserQuestionWaitMode::RecommendedAfterTimeout => {
            let remaining = form.remaining_at(Instant::now());
            let seconds = if remaining.is_zero() {
                0
            } else {
                remaining
                    .as_secs()
                    .saturating_add(u64::from(remaining.subsec_nanos() > 0))
            };
            format!(
                "Wait policy: recommended_after_timeout; time remaining: {:02}:{:02}",
                seconds / 60,
                seconds % 60
            )
        }
    }
}

fn render_question_panel(frame: &mut Frame<'_>, area: Rect, form: &QuestionForm) {
    if area.height == 0 {
        return;
    }
    let question = form.current_question();
    let total = form.request.questions.len();
    let block = Block::default()
        .borders(Borders::TOP)
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            format!("Question {}/{}", form.current + 1, total),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    frame.render_widget(block, area);

    let geometry = question_geometry(area, form);
    let content = geometry.content;
    let content_bottom = content.y.saturating_add(content.height);
    let focused_style = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD | Modifier::REVERSED);
    let normal_style = Style::default();

    if geometry.prompt_height > 0 {
        frame.render_widget(
            Paragraph::new(question.question.as_str()).wrap(Wrap { trim: false }),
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
            if recommended { " (Recommended)" } else { "" }
        );
        let style = if focused { focused_style } else { normal_style };
        frame.render_widget(Paragraph::new(Span::styled(line, style)), *rect);
    }
    if let Some(rect) = geometry.other_row {
        let focused = form.focus == QuestionFocus::Fields && form.cursor == question.options.len();
        let has_text = !form.other.trim().is_empty();
        let shown = if form.other.is_empty() {
            "<type your answer>"
        } else {
            form.other.as_str()
        };
        let line = format!(
            "{}[{}] Other: {shown}",
            if focused { "> " } else { "  " },
            if has_text { "x" } else { " " }
        );
        let style = if focused { focused_style } else { normal_style };
        frame.render_widget(Paragraph::new(Span::styled(line, style)), rect);
    }

    let meta_start = content
        .y
        .saturating_add(geometry.prompt_height)
        .saturating_add(u16::try_from(question.options.len()).unwrap_or(u16::MAX))
        .saturating_add(1);
    if meta_start < content_bottom {
        frame.render_widget(
            Paragraph::new(question_policy_text(form)),
            Rect {
                x: content.x,
                y: meta_start,
                width: content.width,
                height: 1,
            },
        );
    }
    let notice_start = meta_start.saturating_add(1);
    if notice_start < content_bottom {
        frame.render_widget(
            Paragraph::new(QUESTION_NOTICE).wrap(Wrap { trim: false }),
            Rect {
                x: content.x,
                y: notice_start,
                width: content.width,
                height: content_bottom.saturating_sub(notice_start),
            },
        );
    }

    if area.height >= 2 && area.width > 0 {
        let is_last = form.is_last_question();
        let confirm_label = if is_last { "Submit" } else { "Confirm" };
        let confirm_style = if form.focus == QuestionFocus::Confirm {
            focused_style
        } else {
            Style::default().fg(Color::Cyan)
        };
        let cancel_style = if form.focus == QuestionFocus::Cancel {
            focused_style
        } else {
            Style::default().fg(Color::Cyan)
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
            "{}Cancel",
            if form.focus == QuestionFocus::Cancel {
                "> "
            } else {
                "  "
            }
        );
        let (confirm_rect, _) = question_control_rects(area, is_last);
        let leading = usize::from(confirm_rect.x.saturating_sub(area.x));
        let line = Line::from(vec![
            Span::raw(" ".repeat(leading)),
            Span::styled(confirm_text, confirm_style),
            Span::raw("  "),
            Span::styled(cancel_text, cancel_style),
        ]);
        frame.render_widget(
            Paragraph::new(line),
            Rect {
                x: area.x,
                y: area.y.saturating_add(area.height.saturating_sub(1)),
                width: area.width,
                height: 1,
            },
        );
    }
}

fn approval_panel_height(area: Rect, input_height: u16, request: Option<&str>) -> u16 {
    let Some(request) = request else {
        return 0;
    };
    let content_width = usize::from(area.width.max(1));
    let request_rows = request
        .lines()
        .map(|line| Line::from(line).width().max(1).div_ceil(content_width))
        .sum::<usize>()
        .max(1);
    let required_height = u16::try_from(request_rows.saturating_add(2)).unwrap_or(u16::MAX);
    required_height.min(area.height.saturating_sub(input_height))
}

fn render_approval_panel(frame: &mut Frame<'_>, area: Rect, request: &str, focus: ApprovalFocus) {
    if area.height == 0 {
        return;
    }
    let block = Block::default()
        .borders(Borders::TOP)
        .border_type(BorderType::Plain)
        .border_style(Style::default().fg(Color::Yellow))
        .title(Span::styled(
            "Approval",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    frame.render_widget(block, area);

    let action_height = u16::from(area.height >= 2);
    let request_area = Rect {
        x: area.x,
        y: area.y.saturating_add(1),
        width: area.width,
        height: area.height.saturating_sub(1 + action_height),
    };
    if request_area.height > 0 {
        frame.render_widget(
            Paragraph::new(request).wrap(Wrap { trim: false }),
            request_area,
        );
    }
    if let Some(action_area) = approval_action_row(area) {
        let focused_style = Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED);
        let normal_style = Style::default().fg(Color::Yellow);
        let deny = if focus == ApprovalFocus::Deny {
            "> Deny"
        } else {
            "  Deny"
        };
        let approve = if focus == ApprovalFocus::Approve {
            "> Approve"
        } else {
            "  Approve"
        };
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

fn approval_action_row(area: Rect) -> Option<Rect> {
    (area.height >= 2).then_some(Rect {
        x: area.x,
        y: area.y.saturating_add(area.height.saturating_sub(1)),
        width: area.width,
        height: 1,
    })
}

fn approval_action_regions(area: Rect) -> (Rect, Rect) {
    let row_width = area.width.min(16);
    let row_x = area
        .x
        .saturating_add(area.width.saturating_sub(row_width) / 2);
    let deny_width = row_width.min(6);
    let approve_width = row_width.saturating_sub(7).min(9);
    (
        Rect {
            x: row_x,
            y: area.y,
            width: deny_width,
            height: area.height,
        },
        Rect {
            x: row_x.saturating_add(7),
            y: area.y,
            width: approve_width,
            height: area.height,
        },
    )
}

fn point_in_rect(rect: Rect, column: u16, row: u16) -> bool {
    rect.width > 0
        && rect.height > 0
        && column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

fn render_header(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let (dot, dot_color) = if app.exit_requested {
        ("○", Color::DarkGray)
    } else if !app.backend_available {
        ("●", Color::Red)
    } else if app.pending_approval.is_some() || app.busy {
        ("●", Color::Yellow)
    } else {
        ("●", Color::Green)
    };
    let status = Span::styled(
        app.status.as_str(),
        Style::default()
            .fg(if app.busy { Color::Yellow } else { Color::Gray })
            .add_modifier(Modifier::BOLD),
    );
    let line = if area.width < 30 {
        Line::from(vec![
            Span::styled(dot, Style::default().fg(dot_color)),
            Span::raw(" "),
            status,
        ])
    } else {
        Line::from(vec![
            Span::styled(
                " dilu ",
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(dot, Style::default().fg(dot_color)),
            Span::raw(" "),
            status,
        ])
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn render_transcript(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let mut transcript = vec![Line::from(Span::styled(
        "Conversation",
        Style::default()
            .fg(Color::DarkGray)
            .add_modifier(Modifier::BOLD),
    ))];
    for message in &app.messages {
        transcript.push(Line::from(""));
        transcript.push(Line::from(vec![
            Span::styled(
                format!("{} ", message.role.icon()),
                Style::default()
                    .fg(message.role.color())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                message.role.label(),
                Style::default()
                    .fg(message.role.color())
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        let content_style = message.role.content_style();
        transcript.extend(
            message
                .content
                .lines()
                .map(|line| Line::from(Span::styled(format!("  {line}"), content_style))),
        );
    }
    if app.messages.is_empty() {
        transcript.push(Line::from(Span::styled(
            "  Start a conversation by typing below.",
            Style::default().fg(Color::DarkGray),
        )));
    }
    let content_width = usize::from(area.width.max(1));
    let content_height = usize::from(area.height);
    let total_lines = transcript
        .iter()
        .map(|line| line.width().max(1).div_ceil(content_width))
        .sum::<usize>();
    let scroll = u16::try_from(total_lines.saturating_sub(content_height)).unwrap_or(u16::MAX);
    frame.render_widget(
        Paragraph::new(transcript)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
}

fn render_input(frame: &mut Frame<'_>, area: Rect, app: &AppState) {
    let input_width = usize::from(area.width);
    // 插入符占 1 列：可视宽只剩 1 列时它会把提示词结尾完全挤出去，此时不追加；
    // 其余宽度照常追加，滚动量保持结尾 + 插入符可见。
    let (input_line, input_style, border_color, title) = if app.input.is_empty() {
        (
            if input_width >= 2 {
                "▏Type a message...".to_string()
            } else {
                String::new()
            },
            Style::default().fg(Color::DarkGray),
            if app.busy || app.pending_approval.is_some() {
                Color::Yellow
            } else {
                Color::Cyan
            },
            " Prompt ",
        )
    } else {
        let mut line = app.input.clone();
        if input_width >= 2 {
            line.push('▏');
        }
        (
            line,
            Style::default(),
            if app.busy || app.pending_approval.is_some() {
                Color::Yellow
            } else {
                Color::Cyan
            },
            " Prompt ",
        )
    };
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
    let block = if area.height > 1 {
        Block::default()
            .borders(Borders::TOP)
            .border_type(BorderType::Plain)
            .border_style(Style::default().fg(border_color))
            .title(Span::styled(
                title,
                Style::default()
                    .fg(border_color)
                    .add_modifier(Modifier::BOLD),
            ))
    } else {
        Block::default()
    };
    frame.render_widget(
        Paragraph::new(Span::styled(input_line, input_style))
            .block(block)
            .scroll((0, input_scroll)),
        area,
    );
}

fn render_footer(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &AppState,
    snapshot: Option<&UsageSnapshot>,
) {
    if area.height == 0 {
        return;
    }
    let hints = if app.exit_requested {
        " Finishing current turn and exiting..."
    } else if app.pending_approval.is_some() {
        " y approve · n / Esc deny "
    } else if app.usage_panel_open && app.busy {
        " Esc interrupt · Ctrl+O close · arrows scroll "
    } else if app.usage_panel_open {
        " Ctrl+O / Esc close · arrows scroll "
    } else if app.busy {
        " Esc interrupt · Ctrl+C interrupt / exit · Enter queue · Ctrl+O usage "
    } else {
        " Enter send · Ctrl+C exit · Ctrl+O usage · Ctrl+D exit "
    };
    let lines = if area.height >= 2 {
        vec![
            Line::from(Span::styled(
                usage_footer_text(snapshot),
                Style::default().fg(Color::DarkGray),
            )),
            Line::from(Span::styled(hints, Style::default().fg(Color::DarkGray))),
        ]
    } else {
        vec![Line::from(Span::styled(
            hints,
            Style::default().fg(Color::DarkGray),
        ))]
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

/// 最近一次完成请求的底栏摘要；未知字段省略，未知请求保持未知，不补零。
fn usage_footer_text(snapshot: Option<&UsageSnapshot>) -> String {
    let Some(snapshot) = snapshot else {
        return "Last: usage unknown".to_string();
    };
    let Some(request) = snapshot.requests.last() else {
        return "Last: usage unknown".to_string();
    };
    let identity = request_identity(request)
        .map(|identity| format!("{identity} "))
        .unwrap_or_default();
    match &request.usage {
        Some(usage) => format!("Last: {identity}{}", usage_line(usage)),
        None => format!("Last: {identity}usage unknown"),
    }
}

fn usage_line(usage: &UsageSummary) -> String {
    let mut parts = Vec::new();
    if let Some(total) = usage.total_tokens {
        parts.push(format!("total {}", format_count(total)));
    }
    if let Some(input) = usage.input_tokens {
        parts.push(format!("in {}", format_count(input)));
    }
    if let Some(output) = usage.output_tokens {
        parts.push(format!("out {}", format_count(output)));
    }
    if let Some(read) = usage.cache_read_tokens {
        let label = usage
            .cache_read_ratio
            .map(|ratio| format!("cache R {} ({})", format_count(read), format_ratio(ratio)))
            .unwrap_or_else(|| format!("cache R {}", format_count(read)));
        parts.push(label);
    }
    if let Some(write) = usage.cache_write_tokens {
        parts.push(format!("W {}", format_count(write)));
    }
    if let Some(write_1h) = usage.cache_write_1h_tokens {
        parts.push(format!("1h W {}", format_count(write_1h)));
    }
    if let Some(reasoning) = usage.reasoning_tokens {
        parts.push(format!("reason {}", format_count(reasoning)));
    }
    if let Some(window) = usage.context_window {
        let scope = usage
            .context_window_scope
            .unwrap_or(ContextWindowScope::Unspecified);
        match (scope, usage.input_window_ratio) {
            (ContextWindowScope::InputOnly, Some(ratio)) => parts.push(format!(
                "window {} ({}), request input {} of {} (not current context)",
                format_count(u64::from(window)),
                scope.as_str(),
                format_ratio(ratio),
                format_count(u64::from(window)),
            )),
            _ => parts.push(format!(
                "window {} ({}), input ratio unknown",
                format_count(u64::from(window)),
                scope.as_str()
            )),
        }
    }
    if let Some(rate) = usage.request_average_output_tokens_per_second {
        parts.push(format!("request avg {rate:.1} tok/s"));
    }
    if parts.is_empty() {
        "usage unknown".to_string()
    } else {
        parts.join(", ")
    }
}

/// 明细面板用：在紧凑摘要之外补请求耗时与窗口资料来源。
fn usage_detail_line(usage: &UsageSummary) -> String {
    let mut line = usage_line(usage);
    match usage.request_duration_ms {
        Some(duration) => line.push_str(&format!(", duration {duration} ms")),
        None => line.push_str(", duration unknown"),
    }
    if let Some(window) = usage.context_window {
        let source = usage.context_window_source.as_deref().unwrap_or("unknown");
        line.push_str(&format!(", window {window} source {source}"));
        if let Some(verified) = usage.context_window_verified_at.as_deref() {
            line.push_str(&format!(" verified {verified}"));
        }
    }
    match usage.cost_summary.as_ref() {
        Some(cost) => line.push_str(&format!(", {}", cost_detail_line(cost))),
        None => line.push_str(", cost unknown"),
    }
    line
}

fn cost_detail_line(cost: &CostSummary) -> String {
    let kind = match cost.kind {
        CostKind::ProviderReported => "provider reported",
        CostKind::LocalEstimate => "local estimate, not a bill",
    };
    let verified = cost
        .verified_at
        .as_deref()
        .map(|date| format!(" verified {date}"))
        .unwrap_or_default();
    let conditions = if cost.conditions.is_empty() {
        "none".to_owned()
    } else {
        cost.conditions.join("; ")
    };
    format!(
        "cost {} {} ({kind}; source {}{verified}; conditions {conditions})",
        cost.format_usd(),
        cost.currency,
        cost.source,
    )
}

fn totals_line(snapshot: &UsageSnapshot) -> String {
    let totals = UsageTotals::from_requests(&snapshot.requests);
    let mut parts = vec![format!(
        "requests {} (unknown {})",
        snapshot.requests.len(),
        snapshot.unknown_requests
    )];
    if let Some(total) = totals.total_tokens {
        parts.push(format!("total {}", format_count(total)));
    }
    if let Some(input) = totals.input_tokens {
        parts.push(format!("in {}", format_count(input)));
    }
    if let Some(output) = totals.output_tokens {
        parts.push(format!("out {}", format_count(output)));
    }
    if let Some(read) = totals.cache_read_tokens {
        parts.push(format!("cache R {}", format_count(read)));
    }
    if let Some(write) = totals.cache_write_tokens {
        parts.push(format!("W {}", format_count(write)));
    }
    if let Some(write_1h) = totals.cache_write_1h_tokens {
        parts.push(format!("1h W {}", format_count(write_1h)));
    }
    if let Some(reasoning) = totals.reasoning_tokens {
        parts.push(format!("reason {}", format_count(reasoning)));
    }
    if let Some(cost) = totals.cost_microusd {
        parts.push(format!(
            "cost ${}.{:06} USD",
            cost / 1_000_000,
            cost % 1_000_000
        ));
    }
    parts.join(", ")
}

fn render_usage_panel(
    frame: &mut Frame<'_>,
    area: ratatui::layout::Rect,
    snapshot: Option<&UsageSnapshot>,
    scroll: u16,
    busy: bool,
) {
    let mut lines = vec![Line::from(
        "Scope: this process only, includes subagents and summary calls; not persisted.",
    )];
    if let Some(snapshot) = snapshot {
        lines.push(Line::from(format!("Cumulative: {}", totals_line(snapshot))));
        lines.push(Line::from(""));
        for (index, request) in snapshot.requests.iter().enumerate() {
            let identity = request_identity(request)
                .map(|identity| format!("{identity} "))
                .unwrap_or_default();
            let detail = match &request.usage {
                Some(usage) => usage_detail_line(usage),
                None => "usage unknown".to_string(),
            };
            lines.push(Line::from(format!("#{} {identity}{detail}", index + 1)));
        }
        if snapshot.requests.is_empty() {
            lines.push(Line::from("No reported usage yet."));
        }
    } else {
        lines.push(Line::from(
            "Usage reporting is unavailable for this backend.",
        ));
    }
    let total = lines.len() as u16;
    let height = area.height.saturating_sub(2).max(1);
    let max_scroll = total.saturating_sub(height);
    let scroll = scroll.min(max_scroll);
    frame.render_widget(Clear, area);
    let controls = if busy {
        "Usage (Ctrl+O closes · Esc interrupts)"
    } else {
        "Usage (Ctrl+O / Esc closes)"
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(Style::default().fg(Color::Cyan))
                    .title(Span::styled(
                        format!(" {controls} "),
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    )),
            )
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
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

    const fn label(self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Queued => "Queued",
            Self::BtwQuestion => "btw",
            Self::Assistant => "Agent",
            Self::System => "System",
            Self::Approval => "Approval",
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
            Self::Approval => Color::Yellow,
            Self::Error => Color::Red,
        }
    }

    fn content_style(self) -> Style {
        match self {
            Self::Approval => Style::default().fg(Color::Yellow),
            Self::Error => Style::default().fg(Color::Red),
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
}

struct AppState {
    input: String,
    messages: Vec<UiMessage>,
    busy: bool,
    /// 排队镜像（收敛J）：seq 与内核注入队列对账，重复内容不再歧义。
    queued: std::collections::VecDeque<(u64, String)>,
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
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            input: String::new(),
            messages: Vec::new(),
            busy: false,
            queued: std::collections::VecDeque::new(),
            next_injection_seq: 1,
            interrupt_handle: None,
            backend_available: true,
            exit_requested: false,
            ctrl_c_armed: false,
            should_quit: false,
            status: "Ready.".to_string(),
            session_actions: None,
            injection_queue: None,
            pending_approval: None,
            approval_focus: ApprovalFocus::Deny,
            pending_question: None,
            usage_store: None,
            usage_panel_open: false,
            usage_scroll: 0,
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
        app.status = "Approval needed.".to_string();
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
        app.status = "Question needs an answer.".to_string();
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
        "Working...".to_string()
    } else {
        "Ready.".to_string()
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
        let (deny_area, approve_area) = approval_action_regions(action_area);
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
        app.messages.push(UiMessage {
            role: MessageRole::Approval,
            content: format!(
                "Approval {} : {}",
                if approved { "granted" } else { "denied" },
                text
            ),
        });
    }
    app.approval_focus = ApprovalFocus::Deny;
    app.status = if app.busy {
        "Working...".to_string()
    } else {
        "Ready.".to_string()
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
    let width = usize::from(width.max(1));
    text.lines()
        .map(|line| Line::from(line).width().max(1).div_ceil(width))
        .sum::<usize>()
        .max(1)
}

fn question_control_rects(area: Rect, is_last: bool) -> (Rect, Rect) {
    let confirm_width = if is_last { 8 } else { 9 };
    let cancel_width = 8;
    let total = confirm_width + 2 + cancel_width;
    let row_x = area.x.saturating_add(area.width.saturating_sub(total) / 2);
    let row_y = area.y.saturating_add(area.height.saturating_sub(1));
    let confirm = Rect {
        x: row_x,
        y: row_y,
        width: confirm_width.min(area.width),
        height: 1,
    };
    let cancel_x = row_x.saturating_add(confirm_width).saturating_add(2);
    let cancel_width = cancel_width.min(area.x.saturating_add(area.width).saturating_sub(cancel_x));
    let cancel = Rect {
        x: cancel_x,
        y: row_y,
        width: cancel_width,
        height: 1,
    };
    (confirm, cancel)
}

fn question_geometry(area: Rect, form: &QuestionForm) -> QuestionGeometry {
    let controls_present = area.height >= 2;
    let content_top = area.y.saturating_add(1);
    let content_bottom = if controls_present {
        area.y.saturating_add(area.height).saturating_sub(1)
    } else {
        area.y.saturating_add(area.height)
    };
    let content = Rect {
        x: area.x,
        y: content_top,
        width: area.width,
        height: content_bottom.saturating_sub(content_top),
    };
    let question = form.current_question();
    let prompt_height = u16::try_from(wrapped_rows(&question.question, area.width))
        .unwrap_or(u16::MAX)
        .min(content.height);
    let mut option_rows = Vec::with_capacity(question.options.len());
    let mut y = content_top.saturating_add(prompt_height);
    for index in 0..question.options.len() {
        if y < content_bottom {
            option_rows.push((
                Rect {
                    x: area.x,
                    y,
                    width: area.width,
                    height: 1,
                },
                index,
            ));
        }
        y = y.saturating_add(1);
    }
    let other_row = (y < content_bottom).then_some(Rect {
        x: area.x,
        y,
        width: area.width,
        height: 1,
    });
    let (confirm, cancel) = if controls_present {
        let (confirm, cancel) = question_control_rects(area, form.is_last_question());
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

fn question_hit_test(area: Rect, app: &AppState, column: u16, row: u16) -> Option<QuestionHit> {
    let form = app.pending_question.as_ref()?;
    let geometry = question_geometry(area, form);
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
            let seq = self.next_injection_seq;
            self.next_injection_seq += 1;
            if let Some(queue) = self.injection_queue.as_ref()
                && let Ok(mut pending) = queue.lock()
            {
                pending.push_back(dilu_core::agent::QueuedInjection {
                    seq,
                    prompt: prompt.clone(),
                });
            }
            self.queued.push_back((seq, prompt.clone()));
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
        self.ctrl_c_armed = false;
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
        self.ctrl_c_armed = false;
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
                    BackendError::Unavailable => "Backend unavailable.".to_owned(),
                    BackendError::Failed if session_error => SESSION_ERROR_TEXT.to_owned(),
                    BackendError::Failed => "Request failed.".to_owned(),
                    BackendError::ContextOverflow(text) => text,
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
            // 对账按序号（收敛J）：镜像与注入队列同 seq 生成，重复内容不再
            // 依赖内容相等比对（旧实现是已知歧义边界，已消除）。
            while let Some((seq, front)) = self.queued.front().cloned() {
                if self.injection_queue_contains(seq) {
                    self.queued.pop_front();
                    self.remove_from_injection_queue(seq);
                    self.busy = true;
                    self.status = "Working...".to_string();
                    return Some(front);
                }
                self.queued.pop_front();
            }
            return None;
        }
        if let Some((_, next)) = self.queued.pop_front() {
            self.busy = true;
            self.status = "Working...".to_string();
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
}

impl TerminalSession {
    fn enter() -> io::Result<Self> {
        let mut session = Self {
            raw_mode_enabled: false,
            alternate_screen_enabled: false,
            cursor_hidden: false,
            mouse_capture_enabled: false,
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
    use dilu_core::user_question::UserQuestionOutcome;

    use super::{
        AppState, BackendError, ContextWindowScope, CostKind, CostSummary, MessageRole, UsageStore,
        UsageSummary,
    };
    use crate::SESSION_ERROR_TEXT;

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
        assert_eq!(app.status, "Interrupting... (Ctrl+C again to exit)");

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
        assert_eq!(app.status, "Interrupting...");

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
    fn renderer_labels_message_roles_and_approval_state() {
        use ratatui::{Terminal, backend::TestBackend};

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
            });
        }

        let mut terminal = Terminal::new(TestBackend::new(60, 30)).expect("test terminal");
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

        for label in ["You", "Agent", "System", "Approval", "Error"] {
            assert!(
                output.contains(label),
                "missing role label {label:?}: {output:?}"
            );
        }
    }

    #[test]
    fn pending_approval_shows_request_and_decision_actions() {
        let app = AppState {
            pending_approval: Some("approve file write to REQUEST-7FD2".to_string()),
            status: "Approval needed (y/n).".to_string(),
            ..AppState::default()
        };

        for (width, height) in [(60, 12), (24, 8)] {
            let output = render_tui_text(&app, width, height);
            assert!(
                output.contains("REQUEST-7FD2"),
                "approval request missing at {width}x{height}: {output:?}"
            );
            assert!(
                output.contains("Approve") && output.contains("Deny"),
                "approval actions missing at {width}x{height}: {output:?}"
            );
            let request_position = output.find("REQUEST-7FD2").expect("approval request");
            let prompt_position = output.find("Prompt").expect("prompt region");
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
            output.contains("> Deny"),
            "default deny focus missing: {output:?}"
        );
        assert!(
            output.contains("Approve"),
            "approve action missing: {output:?}"
        );
        assert!(
            !output.contains("> Approve"),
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
                .is_some_and(|message| { message.content == "Approval denied : write a file" })
        );
    }

    fn run_approval_with_mouse_click(
        width: u16,
        height: u16,
        column: u16,
        row: u16,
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

        let (pending, approved) = run_approval_with_mouse_click(60, 12, 33, 9);
        assert!(!pending);
        assert!(matches!(approved, PromptOutcome::Approved));

        let (pending, denied) = run_approval_with_mouse_click(60, 12, 24, 9);
        assert!(!pending);
        assert!(matches!(denied, PromptOutcome::Declined));

        let (pending, approved) = run_approval_with_mouse_click(24, 8, 15, 5);
        assert!(!pending);
        assert!(matches!(approved, PromptOutcome::Approved));

        let (pending, denied) = run_approval_with_mouse_click(24, 8, 6, 5);
        assert!(!pending);
        assert!(matches!(denied, PromptOutcome::Declined));
    }

    #[test]
    fn mouse_click_outside_approval_actions_keeps_the_request_pending() {
        use dilu_core::approval::PromptOutcome;

        let (pending, outcome) = run_approval_with_mouse_click(60, 12, 0, 0);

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
            ratatui::style::Style::default().fg(ratatui::style::Color::Yellow)
        );
        assert_eq!(
            MessageRole::Error.content_style(),
            ratatui::style::Style::default().fg(ratatui::style::Color::Red)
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
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = app_with_input("keep prompt");
        app.busy = true;
        app.status = "Working...".to_string();
        app.messages = vec![
            super::UiMessage {
                role: MessageRole::User,
                content: "old request".to_string(),
            },
            super::UiMessage {
                role: MessageRole::Assistant,
                content: "latest reply".to_string(),
            },
        ];

        let mut terminal = Terminal::new(TestBackend::new(18, 6)).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw compact UI");
        let output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        for expected in ["Working...", "latest reply", "keep prompt"] {
            assert!(
                output.contains(expected),
                "missing {expected:?}: {output:?}"
            );
        }
    }

    #[test]
    fn narrow_footer_keeps_action_hints_and_drops_usage_summary() {
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = app_with_input("prompt");
        app.busy = true;
        app.status = "Working...".to_string();

        let mut terminal = Terminal::new(TestBackend::new(24, 8)).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, &app))
            .expect("draw narrow UI");
        let output = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();

        assert!(output.contains("Working..."), "output: {output:?}");
        assert!(output.contains("Esc interrupt"), "output: {output:?}");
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
        assert_eq!(app.status, "Interrupting... (Ctrl+C again to exit)");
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
            Some(super::BackendCommand::Prompt("hi".to_owned()))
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
        assert_eq!(next.as_deref(), Some("mid-turn nudge"));
        assert!(app.busy);
        assert_eq!(queue.lock().expect("queue").len(), 0);
        assert_eq!(app.queued.len(), 0);

        // 内核已消费注入（镜像不在注入队列）→ 镜像丢弃，不作为新回合重发。
        app.busy = true;
        app.queued.push_back((1, "already injected".to_owned()));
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

    fn render_tui_text(app: &AppState, width: u16, height: u16) -> String {
        use ratatui::{Terminal, backend::TestBackend};

        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| super::render(frame, app))
            .expect("draw UI");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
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
        let text = super::usage_footer_text(Some(&snapshot));
        assert!(text.contains("total 130"), "{text}");
        assert!(text.contains("in 120"), "{text}");
        assert!(text.contains("out 10"), "{text}");
        assert!(text.contains("cache R 100 (83.3%)"), "{text}");
        assert!(text.contains("W 20"), "{text}");
        assert!(text.contains("1h W 5"), "{text}");
        assert!(text.contains("reason 4"), "{text}");
        assert!(text.contains("request input 0.1% of 128000"), "{text}");
        assert!(text.contains("not current context"), "{text}");
        let detail = super::usage_detail_line(&summary);
        assert!(detail.contains("duration 1000 ms"), "{detail}");
        assert!(detail.contains("window 128000 source"), "{detail}");
        assert!(detail.contains("verified 2026-12-29"), "{detail}");
        let totals = dilu_core::usage::UsageTotals::from_requests(&snapshot.requests);
        assert_eq!(totals.total_tokens, Some(130));
        let totals_text = super::totals_line(&snapshot);
        assert!(totals_text.contains("total 130"), "{totals_text}");
        assert!(totals_text.contains("reason 4"), "{totals_text}");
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
        assert!(
            flat.contains("cost $2.992500 USD (local estimate, not a bill"),
            "{flat}"
        );
        assert!(
            flat.contains("source https://example.test/pricing verified 2026-12-29"),
            "{flat}"
        );
        assert!(flat.contains("conditions service_tier:standard;"), "{flat}");
        assert!(flat.contains("input_tier:standard"), "{flat}");
        assert!(!AppState::default().usage_panel_open);
        assert_eq!(app.input, "keep this prompt");
        assert!(
            app.messages
                .iter()
                .any(|message| message.content == "keep this transcript")
        );

        let detail = super::usage_detail_line(&summary);
        assert!(detail.contains("cost $2.992500 USD"), "{detail}");
        assert!(detail.contains("local estimate, not a bill"), "{detail}");
        let totals = super::totals_line(&store.snapshot());
        assert!(totals.contains("cost $2.992500 USD"), "{totals}");
        let footer = super::usage_footer_text(Some(&store.snapshot()));
        assert!(!footer.contains("cost"), "{footer}");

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
        assert!(unknown_detail.ends_with("cost unknown"), "{unknown_detail}");
        assert!(!unknown_detail.contains("$0.000000"));
        let unknown_store = UsageStore::new();
        send_usage_event(
            &unknown_store,
            "provider.anthropic",
            "claude",
            Some(unknown),
        );
        let unknown_totals = super::totals_line(&unknown_store.snapshot());
        assert!(!unknown_totals.contains("cost"), "{unknown_totals}");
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
            detail.contains("cost $0.000000 USD (provider reported"),
            "{detail}"
        );
        assert!(!detail.contains("local estimate"), "{detail}");
        assert!(detail.contains("conditions none"), "{detail}");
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
        let snapshot = store.snapshot();
        assert_eq!(
            super::usage_footer_text(Some(&snapshot)),
            "Last: provider.anthropic/claude usage unknown"
        );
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
        assert!(flat.contains(
            "Scope: this process only, includes subagents and summary calls; not persisted."
        ));
        assert!(flat.contains("Cumulative: requests 2 (unknown 1), total 300, in 200, out 100"));
        assert!(flat.contains("cache R 80, W 30, 1h W 10, reason 20"));
        assert!(flat.contains("#1 provider.openai/gpt-5 total 300, in 200, out 100"));
        assert!(flat.contains("cache R 80 (40.0%), W 30, 1h W 10, reason 20"));
        assert!(flat.contains("window 128000"));
        assert!(flat.contains("request input 0.2%"));
        assert!(flat.contains("not current context"));
        assert!(flat.contains("#2 provider.anthropic/claude usage unknown"));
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
        assert!(line.contains("window 128000 (input_output_total), input ratio unknown"));
        assert!(!line.contains("request input"));
        let line = super::usage_line(&known_usage(ContextWindowScope::Unspecified));
        assert!(line.contains("window 128000 (unspecified), input ratio unknown"));
        assert!(!line.contains("request input"));
    }

    #[test]
    fn local_context_limit_never_becomes_a_vendor_window() {
        use std::collections::HashMap;

        let mut variables = HashMap::new();
        variables.insert("DILU_PROVIDER".to_owned(), "gemini".to_owned());
        variables.insert("GEMINI_API_KEY".to_owned(), "dummy-key".to_owned());
        variables.insert("DILU_CONTEXT_TOKEN_LIMIT".to_owned(), "64000".to_owned());
        let config = crate::config::RuntimeConfig::from_env_map(&variables).expect("config");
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
        assert!(!super::usage_detail_line(&summary).contains("window"));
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
        assert!(idle.contains("Enter send"), "{idle}");
        assert!(idle.contains("Ctrl+C exit"), "{idle}");
        assert!(!idle.contains("Esc interrupt"), "{idle}");

        app.busy = true;
        let busy = render_tui_text(&app, 80, 12);
        assert!(busy.contains("Esc interrupt"), "{busy}");
        assert!(busy.contains("Ctrl+C interrupt / exit"), "{busy}");

        app.busy = false;
        app.usage_panel_open = true;
        let panel = render_tui_text(&app, 80, 12);
        assert!(panel.contains("Ctrl+O / Esc close"), "{panel}");

        app.busy = true;
        let busy_panel = render_tui_text(&app, 80, 12);
        assert!(busy_panel.contains("Esc interrupt"), "{busy_panel}");
        assert!(busy_panel.contains("Ctrl+O close"), "{busy_panel}");
        assert!(busy_panel.contains("Esc interrupts"), "{busy_panel}");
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
        assert_eq!(
            super::usage_footer_text(Some(&snapshot)),
            "Last: provider.openai_responses/gpt-5 usage unknown"
        );
        let detail = super::usage_detail_line(&summary);
        assert!(detail.contains("window 200000"), "{detail}");
        assert!(detail.contains("request input 0.1% of 200000"), "{detail}");
        assert!(detail.contains("not current context"), "{detail}");
        assert!(super::usage_line(&summary).contains("reason 4"));
        assert!(!super::usage_line(&summary).contains("reason 8"));
    }

    #[test]
    fn cost_rule_flow_reaches_event_jsonl_trace_and_tui() {
        use dilu_core::ProviderId;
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
            ProviderId::Anthropic,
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
            detail.contains("cost $0.001929 USD (local estimate, not a bill"),
            "{detail}"
        );
        assert!(
            detail.contains("source https://platform.claude.com/docs/en/about-claude/pricing"),
            "{detail}"
        );
        assert!(detail.contains("verified 2026-12-29"), "{detail}");
        assert!(detail.contains("service_tier:standard"), "{detail}");
        let totals = super::totals_line(&snapshot);
        assert!(totals.contains("cost $0.001929 USD"), "{totals}");
        let footer = super::usage_footer_text(Some(&snapshot));
        assert!(!footer.contains("cost"), "{footer}");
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
            "Question 1/2",
            "Choose deployment target",
            "Production",
            "(Recommended)",
            "Other",
            "Wait policy: wait_forever (no timeout active)",
            "Answers are saved to the local session",
            "Confirm",
            "Cancel",
            "[ ]",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text:?}");
        }
        assert!(!text.contains("Submit"));
        // 推荐项只标记不预选。
        assert!(text.contains("[ ] Production (Recommended)") || text.contains("[ ] Production"));

        send_question_keys(&mut app, &[KeyCode::Enter]);
        let text = render_tui_text(&app, 80, 24);
        assert!(text.contains("Question 2/2"));
        assert!(text.contains("Submit"));
        assert!(!text.contains("Confirm"));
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
        assert!(text.contains("recommended_after_timeout"));
        assert!(text.contains("time remaining:"));
        assert!(text.contains("[ ] Alpha (Recommended)"));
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
        assert!(text.contains("Approval"));
        assert!(!text.contains("Question 1/1"));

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
        assert!(app.status.contains("Ctrl+C again"));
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
}
