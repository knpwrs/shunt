use std::{
    io::{self, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use interprocess::local_socket::Stream;
#[cfg(windows)]
use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
#[cfg(unix)]
use ratatui::crossterm::style::Print;
use ratatui::crossterm::{
    cursor::SetCursorStyle,
    event::{
        self, DisableBracketedPaste, DisableFocusChange, EnableBracketedPaste, EnableFocusChange,
        Event, KeyCode, KeyEventKind, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{
        self, EnableLineWrap, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    },
};

use crate::{
    agent_icons,
    config::Config,
    ipc,
    keys::ClientKeys,
    protocol::{
        CONTRACT_VERSION, ClientMessage, ClientViewport, ServerMessage, read_message, write_message,
    },
};

const SERVER_START_TIMEOUT: Duration = Duration::from_secs(10);
const SERVER_POLL_INTERVAL: Duration = Duration::from_millis(20);
const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(100);

#[cfg(unix)]
const ENABLE_MOUSE_CAPTURE: &str = "\x1b[?1006h\x1b[?1000h\x1b[?1002h";
#[cfg(unix)]
const DISABLE_MOUSE_CAPTURE: &str = "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l";

/// What the client does with one terminal event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Dispatch {
    /// Hand the event to the server.
    Forward,
    /// Send the prefix itself through to the shell, for `Ctrl-G Ctrl-G`.
    SendPrefix,
    /// Hand the key to the server's prefix table.
    SendPrefixKey,
    /// Leave the session with its shells running.
    Detach,
    /// Consume the event without telling anybody.
    Swallow,
}

/// Resolves one event against the prefix, returning what to do and whether a prefix is still
/// pending afterwards. Only the commands that have to survive an unresponsive server are decided
/// here; every other prefix key goes to the server, which owns the rest of the table.
fn classify(event: &Event, pending: bool, keys: &ClientKeys) -> (Dispatch, bool) {
    let Event::Key(key) = event else {
        return (Dispatch::Forward, pending);
    };
    let pressed = matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat);

    if pending {
        if !pressed {
            // Hold the prefix across the release of the key that opened it.
            return (Dispatch::Swallow, true);
        }
        // Holding a modifier after the prefix must not spend it: the enhancement flags report
        // modifier keys as events of their own.
        if matches!(key.code, KeyCode::Modifier(_)) {
            return (Dispatch::Swallow, true);
        }
        if keys.is_prefix(key) {
            return (Dispatch::SendPrefix, false);
        }
        if keys.is_detach(key) {
            return (Dispatch::Detach, false);
        }
        return (Dispatch::SendPrefixKey, false);
    }

    if pressed && keys.is_prefix(key) {
        return (Dispatch::Swallow, true);
    }
    (Dispatch::Forward, false)
}

pub(crate) fn attach(
    session: &str,
    socket_directory: Option<&PathBuf>,
    config_path: Option<&PathBuf>,
    allow_start: bool,
) -> io::Result<()> {
    // Read the configuration here as well as on the server, purely so a mistake in it is reported
    // on the terminal the user is looking at rather than by a server that exits into a null stdio.
    // This is also where the default file gets written, for the same reason: the client has somewhere
    // to say so.
    if let (_, Some(written)) = Config::load(config_path)? {
        eprintln!(
            "shunt: wrote the default configuration to {}",
            written.display()
        );
    }

    let stream = match ipc::connect(session, socket_directory) {
        Ok(stream) => stream,
        Err(error) if allow_start => {
            let _ = error;
            start_server(session, socket_directory, config_path)?
        }
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("no server is running for session '{session}'"),
            ));
        }
    };

    // Capability detection talks to the terminal directly, so it has to happen before the alternate
    // screen and raw mode are in the way.
    let capabilities = agent_icons::detect_capabilities();
    let (columns, rows) = terminal::size()?;

    let stream = Arc::new(stream);
    write_message(
        &mut &*stream,
        &ClientMessage::Attach {
            contract: CONTRACT_VERSION,
            viewport: ClientViewport { columns, rows },
            capabilities,
        },
    )?;

    let keys = match read_message::<ServerMessage>(&mut &*stream)? {
        ServerMessage::Attached { keys, .. } => keys,
        ServerMessage::Rejected(reason) => {
            return Err(io::Error::other(format!(
                "server refused the connection: {reason}"
            )));
        }
        _ => return Err(io::Error::other("server did not acknowledge the attach")),
    };

    let _guard = TerminalGuard::enter()?;
    let finished = Arc::new(AtomicBool::new(false));
    let pump = spawn_output_pump(Arc::clone(&stream), Arc::clone(&finished))?;
    let result = forward_input(&stream, &finished, &keys);
    let _ = pump.join();
    result
}

/// Copies rendered frames to stdout. This is the whole of the client's drawing: the server decides
/// what the screen looks like.
fn spawn_output_pump(
    stream: Arc<Stream>,
    finished: Arc<AtomicBool>,
) -> io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("shunt-output".into())
        .spawn(move || {
            let mut stdout = io::stdout().lock();
            loop {
                match read_message::<ServerMessage>(&mut &*stream) {
                    Ok(ServerMessage::Output(bytes)) => {
                        if stdout.write_all(&bytes).is_err() || stdout.flush().is_err() {
                            break;
                        }
                    }
                    Ok(ServerMessage::Detached | ServerMessage::ServerExiting) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            finished.store(true, Ordering::Release);
        })
}

fn forward_input(stream: &Stream, finished: &AtomicBool, keys: &ClientKeys) -> io::Result<()> {
    let mut pending = false;
    while !finished.load(Ordering::Acquire) {
        if !event::poll(EVENT_POLL_INTERVAL)? {
            continue;
        }
        let event = event::read()?;
        let (dispatch, next) = classify(&event, pending, keys);
        pending = next;
        let outgoing = match dispatch {
            Dispatch::Swallow => continue,
            Dispatch::Detach => {
                let _ = write_message(&mut &*stream, &ClientMessage::Detach);
                return Ok(());
            }
            Dispatch::SendPrefixKey => match event {
                Event::Key(key) => ClientMessage::PrefixKey(key),
                // `classify` only asks for this on a key event.
                other => ClientMessage::Input(other),
            },
            Dispatch::SendPrefix => ClientMessage::Input(Event::Key(keys.prefix.as_key_event())),
            Dispatch::Forward => ClientMessage::Input(event),
        };
        if write_message(&mut &*stream, &outgoing).is_err() {
            break;
        }
    }
    Ok(())
}

/// Spawns a server for the session and waits for its socket to answer.
fn start_server(
    session: &str,
    socket_directory: Option<&PathBuf>,
    config_path: Option<&PathBuf>,
) -> io::Result<Stream> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new(executable);
    command
        .arg("server")
        .arg("--session")
        .arg(session)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(directory) = socket_directory {
        command.arg("--socket-dir").arg(directory);
    }
    if let Some(path) = config_path {
        command.arg("--config").arg(path);
    }
    detach_from_terminal(&mut command);
    let mut child = command.spawn()?;

    let deadline = Instant::now() + SERVER_START_TIMEOUT;
    loop {
        if let Ok(stream) = ipc::connect(session, socket_directory) {
            return Ok(stream);
        }
        if let Some(status) = child.try_wait()? {
            return Err(io::Error::other(format!(
                "the server for session '{session}' exited during startup with {status}"
            )));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("the server for session '{session}' did not start"),
            ));
        }
        thread::sleep(SERVER_POLL_INTERVAL);
    }
}

/// Puts the server in its own session so it outlives the terminal the client was started from.
#[cfg(unix)]
fn detach_from_terminal(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                // Already a session leader, which is just as good for surviving the terminal.
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EPERM) {
                    return Err(error);
                }
            }
            Ok(())
        });
    }
}

#[cfg(windows)]
fn detach_from_terminal(command: &mut Command) {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}

/// Owns the client terminal's mode changes so that detaching, a server exit, or a panic all put the
/// terminal back the way it was found.
struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        install_panic_hook();
        terminal::enable_raw_mode()?;
        let guard = Self;
        if let Err(error) = enable_terminal_features() {
            drop(guard);
            return Err(error);
        }
        Ok(guard)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        restore_terminal();
    }
}

fn enable_terminal_features() -> io::Result<()> {
    execute!(io::stdout(), EnterAlternateScreen)?;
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

fn restore_terminal() {
    // A frame interrupted mid-flight leaves the terminal inside a synchronized update, so close
    // that before anything else has to be drawn.
    let _ = execute!(io::stdout(), EndSynchronizedUpdate);
    let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
    let _ = execute!(io::stdout(), DisableFocusChange);
    let _ = execute!(io::stdout(), DisableBracketedPaste);
    let _ = execute!(io::stdout(), SetCursorStyle::DefaultUserShape);
    let _ = disable_mouse_capture();
    let _ = execute!(io::stdout(), EnableLineWrap);
    let _ = execute!(io::stdout(), LeaveAlternateScreen);
    let _ = terminal::disable_raw_mode();
    let _ = io::stdout().flush();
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

fn install_panic_hook() {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        restore_terminal();
        original_hook(panic_info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use ratatui::crossterm::event::{KeyEvent, KeyModifiers};

    /// The default table, which is what a client is handed unless the file says otherwise.
    fn keys() -> ClientKeys {
        Config::defaults().bindings.client_keys()
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> Event {
        Event::Key(KeyEvent::new_with_kind(
            code,
            modifiers,
            KeyEventKind::Press,
        ))
    }

    #[test]
    fn the_prefix_alone_sends_nothing_and_waits_for_a_command() {
        let (dispatch, pending) = classify(
            &press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            false,
            &keys(),
        );

        assert_eq!(dispatch, Dispatch::Swallow);
        assert!(pending, "the prefix must stay armed for the next key");
    }

    #[test]
    fn the_prefix_then_d_detaches() {
        let (dispatch, pending) = classify(
            &press(KeyCode::Char('d'), KeyModifiers::NONE),
            true,
            &keys(),
        );

        assert_eq!(dispatch, Dispatch::Detach);
        assert!(!pending);
    }

    #[test]
    fn a_capital_d_detaches_too() {
        let (dispatch, _) = classify(
            &press(KeyCode::Char('D'), KeyModifiers::SHIFT),
            true,
            &keys(),
        );

        assert_eq!(dispatch, Dispatch::Detach);
    }

    #[test]
    fn the_prefix_twice_sends_one_literal_prefix_to_the_shell() {
        let (dispatch, pending) = classify(
            &press(KeyCode::Char('g'), KeyModifiers::CONTROL),
            true,
            &keys(),
        );

        assert_eq!(dispatch, Dispatch::SendPrefix);
        assert!(!pending);
        // Ctrl-G is the seventh letter, so the shell must receive a bare 0x07.
        let key = keys().prefix.as_key_event();
        assert_eq!(crate::input::encode_key(key, false), Some(vec![0x07]));
    }

    // Everything the client does not own itself is the server's to interpret, so that adding a
    // prefix command needs no change here.
    #[test]
    fn an_unowned_prefix_command_goes_to_the_server() {
        for code in [KeyCode::Char(','), KeyCode::Char('q'), KeyCode::F(1)] {
            let (dispatch, pending) = classify(&press(code, KeyModifiers::NONE), true, &keys());
            assert_eq!(dispatch, Dispatch::SendPrefixKey, "{code:?}");
            assert!(!pending);
        }
    }

    // Reaching for Option after the prefix must not spend the prefix on the modifier itself.
    #[test]
    fn a_modifier_press_does_not_spend_the_prefix() {
        let event = press(
            KeyCode::Modifier(ratatui::crossterm::event::ModifierKeyCode::LeftAlt),
            KeyModifiers::ALT,
        );

        let (dispatch, pending) = classify(&event, true, &keys());

        assert_eq!(dispatch, Dispatch::Swallow);
        assert!(pending, "the prefix must still be armed");
    }

    #[test]
    fn an_unprefixed_key_goes_straight_through() {
        for event in [
            press(KeyCode::Char('d'), KeyModifiers::NONE),
            press(KeyCode::Char('g'), KeyModifiers::ALT),
            press(KeyCode::Char('h'), KeyModifiers::CONTROL),
        ] {
            let (dispatch, pending) = classify(&event, false, &keys());
            assert_eq!(dispatch, Dispatch::Forward, "{event:?}");
            assert!(!pending);
        }
    }

    // The release of the key that opened the prefix must not cancel it, and must not reach the
    // shell either.
    #[test]
    fn a_release_keeps_the_prefix_armed() {
        let release = Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('g'),
            KeyModifiers::CONTROL,
            KeyEventKind::Release,
        ));

        let (dispatch, pending) = classify(&release, true, &keys());

        assert_eq!(dispatch, Dispatch::Swallow);
        assert!(pending);
    }

    // Terminals that ignore the keyboard enhancement flags report Ctrl-G as the raw C0 byte.
    #[test]
    fn the_control_byte_spelling_of_the_prefix_is_recognised() {
        let (dispatch, pending) = classify(
            &press(KeyCode::Char('\u{7}'), KeyModifiers::NONE),
            false,
            &keys(),
        );

        assert_eq!(dispatch, Dispatch::Swallow);
        assert!(pending);
    }

    // Mouse, resize, and focus must not be eaten while the prefix waits for its command.
    #[test]
    fn a_pending_prefix_does_not_swallow_other_events() {
        let (dispatch, pending) = classify(&Event::Resize(100, 30), true, &keys());

        assert_eq!(dispatch, Dispatch::Forward);
        assert!(pending);
    }

    #[test]
    fn mouse_capture_requests_drag_motion_without_idle_motion() {
        #[cfg(unix)]
        {
            assert_eq!(ENABLE_MOUSE_CAPTURE, "\x1b[?1006h\x1b[?1000h\x1b[?1002h");
            assert_eq!(
                DISABLE_MOUSE_CAPTURE,
                "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l"
            );
        }
    }
}
