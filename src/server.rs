use std::{
    io::{self, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use interprocess::local_socket::{Stream, prelude::*};
use ratatui::{
    Terminal, TerminalOptions, Viewport,
    backend::{Backend, CrosstermBackend},
    buffer::Cell,
    crossterm::{
        cursor::SetCursorStyle,
        event::Event,
        execute,
        terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
    },
    layout::{Position, Rect},
};

use crate::{
    agent_icons::AgentIcons,
    app::{App, ShortcutAction},
    config::Config,
    input, ipc,
    keys::ClientKeys,
    protocol::{
        CONTRACT_VERSION, ClientCapabilities, ClientMessage, ClientViewport, ServerMessage,
        read_message, write_message,
    },
    runtime::{AppEvent, EventQueue, EventSender, FRAME_INTERVAL, PresentationScheduler},
    session::SessionId,
    ui,
};

const MAINTENANCE_INTERVAL: Duration = Duration::from_millis(250);
const ATTENTION_FRAME_INTERVAL: Duration = Duration::from_millis(33);
const OUTPUT_QUEUE_CAPACITY: usize = 256;

/// Until a client attaches there is no terminal to size against, so shells start at the classic
/// default and are resized on the first attach.
const DETACHED_SCREEN: Rect = Rect {
    x: 0,
    y: 0,
    width: 80,
    height: 24,
};

/// Accumulates rendered bytes and hands each flush to the client as one frame. Everything the
/// render path emits travels through a single writer, so synchronized-update and cursor-style
/// escapes keep their order relative to the drawing between them.
struct FrameWriter {
    buffer: Vec<u8>,
    output: SyncSender<ServerMessage>,
}

impl Write for FrameWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.buffer.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }
        let payload = std::mem::take(&mut self.buffer);
        match self.output.try_send(ServerMessage::Output(payload)) {
            Ok(()) => Ok(()),
            // A queue this deep means the client stopped reading. Dropping it beats blocking the
            // loop that keeps every other session alive.
            Err(TrySendError::Full(_)) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "client is not reading rendered output",
            )),
            Err(TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "client output stream stopped",
            )),
        }
    }
}

struct AttachedClient {
    terminal: Terminal<CrosstermBackend<FrameWriter>>,
    /// Kept alongside the backend's own copy because ratatui's accessor for a backend's writer is
    /// still unstable.
    output: SyncSender<ServerMessage>,
    agent_icons: AgentIcons,
    screen: Rect,
    hit_targets: Vec<ui::HitTarget>,
    applied_cursor_style: Option<SetCursorStyle>,
    presented_cursor: Option<(SessionId, Position)>,
}

impl AttachedClient {
    fn new(
        viewport: ClientViewport,
        capabilities: ClientCapabilities,
        output: SyncSender<ServerMessage>,
    ) -> io::Result<Self> {
        let screen = Rect::new(0, 0, viewport.columns, viewport.rows);
        Ok(Self {
            terminal: surface(screen, output.clone())?,
            output,
            agent_icons: AgentIcons::for_client(capabilities),
            screen,
            hit_targets: Vec::new(),
            applied_cursor_style: None,
            presented_cursor: None,
        })
    }

    /// Moves to the size the client now reports.
    ///
    /// The surface is rebuilt rather than resized in place, because `Terminal::resize` clears the
    /// new viewport, and to work out how, it asks the backend how big the *real* terminal is. A
    /// server has no terminal of its own to answer with: attached, the question happens to reach the
    /// client's terminal through the controlling tty and quietly succeeds, but a server started in
    /// the background writes to `/dev/null`, and once the terminal it was started from is gone there
    /// is nothing left to ask. The call then fails, and the error takes the server, and every shell
    /// it is holding, down with it.
    ///
    /// Rebuilding asks nothing. A fresh surface starts with empty buffers, so the next frame
    /// repaints the whole screen, which is what a resize needs regardless.
    fn resize(&mut self, screen: Rect) -> io::Result<()> {
        self.terminal = surface(screen, self.output.clone())?;
        self.screen = screen;
        // The rebuilt surface has drawn nothing, so it is holding no cursor either.
        self.presented_cursor = None;
        Ok(())
    }
}

/// A render surface fixed to the size the client reported. Nothing on the drawing path may ask the
/// backend about a terminal the server does not have, and a fixed viewport is what keeps `draw` from
/// asking.
fn surface(
    screen: Rect,
    output: SyncSender<ServerMessage>,
) -> io::Result<Terminal<CrosstermBackend<FrameWriter>>> {
    let writer = FrameWriter {
        buffer: Vec::new(),
        output,
    };
    Terminal::with_options(
        CrosstermBackend::new(writer),
        TerminalOptions {
            viewport: Viewport::Fixed(screen),
        },
    )
}

pub(crate) fn run(
    session: &str,
    socket_directory: Option<&PathBuf>,
    config_path: Option<&PathBuf>,
) -> io::Result<()> {
    let (config, _) = Config::load(config_path)?;
    let client_keys = config.bindings.client_keys();
    ipc::remove_stale_socket(session, socket_directory);
    let listener = ipc::bind(session, socket_directory).map_err(|error| {
        if error.kind() == io::ErrorKind::AddrInUse {
            io::Error::new(
                io::ErrorKind::AddrInUse,
                format!("a server is already running for session '{session}'"),
            )
        } else {
            error
        }
    })?;

    let shutdown = termination_flag()?;
    let (mut events, event_sender) = EventQueue::new();
    let accept_shutdown = Arc::clone(&shutdown);
    let accept_events = event_sender.clone();
    let accept_keys = client_keys.clone();
    thread::Builder::new()
        .name("shunt-accept".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                // Each connection gets its own thread: an attached client parks in its read loop,
                // and the listener still has to answer `kill-server` and the next attach.
                let events = accept_events.clone();
                let shutdown = Arc::clone(&accept_shutdown);
                let keys = accept_keys.clone();
                if thread::Builder::new()
                    .name("shunt-connection".into())
                    .spawn(move || serve_connection(stream, events, &shutdown, keys))
                    .is_err()
                {
                    continue;
                }
                if accept_shutdown.load(Ordering::Relaxed) {
                    break;
                }
            }
        })?;

    let result = serve(&mut events, event_sender, &shutdown, config);
    // The listener lives on in the accept thread until the process goes, so the file it bound has
    // to be cleaned up here rather than by dropping it.
    ipc::release_socket(session, socket_directory);
    result
}

/// Reads the opening message, then either turns the connection into the attached client or performs
/// the one-shot request it carried.
fn serve_connection(
    stream: Stream,
    events: EventSender,
    shutdown: &Arc<AtomicBool>,
    client_keys: ClientKeys,
) {
    let mut reader = stream;
    let opening = match read_message::<ClientMessage>(&mut reader) {
        Ok(message) => message,
        Err(_) => return,
    };

    match opening {
        ClientMessage::Attach {
            contract,
            viewport,
            capabilities,
        } => {
            if contract != CONTRACT_VERSION {
                let _ = write_message(
                    &mut reader,
                    &ServerMessage::Rejected(format!(
                        "client speaks contract {contract}, this server speaks {CONTRACT_VERSION}"
                    )),
                );
                return;
            }
            attach(reader, events, viewport, capabilities, client_keys);
        }
        ClientMessage::Shutdown => {
            shutdown.store(true, Ordering::Relaxed);
            let _ = write_message(&mut reader, &ServerMessage::ServerExiting);
        }
        ClientMessage::Input(_) | ClientMessage::PrefixKey(_) | ClientMessage::Detach => {}
    }
}

fn attach(
    stream: Stream,
    events: EventSender,
    viewport: ClientViewport,
    capabilities: ClientCapabilities,
    client_keys: ClientKeys,
) {
    // `&Stream` is both `Read` and `Write`, which the crate recommends over `split` because a
    // dropped half does not shut the connection down.
    let stream = Arc::new(stream);
    let (output, pending) = mpsc::sync_channel::<ServerMessage>(OUTPUT_QUEUE_CAPACITY);

    if write_message(
        &mut &*stream,
        &ServerMessage::Attached {
            server_version: env!("CARGO_PKG_VERSION").to_owned(),
            keys: client_keys,
        },
    )
    .is_err()
    {
        return;
    }

    let writer_events = events.clone();
    let writer_stream = Arc::clone(&stream);
    if thread::Builder::new()
        .name("shunt-client-writer".into())
        .spawn(move || {
            while let Ok(message) = pending.recv() {
                let closing = matches!(
                    message,
                    ServerMessage::Detached | ServerMessage::ServerExiting
                );
                if write_message(&mut &*writer_stream, &message).is_err() || closing {
                    break;
                }
            }
            writer_events.client_detached();
        })
        .is_err()
    {
        return;
    }

    if !events.client_attached(viewport, capabilities, output) {
        return;
    }

    loop {
        match read_message::<ClientMessage>(&mut &*stream) {
            Ok(ClientMessage::Input(event)) => {
                if !events.input(event) {
                    break;
                }
            }
            Ok(ClientMessage::PrefixKey(key)) => {
                if !events.prefix_key(key) {
                    break;
                }
            }
            // Attach and Shutdown only mean something as an opening message.
            Ok(ClientMessage::Attach { .. } | ClientMessage::Shutdown) => continue,
            Ok(ClientMessage::Detach) | Err(_) => break,
        }
    }
    events.client_detached();
}

fn serve(
    events: &mut EventQueue,
    event_sender: EventSender,
    shutdown: &AtomicBool,
    config: Config,
) -> io::Result<()> {
    let mut app = App::with_config(ui::viewport_size(DETACHED_SCREEN), event_sender, config)?;
    let mut client: Option<AttachedClient> = None;
    let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
    let mut next_maintenance = Instant::now();
    let mut next_attention_frame = None;

    while !app.should_quit() && !shutdown.load(Ordering::Relaxed) {
        while let Some(event) = events.try_recv()? {
            handle_event(event, &mut app, &mut client, &mut scheduler)?;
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
        if app.should_quit() || shutdown.load(Ordering::Relaxed) {
            break;
        }

        // Rendering only happens for a client. Detached, the shells keep running and the sessions
        // keep their sizes until somebody attaches to look at them.
        if let Some(attached) = client.as_mut()
            && scheduler.should_present(now)
        {
            if let Err(error) = present(&mut app, attached, now) {
                if is_client_gone(&error) {
                    client = None;
                    scheduler.request();
                    continue;
                }
                return Err(error);
            }
            let presented = Instant::now();
            scheduler.presented(presented);
            next_attention_frame = next_attention_deadline(&app, attached.screen, presented);
            continue;
        }

        let mut wake_at = scheduler
            .deadline(now)
            .filter(|_| client.is_some())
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
            handle_event(event, &mut app, &mut client, &mut scheduler)?;
        }
    }

    if let Some(attached) = client.as_ref() {
        let _ = attached.output.try_send(ServerMessage::ServerExiting);
    }
    Ok(())
}

fn is_client_gone(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
    )
}

fn present(app: &mut App, client: &mut AttachedClient, now: Instant) -> io::Result<()> {
    // A client can report a viewport with no area at all, which some terminals do while starting
    // up. There is nothing to draw into, and drawing anyway would index an empty buffer.
    if client.screen.is_empty() {
        return Ok(());
    }
    let sizes = ui::pane_sizes(client.screen, app);
    app.resize(sizes.main, sizes.drawer);
    app.begin_visible_render();
    let cursor_style = app.focused_session().cursor_style();

    execute!(client.terminal.backend_mut(), BeginSynchronizedUpdate)?;
    let mut cursor_position = None;
    let agent_icons = &client.agent_icons;
    let hit_targets = &mut client.hit_targets;
    let completed = client.terminal.draw(|frame| {
        let rendered = ui::render(frame, app, agent_icons, now);
        *hit_targets = rendered.hit_targets;
        cursor_position = rendered.cursor_position;
    })?;

    let cursor = cursor_position.map(|position| (app.focused_session().id(), position));
    if cursor != client.presented_cursor
        && let Some((_, position)) = cursor
        && completed.buffer.area.contains(position)
    {
        let cell = completed.buffer[(position.x, position.y)].clone();
        repaint_cursor_cell(&mut client.terminal, position, &cell)?;
    }
    if client.applied_cursor_style != Some(cursor_style) {
        execute!(client.terminal.backend_mut(), cursor_style)?;
        client.applied_cursor_style = Some(cursor_style);
    }
    client.presented_cursor = cursor;
    execute!(client.terminal.backend_mut(), EndSynchronizedUpdate)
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

fn handle_event(
    event: AppEvent,
    app: &mut App,
    client: &mut Option<AttachedClient>,
    scheduler: &mut PresentationScheduler,
) -> io::Result<()> {
    match event {
        AppEvent::ClientAttached {
            viewport,
            capabilities,
            output,
        } => {
            // One client at a time: the newcomer takes over and the previous one is told to stop.
            if let Some(previous) = client.take() {
                let _ = previous.output.try_send(ServerMessage::Detached);
            }
            *client = Some(AttachedClient::new(viewport, capabilities, output)?);
            app.set_terminal_focused(true, Instant::now());
            scheduler.request();
        }
        AppEvent::ClientDetached => {
            *client = None;
        }
        AppEvent::Input(event) => {
            let Some(attached) = client.as_mut() else {
                return Ok(());
            };
            handle_input(event, app, attached, scheduler)?;
        }
        AppEvent::PrefixKey(key) => {
            if let Some(attached) = client.as_mut() {
                let action = app.handle_prefix_key(key);
                apply_shortcut(action, app, attached, scheduler)?;
            }
        }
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

/// Applies whatever a binding resolved to. Both direct keys and prefix commands come through here,
/// so a command behaves the same however it was reached.
fn apply_shortcut(
    action: ShortcutAction,
    app: &mut App,
    client: &AttachedClient,
    scheduler: &mut PresentationScheduler,
) -> io::Result<()> {
    match action {
        // Only the direct key path can forward to a shell, and it does so before calling this.
        ShortcutAction::Forward | ShortcutAction::Consumed => {}
        ShortcutAction::Redraw => scheduler.request(),
        ShortcutAction::NewSession => {
            let sizes = ui::pane_sizes(client.screen, app);
            let size = if app.drawer_is_visible() {
                sizes.drawer
            } else {
                sizes.main
            };
            app.add_session(size)?;
            scheduler.request();
        }
        ShortcutAction::NewTab => {
            let sizes = ui::pane_sizes(client.screen, app);
            app.add_tab(sizes.main)?;
            scheduler.request();
        }
    }
    Ok(())
}

fn handle_input(
    event: Event,
    app: &mut App,
    client: &mut AttachedClient,
    scheduler: &mut PresentationScheduler,
) -> io::Result<()> {
    match event {
        Event::Key(key) => {
            let action = app.handle_shortcut_key(key, Instant::now());
            if action == ShortcutAction::Forward {
                let session = app.focused_session_mut();
                let application_cursor = session.application_cursor();
                if let Some(bytes) = input::encode_key(key, application_cursor) {
                    let _ = session.write(bytes);
                }
            } else {
                apply_shortcut(action, app, client, scheduler)?;
            }
        }
        Event::Paste(text) => {
            let session = app.focused_session_mut();
            let bytes = input::encode_paste(&text, session.bracketed_paste());
            let _ = session.write(bytes);
        }
        Event::Mouse(mouse) => {
            let sizes = ui::pane_sizes(client.screen, app);
            app.handle_mouse(
                mouse,
                &client.hit_targets,
                sizes.main,
                sizes.drawer,
                client.screen.width,
            )?;
            scheduler.request();
        }
        Event::Resize(columns, rows) => {
            client.resize(Rect::new(0, 0, columns, rows))?;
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
    }
    Ok(())
}

fn next_attention_deadline(app: &App, screen: Rect, presented: Instant) -> Option<Instant> {
    (app.terminal_focused() && ui::attention_is_visible(app, screen))
        .then_some(presented + ATTENTION_FRAME_INTERVAL)
}

fn refresh_app_state(app: &mut App) -> bool {
    let mut changed = app.remove_exited_sessions();
    if !app.should_quit() {
        changed |= app.refresh_process_icons();
    }
    changed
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
    use crate::session::ViewportSize;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    fn test_client() -> (AttachedClient, mpsc::Receiver<ServerMessage>) {
        let (output, pending) = mpsc::sync_channel(OUTPUT_QUEUE_CAPACITY);
        let client = AttachedClient::new(
            ClientViewport {
                columns: 100,
                rows: 30,
            },
            ClientCapabilities {
                kitty_graphics: false,
                font_width: 0,
                font_height: 0,
            },
            output,
        )
        .expect("build attached client");
        (client, pending)
    }

    #[test]
    fn rendered_output_reaches_the_client_as_frames() {
        let (mut client, pending) = test_client();
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn initial shell");

        present(&mut app, &mut client, Instant::now()).expect("render a frame");

        let frames: Vec<_> = pending.try_iter().collect();
        assert!(!frames.is_empty(), "a render must produce output");
        assert!(
            frames.iter().all(
                |message| matches!(message, ServerMessage::Output(bytes) if !bytes.is_empty())
            )
        );
    }

    // A terminal that reports no area at all must not be able to take the server, and every shell
    // running under it, down with a panic.
    #[test]
    fn an_empty_viewport_renders_nothing_instead_of_panicking() {
        let (output, pending) = mpsc::sync_channel(OUTPUT_QUEUE_CAPACITY);
        let mut client = AttachedClient::new(
            ClientViewport {
                columns: 0,
                rows: 0,
            },
            ClientCapabilities {
                kitty_graphics: false,
                font_width: 0,
                font_height: 0,
            },
            output,
        )
        .expect("build attached client");
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn initial shell");

        present(&mut app, &mut client, Instant::now()).expect("render an empty viewport");

        assert!(pending.try_iter().next().is_none());
    }

    #[test]
    fn a_client_that_stops_reading_is_reported_as_gone() {
        let (output, pending) = mpsc::sync_channel(1);
        let mut writer = FrameWriter {
            buffer: Vec::new(),
            output,
        };
        drop(pending);

        writer.write_all(b"frame").expect("buffer the frame");
        let error = writer.flush().expect_err("a dropped client must fail");

        assert!(is_client_gone(&error));
    }

    #[test]
    fn input_is_ignored_while_no_client_is_attached() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn initial shell");
        let mut client = None;
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);

        handle_event(
            AppEvent::Input(Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('N'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                KeyEventKind::Press,
            ))),
            &mut app,
            &mut client,
            &mut scheduler,
        )
        .expect("handle input with no client");

        assert_eq!(app.tabs.len(), 1);
    }

    #[test]
    fn attaching_displaces_the_previous_client() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn initial shell");
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
        let (first, first_pending) = test_client();
        let mut client = Some(first);
        let (output, _second_pending) = mpsc::sync_channel(OUTPUT_QUEUE_CAPACITY);

        handle_event(
            AppEvent::ClientAttached {
                viewport: ClientViewport {
                    columns: 100,
                    rows: 30,
                },
                capabilities: ClientCapabilities {
                    kitty_graphics: false,
                    font_width: 0,
                    font_height: 0,
                },
                output,
            },
            &mut app,
            &mut client,
            &mut scheduler,
        )
        .expect("attach a second client");

        assert!(client.is_some());
        assert!(
            first_pending
                .try_iter()
                .any(|message| matches!(message, ServerMessage::Detached)),
            "the displaced client must be told to stop"
        );
    }

    #[test]
    fn a_resize_event_resizes_the_render_surface() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn initial shell");
        let (mut client, pending) = test_client();
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);

        // Growing and shrinking took different paths through the surface, so both are exercised.
        for size in [(120, 40), (60, 20)] {
            handle_input(
                Event::Resize(size.0, size.1),
                &mut app,
                &mut client,
                &mut scheduler,
            )
            .expect("handle resize");

            let expected = Rect::new(0, 0, size.0, size.1);
            assert_eq!(client.screen, expected);
            // `terminal.size()` would ask the backend, which has no terminal behind it; the viewport
            // is what the next frame actually renders into.
            assert_eq!(client.terminal.get_frame().area(), expected);

            // The surface still works afterwards, and repaints rather than diffing against a screen
            // of the old size.
            present(&mut app, &mut client, Instant::now()).expect("render after the resize");
            assert!(
                pending.try_iter().any(
                    |message| matches!(message, ServerMessage::Output(bytes) if !bytes.is_empty())
                ),
                "a resized surface must still produce frames"
            );
        }
    }

    #[test]
    fn shortcuts_are_interpreted_by_the_server() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn initial shell");
        let (mut client, _pending) = test_client();
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);

        handle_input(
            Event::Key(KeyEvent::new_with_kind(
                KeyCode::Char('N'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                KeyEventKind::Press,
            )),
            &mut app,
            &mut client,
            &mut scheduler,
        )
        .expect("handle Option-Shift-n");

        assert_eq!(app.tabs.len(), 2);
        assert_eq!(app.active_tab, 1);
    }

    /// Exercises the real socket: bind, attach, receive rendered frames, then shut down from a
    /// second connection while the first is still attached.
    #[test]
    fn a_client_attaches_over_the_socket_and_is_rendered_to() {
        let directory = std::env::temp_dir().join(format!("shunt-attach-{}", std::process::id()));
        let session = "smoke";
        let serve_directory = directory.clone();
        let server = thread::spawn(move || run(session, Some(&serve_directory), None));

        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            if let Ok(stream) = ipc::connect(session, Some(&directory)) {
                break stream;
            }
            assert!(Instant::now() < deadline, "server never bound its socket");
            thread::sleep(Duration::from_millis(10));
        };

        write_message(
            &mut &stream,
            &ClientMessage::Attach {
                contract: CONTRACT_VERSION,
                viewport: ClientViewport {
                    columns: 100,
                    rows: 30,
                },
                capabilities: ClientCapabilities {
                    kitty_graphics: false,
                    font_width: 0,
                    font_height: 0,
                },
            },
        )
        .expect("send attach");

        assert!(matches!(
            read_message::<ServerMessage>(&mut &stream).expect("read acknowledgement"),
            ServerMessage::Attached { .. }
        ));
        assert!(matches!(
            read_message::<ServerMessage>(&mut &stream).expect("read first frame"),
            ServerMessage::Output(bytes) if !bytes.is_empty()
        ));

        // The listener must still answer while a client is attached.
        let control = ipc::connect(session, Some(&directory)).expect("second connection");
        write_message(&mut &control, &ClientMessage::Shutdown).expect("request shutdown");
        assert!(matches!(
            read_message::<ServerMessage>(&mut &control).expect("read shutdown reply"),
            ServerMessage::ServerExiting
        ));

        server
            .join()
            .expect("server thread")
            .expect("server ran cleanly");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_contract_mismatch_names_both_versions_and_does_not_attach() {
        let directory = std::env::temp_dir().join(format!("shunt-contract-{}", std::process::id()));
        let session = "mismatch";
        let serve_directory = directory.clone();
        let server = thread::spawn(move || run(session, Some(&serve_directory), None));

        let deadline = Instant::now() + Duration::from_secs(10);
        let stream = loop {
            if let Ok(stream) = ipc::connect(session, Some(&directory)) {
                break stream;
            }
            assert!(Instant::now() < deadline, "server never bound its socket");
            thread::sleep(Duration::from_millis(10));
        };

        write_message(
            &mut &stream,
            &ClientMessage::Attach {
                contract: CONTRACT_VERSION + 1,
                viewport: ClientViewport {
                    columns: 100,
                    rows: 30,
                },
                capabilities: ClientCapabilities {
                    kitty_graphics: false,
                    font_width: 0,
                    font_height: 0,
                },
            },
        )
        .expect("send attach");

        let reply = read_message::<ServerMessage>(&mut &stream).expect("read rejection");
        let ServerMessage::Rejected(reason) = reply else {
            panic!("expected a rejection, got {reply:?}");
        };
        assert!(reason.contains(&(CONTRACT_VERSION + 1).to_string()));
        assert!(reason.contains(&CONTRACT_VERSION.to_string()));

        let control = ipc::connect(session, Some(&directory)).expect("second connection");
        write_message(&mut &control, &ClientMessage::Shutdown).expect("request shutdown");
        let _ = read_message::<ServerMessage>(&mut &control);
        server
            .join()
            .expect("server thread")
            .expect("server ran cleanly");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
