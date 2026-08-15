#[cfg(target_os = "ios")]
compile_error!("Shunt does not support iOS");

mod app;
mod icons;
mod input;
mod nerd_font;
mod process;
mod session;
mod ui;

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use app::App;
use ratatui::{
    DefaultTerminal,
    crossterm::{
        event::{
            self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste,
            EnableMouseCapture, Event,
        },
        execute,
    },
    layout::Rect,
};

const FRAME_INTERVAL: Duration = Duration::from_millis(33);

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
    if let Err(error) = execute!(io::stdout(), EnableMouseCapture, EnableBracketedPaste) {
        let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
        ratatui::restore();
        return Err(error);
    }

    let run_result = run(&mut terminal, &shutdown);
    let chrome_result = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
    let restore_result = ratatui::try_restore();

    run_result?;
    chrome_result?;
    restore_result
}

fn run(terminal: &mut DefaultTerminal, shutdown: &AtomicBool) -> io::Result<()> {
    let initial = terminal.size()?;
    let mut viewport = ui::viewport_size(Rect::new(0, 0, initial.width, initial.height));
    let mut app = App::new(viewport)?;

    while !app.should_quit() && !shutdown.load(Ordering::Relaxed) {
        app.remove_exited_sessions();
        if app.should_quit() {
            break;
        }
        app.refresh_process_icons();
        let mut hit_targets = Vec::new();
        terminal.draw(|frame| {
            hit_targets = ui::render(frame, &app);
        })?;

        if !event::poll(FRAME_INTERVAL)? {
            continue;
        }

        match event::read()? {
            Event::Key(key) => {
                if let Some(session) = app.active_session_mut() {
                    let application_cursor = session.application_cursor();
                    if let Some(bytes) = input::encode_key(key, application_cursor) {
                        let _ = session.write(bytes);
                    }
                }
            }
            Event::Paste(text) => {
                if let Some(session) = app.active_session_mut() {
                    let bytes = input::encode_paste(&text, session.bracketed_paste());
                    let _ = session.write(bytes);
                }
            }
            Event::Mouse(mouse) => {
                app.handle_mouse(mouse, &hit_targets, viewport)?;
            }
            Event::Resize(columns, rows) => {
                viewport = ui::viewport_size(Rect::new(0, 0, columns, rows));
                app.resize(viewport);
            }
            Event::FocusGained | Event::FocusLost => {}
        }
    }

    Ok(())
}

fn install_panic_hook() {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = execute!(io::stdout(), DisableBracketedPaste, DisableMouseCapture);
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
