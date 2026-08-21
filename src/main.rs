#[cfg(target_os = "ios")]
compile_error!("Shunt does not support iOS");

mod agent_icons;
mod app;
mod icons;
mod input;
mod nerd_font;
mod notifications;
mod process;
mod runtime;
mod session;
mod ui;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use agent_icons::AgentIcons;
use app::{App, ShortcutAction};
#[cfg(windows)]
use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
#[cfg(unix)]
use ratatui::crossterm::style::Print;
use ratatui::{
    DefaultTerminal, Terminal,
    backend::Backend,
    buffer::Cell,
    crossterm::{
        cursor::SetCursorStyle,
        event::{
            self, DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste,
            EnableFocusChange, Event, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
            PushKeyboardEnhancementFlags,
        },
        execute,
        terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
    },
    layout::{Position, Rect},
};
use runtime::{AppEvent, EventQueue, EventSender, FRAME_INTERVAL, PresentationScheduler};

const MAINTENANCE_INTERVAL: Duration = Duration::from_millis(250);
const ATTENTION_FRAME_INTERVAL: Duration = Duration::from_millis(33);
const EVENT_READER_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[cfg(unix)]
const ENABLE_MOUSE_CAPTURE: &str = "\x1b[?1006h\x1b[?1000h\x1b[?1002h";
#[cfg(unix)]
const DISABLE_MOUSE_CAPTURE: &str = "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l";

struct EventReader {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl EventReader {
    fn spawn(events: EventSender) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let reader_stop = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("shunt-event-reader".into())
            .spawn(move || {
                while !reader_stop.load(Ordering::Relaxed) {
                    match event::poll(EVENT_READER_POLL_INTERVAL) {
                        Ok(true) => {
                            let result = event::read();
                            let failed = result.is_err();
                            if !events.terminal(result) || failed {
                                return;
                            }
                        }
                        Ok(false) => {}
                        Err(error) => {
                            events.terminal(Err(error));
                            return;
                        }
                    }
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for EventReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct SyncOutputGuard;

impl SyncOutputGuard {
    fn begin() -> io::Result<Self> {
        execute!(io::stdout(), BeginSynchronizedUpdate)?;
        Ok(Self)
    }
}

impl Drop for SyncOutputGuard {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), EndSynchronizedUpdate);
    }
}

// A cursor move does not dirty an otherwise unchanged target cell. Re-emit that cell so the
// outer terminal cannot retain the glyph cached under the cursor from the previously focused pane.
fn repaint_cursor_cell<B: Backend>(
    terminal: &mut Terminal<B>,
    position: Position,
    cell: &Cell,
) -> Result<(), B::Error> {
    let backend = terminal.backend_mut();
    backend.draw(std::iter::once((position.x, position.y, cell)))?;
    backend.set_cursor_position(position)?;
    backend.flush()
}

fn main() -> io::Result<()> {
    install_panic_hook();
    let shutdown = termination_flag()?;
    let mut terminal = match ratatui::try_init() {
        Ok(terminal) => terminal,
        Err(error) => {
            ratatui::restore();
            return Err(error);
        }
    };
    let agent_icons = AgentIcons::detect();
    if let Err(error) = enable_terminal_features() {
        let _ = disable_terminal_features();
        ratatui::restore();
        return Err(error);
    }

    let run_result = run(&mut terminal, &agent_icons, &shutdown);
    let chrome_result = disable_terminal_features();
    let restore_result = ratatui::try_restore();

    run_result?;
    chrome_result?;
    restore_result
}

fn run(
    terminal: &mut DefaultTerminal,
    agent_icons: &AgentIcons,
    shutdown: &AtomicBool,
) -> io::Result<()> {
    let initial = terminal.size()?;
    let mut screen = Rect::new(0, 0, initial.width, initial.height);
    let initial_viewport = ui::viewport_size(screen);
    let (mut events, event_sender) = EventQueue::new();
    let event_reader = EventReader::spawn(event_sender.clone())?;
    let mut app = App::new(initial_viewport, event_sender)?;
    let mut hit_targets = Vec::new();
    let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
    let mut next_maintenance = Instant::now();
    let mut next_attention_frame = None;
    let mut applied_cursor_style = None;
    let mut presented_cursor = None;

    while !app.should_quit() && !shutdown.load(Ordering::Relaxed) {
        while let Some(event) = events.try_recv()? {
            handle_event(event, &mut app, &mut scheduler, &hit_targets, &mut screen)?;
            if app.should_quit() {
                break;
            }
        }

        let now = Instant::now();
        if app.update_shortcut_hints(now) {
            scheduler.request();
        }
        if app.terminal_focused() && next_attention_frame.is_some_and(|deadline| now >= deadline) {
            scheduler.request();
            next_attention_frame = None;
        }
        if now >= next_maintenance {
            if refresh_app_state(&mut app) {
                scheduler.request();
            }
            next_maintenance = now + MAINTENANCE_INTERVAL;
        }
        if app.should_quit() {
            break;
        }

        if scheduler.should_present(now) {
            let sizes = ui::pane_sizes(screen, &app);
            app.resize(sizes.main, sizes.drawer);
            app.begin_visible_render();
            let cursor_style = app.focused_session().cursor_style();
            let sync = SyncOutputGuard::begin()?;
            let mut cursor_position = None;
            let completed = terminal.draw(|frame| {
                let rendered = ui::render(frame, &app, agent_icons, now);
                hit_targets = rendered.hit_targets;
                cursor_position = rendered.cursor_position;
            })?;
            let cursor = cursor_position.map(|position| (app.focused_session().id(), position));
            if cursor != presented_cursor
                && let Some((_, position)) = cursor
            {
                let cell = completed.buffer[(position.x, position.y)].clone();
                repaint_cursor_cell(terminal, position, &cell)?;
            }
            if applied_cursor_style != Some(cursor_style) {
                execute!(io::stdout(), cursor_style)?;
                applied_cursor_style = Some(cursor_style);
            }
            presented_cursor = cursor;
            drop(sync);
            let presented = Instant::now();
            scheduler.presented(presented);
            next_attention_frame = next_attention_deadline(&app, screen, presented);
            continue;
        }

        let mut wake_at = scheduler
            .deadline(now)
            .map_or(next_maintenance, |deadline| deadline.min(next_maintenance));
        if let Some(deadline) = app.shortcut_hint_deadline() {
            wake_at = wake_at.min(deadline);
        }
        if app.terminal_focused()
            && let Some(deadline) = next_attention_frame
        {
            wake_at = wake_at.min(deadline);
        }
        let timeout = wake_at.saturating_duration_since(Instant::now());
        if let Some(event) = events.recv_timeout(timeout)? {
            handle_event(event, &mut app, &mut scheduler, &hit_targets, &mut screen)?;
        }
    }

    drop(event_reader);
    Ok(())
}

fn next_attention_deadline(app: &App, screen: Rect, presented: Instant) -> Option<Instant> {
    (app.terminal_focused() && ui::attention_is_visible(app, screen))
        .then_some(presented + ATTENTION_FRAME_INTERVAL)
}

fn handle_event(
    event: AppEvent,
    app: &mut App,
    scheduler: &mut PresentationScheduler,
    hit_targets: &[ui::HitTarget],
    screen: &mut Rect,
) -> io::Result<()> {
    match event {
        AppEvent::Terminal(result) => match result? {
            Event::Key(key) => match app.handle_shortcut_key(key, Instant::now()) {
                ShortcutAction::Forward => {
                    let session = app.focused_session_mut();
                    let application_cursor = session.application_cursor();
                    if let Some(bytes) = input::encode_key(key, application_cursor) {
                        let _ = session.write(bytes);
                    }
                }
                ShortcutAction::Consumed => {}
                ShortcutAction::Redraw => scheduler.request(),
                ShortcutAction::NewSession => {
                    let sizes = ui::pane_sizes(*screen, app);
                    let size = if app.drawer_is_visible() {
                        sizes.drawer
                    } else {
                        sizes.main
                    };
                    app.add_session(size)?;
                    scheduler.request();
                }
                ShortcutAction::NewTab => {
                    let sizes = ui::pane_sizes(*screen, app);
                    app.add_tab(sizes.main)?;
                    scheduler.request();
                }
            },
            Event::Paste(text) => {
                let session = app.focused_session_mut();
                let bytes = input::encode_paste(&text, session.bracketed_paste());
                let _ = session.write(bytes);
            }
            Event::Mouse(mouse) => {
                let sizes = ui::pane_sizes(*screen, app);
                app.handle_mouse(mouse, hit_targets, sizes.main, sizes.drawer, screen.width)?;
                scheduler.request();
            }
            Event::Resize(columns, rows) => {
                *screen = Rect::new(0, 0, columns, rows);
                scheduler.request();
            }
            Event::FocusGained => {
                if app.set_terminal_focused(true, Instant::now()) {
                    scheduler.request();
                }
            }
            Event::FocusLost => {
                let changed = app.set_terminal_focused(false, Instant::now());
                if changed || app.clear_shortcut_hints() {
                    scheduler.request();
                }
            }
        },
        AppEvent::PtyDirty(session) => {
            if app.is_visible_session(session) {
                scheduler.request();
            }
        }
        AppEvent::AttentionRequested(session) => {
            if app.handle_attention_requested(session, Instant::now()) {
                scheduler.request();
            }
        }
        AppEvent::ProcessChanged => {
            if refresh_app_state(app) {
                scheduler.request();
            }
        }
    }
    Ok(())
}

fn refresh_app_state(app: &mut App) -> bool {
    let mut changed = app.remove_exited_sessions();
    if !app.should_quit() {
        changed |= app.refresh_process_icons();
    }
    changed
}

#[cfg(unix)]
fn enable_mouse_capture() -> io::Result<()> {
    execute!(io::stdout(), Print(ENABLE_MOUSE_CAPTURE))
}

#[cfg(windows)]
fn enable_mouse_capture() -> io::Result<()> {
    execute!(io::stdout(), EnableMouseCapture)
}

#[cfg(unix)]
fn disable_mouse_capture() -> io::Result<()> {
    execute!(io::stdout(), Print(DISABLE_MOUSE_CAPTURE))
}

#[cfg(windows)]
fn disable_mouse_capture() -> io::Result<()> {
    execute!(io::stdout(), DisableMouseCapture)
}

fn enable_terminal_features() -> io::Result<()> {
    enable_mouse_capture()?;
    execute!(io::stdout(), EnableFocusChange)?;
    execute!(io::stdout(), EnableBracketedPaste)?;
    execute!(
        io::stdout(),
        PushKeyboardEnhancementFlags(
            KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
                | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
        )
    )
}

fn disable_terminal_features() -> io::Result<()> {
    let keyboard_result = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    let focus_result = execute!(io::stdout(), DisableFocusChange);
    let paste_result = execute!(io::stdout(), DisableBracketedPaste);
    let cursor_result = execute!(io::stdout(), SetCursorStyle::DefaultUserShape);
    let mouse_result = disable_mouse_capture();
    keyboard_result
        .and(focus_result)
        .and(paste_result)
        .and(cursor_result)
        .and(mouse_result)
}

fn install_panic_hook() {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = execute!(io::stdout(), EndSynchronizedUpdate);
        let _ = disable_terminal_features();
        ratatui::restore();
        original_hook(panic_info);
    }));
}

#[cfg(unix)]
fn termination_flag() -> io::Result<Arc<AtomicBool>> {
    use signal_hook::{consts::signal::*, flag};

    let shutdown = Arc::new(AtomicBool::new(false));
    flag::register(SIGINT, Arc::clone(&shutdown))?;
    flag::register(SIGTERM, Arc::clone(&shutdown))?;
    flag::register(SIGHUP, Arc::clone(&shutdown))?;
    flag::register(SIGQUIT, Arc::clone(&shutdown))?;
    Ok(shutdown)
}

#[cfg(not(unix))]
fn termination_flag() -> io::Result<Arc<AtomicBool>> {
    Ok(Arc::new(AtomicBool::new(false)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_repaint_restores_target_cell_after_backend_diverges() {
        use ratatui::backend::TestBackend;

        let backend = TestBackend::new(4, 2);
        let mut terminal = Terminal::new(backend).expect("create terminal");
        let position = Position::new(1, 0);
        let mut stale = Cell::default();
        stale.set_symbol("🦀");
        terminal
            .backend_mut()
            .draw(std::iter::once((position.x, position.y, &stale)))
            .expect("inject stale cursor cell");
        terminal.backend_mut().flush().expect("flush stale cell");
        assert_eq!(terminal.backend().buffer()[(1, 0)].symbol(), "🦀");

        repaint_cursor_cell(&mut terminal, position, &Cell::EMPTY)
            .expect("repaint focused cursor cell");

        assert_eq!(terminal.backend().buffer()[(1, 0)].symbol(), " ");
        assert_eq!(terminal.backend().cursor_position(), position);
    }
    #[cfg(unix)]
    #[test]
    fn mouse_capture_requests_drag_motion_without_idle_motion() {
        assert_eq!(ENABLE_MOUSE_CAPTURE, "\x1b[?1006h\x1b[?1000h\x1b[?1002h");
        assert_eq!(
            DISABLE_MOUSE_CAPTURE,
            "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l"
        );
    }

    #[test]
    fn option_n_creates_a_shell_in_the_active_tab() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let mut app = App::new(
            session::ViewportSize::new(29, 95),
            EventSender::disconnected(),
        )
        .expect("spawn initial shell");
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
        let mut screen = Rect::new(0, 0, 100, 30);

        handle_event(
            AppEvent::Terminal(Ok(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('n'),
                KeyModifiers::ALT,
                KeyEventKind::Press,
            )))),
            &mut app,
            &mut scheduler,
            &[],
            &mut screen,
        )
        .expect("handle Option-n");

        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active_tab().sessions.len(), 2);
    }

    #[test]
    fn option_shift_n_creates_and_selects_a_tab() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let mut app = App::new(
            session::ViewportSize::new(29, 95),
            EventSender::disconnected(),
        )
        .expect("spawn initial shell");
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
        let mut screen = Rect::new(0, 0, 100, 30);

        handle_event(
            AppEvent::Terminal(Ok(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('N'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                KeyEventKind::Press,
            )))),
            &mut app,
            &mut scheduler,
            &[],
            &mut screen,
        )
        .expect("handle Option-Shift-n");

        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
        assert_eq!(app.active_tab().sessions.len(), 1);
    }
    #[test]
    fn attention_frames_run_only_while_visible_and_focused() {
        let mut app = App::new(
            session::ViewportSize::new(29, 95),
            EventSender::disconnected(),
        )
        .expect("spawn initial shell");
        let now = Instant::now();
        let screen = Rect::new(0, 0, 100, 30);
        app.active_tab().sessions[0].mark_attention(now);

        assert_eq!(
            next_attention_deadline(&app, screen, now),
            Some(now + ATTENTION_FRAME_INTERVAL)
        );
        app.set_terminal_focused(false, now);
        assert_eq!(next_attention_deadline(&app, screen, now), None);
        app.active_tab().sessions[0].clear_attention();
        app.set_terminal_focused(true, now);
        assert_eq!(next_attention_deadline(&app, screen, now), None);
    }
}
