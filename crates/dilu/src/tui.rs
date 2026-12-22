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
}

struct BackendResponse {
    result: Result<String, BackendError>,
    session_error: bool,
    unpersisted_response: Option<String>,
    interrupt_handle: Option<InterruptFlag>,
}

pub fn run_tui<B: ConversationBackend>(backend: B) -> io::Result<()> {
    let mut terminal_session = TerminalSession::enter()?;
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let (command_sender, command_receiver) = mpsc::channel();
    let (result_sender, result_receiver) = mpsc::channel();
    // 移动进 worker 前先取一次句柄；忙时初始无回合，句柄为 None 是正常的。
    let initial_interrupt = backend.interrupt_handle();
    let worker = spawn_backend(backend, command_receiver, result_sender)?;
    let mut app = AppState {
        interrupt_handle: initial_interrupt,
        ..AppState::default()
    };

    loop {
        terminal.draw(|frame| render(frame, &app))?;
        drain_backend_results(&mut app, &result_receiver, &command_sender);
        if app.should_quit {
            break;
        }
        if event::poll(Duration::from_millis(50))?
            && let Event::Key(key) = event::read()?
            && key.kind == KeyEventKind::Press
        {
            handle_key(&mut app, key, &command_sender);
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
    commands: Receiver<String>,
    results: Sender<BackendResponse>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("dilu-tui-backend".to_string())
        .spawn(move || {
            for prompt in commands {
                let response = BackendResponse {
                    result: backend.respond(prompt),
                    session_error: backend.is_session_error(),
                    unpersisted_response: backend.take_unpersisted_response(),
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

fn drain_backend_results(
    app: &mut AppState,
    results: &Receiver<BackendResponse>,
    commands: &Sender<String>,
) {
    loop {
        match results.try_recv() {
            Ok(response) => {
                app.interrupt_handle = response.interrupt_handle;
                if let Some(next) = app.finish(
                    response.result,
                    response.session_error,
                    response.unpersisted_response,
                ) && commands.send(next).is_err()
                {
                    app.backend_available = false;
                    app.finish(Err(BackendError::Unavailable), false, None);
                }
            }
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

fn handle_key(app: &mut AppState, key: KeyEvent, commands: &Sender<String>) {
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
    if app.exit_requested {
        return;
    }

    match key.code {
        KeyCode::Enter => {
            if let Some(prompt) = app.submit()
                && commands.send(prompt).is_err()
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
    Assistant,
    Error,
}

impl MessageRole {
    const fn label(self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Queued => "Queued",
            Self::Assistant => "Agent",
            Self::Error => "Error",
        }
    }

    const fn color(self) -> Color {
        match self {
            Self::User => Color::Green,
            Self::Queued => Color::Yellow,
            Self::Assistant => Color::Cyan,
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
        }
    }
}

impl AppState {
    /// 不忙时直接发出；忙时入队（转 Queued 显示），回合结束后按序投递。
    fn submit(&mut self) -> Option<String> {
        if !self.backend_available || self.exit_requested || self.input.trim().is_empty() {
            return None;
        }

        let prompt = std::mem::take(&mut self.input);
        if self.busy {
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

        // 排队消息接续投递：转正为 busy 并送后端。
        if let Some(next) = self.queued.pop_front() {
            self.busy = true;
            self.status = "Working...".to_string();
            return Some(next);
        }
        None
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
        assert_eq!(receiver.try_recv().ok().as_deref(), Some("hi"));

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
            .send(app.submit().expect("submit prompt"))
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
            .send(next.expect("queued prompt"))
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
            .send(app.submit().expect("submit prompt"))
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
}
