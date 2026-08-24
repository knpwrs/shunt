use std::{
    cell::Cell,
    env,
    ffi::OsStr,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    cwd,
    icons::{self, ProcessIcon},
    notifications::{Decoder, NotificationEvent, Occasion, Occasions},
    runtime::EventSender,
};
use parking_lot::RwLock;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use ratatui::crossterm::cursor::SetCursorStyle;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct SessionId(u64);

impl SessionId {
    pub(crate) const fn new(value: u64) -> Self {
        Self(value)
    }
}

struct DirtySignal {
    session: SessionId,
    dirty: AtomicBool,
    events: EventSender,
}

impl DirtySignal {
    fn new(session: SessionId, events: EventSender) -> Self {
        Self {
            session,
            dirty: AtomicBool::new(true),
            events,
        }
    }

    fn mark(&self) {
        if !self.dirty.swap(true, Ordering::AcqRel) {
            self.events.pty_dirty(self.session);
        }
    }

    fn begin_render(&self) {
        self.dirty.store(false, Ordering::Release);
    }
}

struct AttentionSignal {
    session: SessionId,
    pending: AtomicU8,
    events: EventSender,
}

impl AttentionSignal {
    fn new(session: SessionId, events: EventSender) -> Self {
        Self {
            session,
            pending: AtomicU8::new(0),
            events,
        }
    }

    fn mark(&self, occasion: Occasion) {
        if self.pending.fetch_or(occasion.mask(), Ordering::AcqRel) == 0 {
            self.events.attention_requested(self.session);
        }
    }

    fn take(&self) -> Occasions {
        Occasions::from_mask(self.pending.swap(0, Ordering::AcqRel))
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ViewportSize {
    pub(crate) rows: u16,
    pub(crate) cols: u16,
}

impl ViewportSize {
    pub(crate) const fn new(rows: u16, cols: u16) -> Self {
        Self {
            rows: if rows == 0 { 1 } else { rows },
            cols: if cols == 0 { 1 } else { cols },
        }
    }

    fn as_pty(self) -> PtySize {
        PtySize {
            rows: self.rows,
            cols: self.cols,
            pixel_width: 0,
            pixel_height: 0,
        }
    }
}

/// How a shell starts: where it opens, and how many lines of what scrolls off its top it keeps for
/// the mouse to go back through.
#[derive(Clone, Debug, Default)]
pub(crate) struct ShellStart {
    pub(crate) directory: Option<PathBuf>,
    pub(crate) scrollback: usize,
}

const WRITE_CHUNK_SIZE: usize = 64;
const WRITE_QUEUE_CAPACITY: usize = 256;

struct PendingWrite {
    bytes: Vec<u8>,
    offset: usize,
}

impl PendingWrite {
    fn new(bytes: Vec<u8>) -> Self {
        Self { bytes, offset: 0 }
    }
}

pub(crate) struct TerminalCallbacks {
    sender: SyncSender<Vec<u8>>,
    unusable: Arc<AtomicBool>,
    cursor_style: Arc<AtomicU8>,
    directory: Arc<RwLock<Option<PathBuf>>>,
}

impl vt100::Callbacks for TerminalCallbacks {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        intermediate1: Option<u8>,
        intermediate2: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        if intermediate1 == Some(b' ') && intermediate2.is_none() && action == 'q' {
            if let Some(style) = decscusr_code(params) {
                self.cursor_style.store(style, Ordering::Release);
            }
            return;
        }
        if intermediate1.is_some() || intermediate2.is_some() {
            return;
        }

        if action == 'c' && matches!(params, [] | [[]] | [[0]]) {
            self.reply(b"\x1b[?1;2c".to_vec());
            return;
        }

        if action != 'n' || params.len() != 1 {
            return;
        }

        match params[0] {
            [5] => self.reply(b"\x1b[0n".to_vec()),
            [6] => {
                let (row, column) = screen.cursor_position();
                self.reply(format!("\x1b[{};{}R", row + 1, column + 1).into_bytes());
            }
            _ => {}
        }
    }

    /// A shell that sends OSC 7 says where it has moved to as it moves. Remembering the last
    /// report is what lets a pane opened from this one start in the directory the user typed
    /// rather than the one it resolves to.
    fn unhandled_osc(&mut self, _screen: &mut vt100::Screen, params: &[&[u8]]) {
        if let Some(directory) = cwd::reported(params) {
            *self.directory.write() = Some(directory);
        }
    }
}

impl TerminalCallbacks {
    fn reply(&self, bytes: Vec<u8>) {
        if self.sender.try_send(bytes).is_err() {
            self.unusable.store(true, Ordering::Release);
        }
    }
}

fn decscusr_code(params: &[&[u16]]) -> Option<u8> {
    match params {
        [] | [[]] | [[0]] => Some(0),
        [[value @ 1..=6]] => Some(*value as u8),
        _ => None,
    }
}

fn cursor_style(code: u8) -> SetCursorStyle {
    match code {
        1 => SetCursorStyle::BlinkingBlock,
        2 => SetCursorStyle::SteadyBlock,
        3 => SetCursorStyle::BlinkingUnderScore,
        4 => SetCursorStyle::SteadyUnderScore,
        5 => SetCursorStyle::BlinkingBar,
        6 => SetCursorStyle::SteadyBar,
        _ => SetCursorStyle::DefaultUserShape,
    }
}

pub(crate) struct Session {
    id: SessionId,
    pub(crate) parser: Arc<RwLock<vt100::Parser<TerminalCallbacks>>>,
    pub(crate) label: String,
    icon: ProcessIcon,
    application: String,
    /// A name the user gave this pane. It pins what the pane is called however the program running
    /// in it changes; cleared back to `None`, the pane follows the application again.
    name: Option<String>,
    master: Box<dyn MasterPty + Send>,
    #[cfg(not(unix))]
    root_process_id: Option<u32>,
    #[cfg(unix)]
    session_leader: Option<libc::pid_t>,
    sender: SyncSender<Vec<u8>>,
    killer: Box<dyn ChildKiller + Send + Sync>,
    exited: Arc<AtomicBool>,
    unusable: Arc<AtomicBool>,
    dirty: Arc<DirtySignal>,
    attention: Arc<AttentionSignal>,
    cursor_style: Arc<AtomicU8>,
    /// The directory the shell last reported over OSC 7, if it reports at all.
    directory: Arc<RwLock<Option<PathBuf>>>,
    attention_since: Cell<Option<Instant>>,
    size: Cell<ViewportSize>,
}

impl Session {
    /// Starts a shell where `start` says, or where the server itself is sitting when it names no
    /// directory.
    pub(crate) fn spawn(
        id: SessionId,
        size: ViewportSize,
        events: EventSender,
        start: ShellStart,
    ) -> io::Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(size.as_pty())
            .map_err(|error| io::Error::other(error.to_string()))?;
        let command = shell_command(start.directory);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut writer = pair
            .master
            .take_writer()
            .map_err(|error| io::Error::other(error.to_string()))?;
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| io::Error::other(error.to_string()))?;
        let root_process_id = child.process_id();
        #[cfg(unix)]
        let session_leader = root_process_id.map(|pid| pid as libc::pid_t);
        let killer = child.clone_killer();
        drop(pair.slave);
        let exited = Arc::new(AtomicBool::new(false));
        let unusable = Arc::new(AtomicBool::new(false));
        let dirty = Arc::new(DirtySignal::new(id, events.clone()));
        let attention = Arc::new(AttentionSignal::new(id, events.clone()));
        let cursor_style = Arc::new(AtomicU8::new(0));
        let directory = Arc::new(RwLock::new(None));
        let (input_sender, input_receiver) = mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
        let (reply_sender, reply_receiver) = mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
        let parser = Arc::new(RwLock::new(vt100::Parser::new_with_callbacks(
            size.rows,
            size.cols,
            start.scrollback,
            TerminalCallbacks {
                sender: reply_sender.clone(),
                unusable: Arc::clone(&unusable),
                cursor_style: Arc::clone(&cursor_style),
                directory: Arc::clone(&directory),
            },
        )));

        let unusable_after_write = Arc::clone(&unusable);
        let events_after_write = events.clone();
        thread::spawn(move || {
            if write_messages(&mut writer, input_receiver, reply_receiver).is_err() {
                unusable_after_write.store(true, Ordering::Release);
                events_after_write.process_changed();
            }
        });

        let parser_for_reader = Arc::clone(&parser);
        let unusable_after_read = Arc::clone(&unusable);
        let dirty_after_read = Arc::clone(&dirty);
        let attention_after_read = Arc::clone(&attention);
        let reply_after_read = reply_sender;
        let events_after_read = events.clone();
        thread::spawn(move || {
            let mut bytes = [0_u8; 8192];
            let mut decoder = Decoder::new();
            loop {
                match reader.read(&mut bytes) {
                    Ok(0) => {
                        unusable_after_read.store(true, Ordering::Release);
                        events_after_read.process_changed();
                        break;
                    }
                    Ok(count) => {
                        let mut produced_terminal_output = false;
                        let mut parser = parser_for_reader.write();
                        decoder.process(
                            &bytes[..count],
                            |output| {
                                produced_terminal_output |= !output.is_empty();
                                parser.process(output);
                            },
                            |event| match event {
                                NotificationEvent::Attention(occasion) => {
                                    attention_after_read.mark(occasion);
                                }
                                NotificationEvent::Reply(reply) => {
                                    if reply_after_read.try_send(reply).is_err() {
                                        unusable_after_read.store(true, Ordering::Release);
                                        events_after_read.process_changed();
                                    }
                                }
                            },
                        );
                        drop(parser);
                        if produced_terminal_output {
                            dirty_after_read.mark();
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => {
                        unusable_after_read.store(true, Ordering::Release);
                        events_after_read.process_changed();
                        break;
                    }
                }
            }
        });

        let exited_after_wait = Arc::clone(&exited);
        let unusable_after_wait = Arc::clone(&unusable);
        let events_after_wait = events;
        thread::spawn(move || {
            match child.wait() {
                Ok(_) => exited_after_wait.store(true, Ordering::Release),
                Err(_) => unusable_after_wait.store(true, Ordering::Release),
            }
            events_after_wait.process_changed();
        });

        let label = default_shell_name();
        let icon = icons::for_process(&label);

        Ok(Self {
            id,
            parser,
            label: label.clone(),
            icon,
            application: label,
            name: None,
            master: pair.master,
            #[cfg(not(unix))]
            root_process_id,
            #[cfg(unix)]
            session_leader,
            sender: input_sender,
            killer,
            exited,
            unusable,
            dirty,
            attention,
            cursor_style,
            directory,
            attention_since: Cell::new(None),
            size: Cell::new(size),
        })
    }
    /// Writing is how the keyboard reaches the shell, so it is also what ends a look back through
    /// the history: the reply to a keystroke belongs at the bottom, where the eye is going anyway.
    pub(crate) fn write(&self, bytes: Vec<u8>) -> io::Result<()> {
        self.scroll_to_bottom();
        match self.sender.try_send(bytes) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.unusable.store(true, Ordering::Release);
                self.dirty.events.process_changed();
                Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "terminal writer queue is full",
                ))
            }
            Err(TrySendError::Disconnected(_)) => {
                self.unusable.store(true, Ordering::Release);
                self.dirty.events.process_changed();
                Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "terminal writer stopped",
                ))
            }
        }
    }

    pub(crate) fn resize(&self, size: ViewportSize) -> io::Result<()> {
        if self.size.get() == size {
            return Ok(());
        }
        self.parser
            .write()
            .screen_mut()
            .set_size(size.rows, size.cols);

        let result = self
            .master
            .resize(size.as_pty())
            .map_err(|error| io::Error::other(error.to_string()));
        if result.is_err() {
            self.unusable.store(true, Ordering::Release);
            self.dirty.events.process_changed();
        } else {
            self.size.set(size);
        }
        result
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.exited.load(Ordering::Acquire) || self.unusable.load(Ordering::Acquire)
    }

    pub(crate) const fn id(&self) -> SessionId {
        self.id
    }

    pub(crate) fn take_pending_attention(&self) -> Occasions {
        self.attention.take()
    }

    pub(crate) fn mark_attention(&self, now: Instant) {
        self.attention_since.set(Some(now));
    }

    pub(crate) fn clear_attention(&self) -> bool {
        self.attention_since.replace(None).is_some()
    }

    pub(crate) fn restart_attention_animation(&self, now: Instant) {
        if self.attention_since.get().is_some() {
            self.attention_since.set(Some(now));
        }
    }

    pub(crate) fn attention_since(&self) -> Option<Instant> {
        self.attention_since.get()
    }

    pub(crate) fn begin_render(&self) {
        self.dirty.begin_render();
    }

    pub(crate) fn application_cursor(&self) -> bool {
        self.parser.read().screen().application_cursor()
    }

    pub(crate) fn cursor_style(&self) -> SetCursorStyle {
        cursor_style(self.cursor_style.load(Ordering::Acquire))
    }

    pub(crate) fn bracketed_paste(&self) -> bool {
        self.parser.read().screen().bracketed_paste()
    }

    pub(crate) const fn icon(&self) -> ProcessIcon {
        self.icon
    }

    /// What is running in the pane now. `label` is the shell it started as and never moves.
    pub(crate) fn application(&self) -> &str {
        &self.application
    }

    /// What to call this pane: the name the user gave it, or else what is running in it.
    pub(crate) fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.application)
    }

    /// The name the user gave, if any, for an editor to start from.
    pub(crate) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Sets or, with `None`, clears the name. A cleared pane goes back to being called after
    /// whatever is running in it.
    pub(crate) fn set_name(&mut self, name: Option<String>) {
        self.name = name;
    }

    pub(crate) fn update_application(&mut self, application: &str) -> bool {
        if self.application == application {
            return false;
        }
        self.icon = icons::for_process(application);
        application.clone_into(&mut self.application);
        true
    }

    /// How far back through its history the pane is looking, in lines. Zero is the live view.
    /// What is drawn reads this from the parser it already has open, rather than through here.
    #[cfg(test)]
    pub(crate) fn scrollback(&self) -> usize {
        self.parser.read().screen().scrollback()
    }

    /// Moves the view back through the lines that have scrolled off the top, or forward again
    /// towards the live ones, reporting whether it moved.
    ///
    /// A full-screen program owns the whole viewport and keeps no history behind it, so a pane on
    /// the alternate screen has nothing to go back to and the wheel is left to it.
    pub(crate) fn scroll(&self, lines: usize, back: bool) -> bool {
        let mut parser = self.parser.write();
        let screen = parser.screen_mut();
        if screen.alternate_screen() {
            return false;
        }
        let current = screen.scrollback();
        let target = if back {
            current.saturating_add(lines)
        } else {
            current.saturating_sub(lines)
        };
        screen.set_scrollback(target);
        let moved = screen.scrollback() != current;
        drop(parser);
        if moved {
            self.dirty.mark();
        }
        moved
    }

    /// Puts the pane back on the live rows, reporting whether it had been anywhere else.
    fn scroll_to_bottom(&self) -> bool {
        self.scroll(usize::MAX, false)
    }

    /// Where a pane opened from this one should start: what the shell last reported over OSC 7,
    /// or else where the operating system says the pane's process is sitting. A directory that has
    /// since been removed is passed over rather than handed to a shell that would fail to start in
    /// it.
    pub(crate) fn working_directory(&self) -> Option<PathBuf> {
        let reported = self.directory.read().clone();
        reported
            .into_iter()
            .chain(self.directory_candidates().filter_map(cwd::of_process))
            .find(|directory| directory.is_dir())
    }

    /// The processes worth asking, nearest first: whatever the pane is running now, and failing
    /// that the shell it started as. A `sudo` shell answers for neither, and then the pane simply
    /// has no directory to offer.
    #[cfg(unix)]
    fn directory_candidates(&self) -> impl Iterator<Item = u32> {
        [self.master.process_group_leader(), self.session_leader]
            .into_iter()
            .flatten()
            .filter_map(|process_id| u32::try_from(process_id).ok())
    }

    #[cfg(not(unix))]
    fn directory_candidates(&self) -> impl Iterator<Item = u32> {
        self.root_process_id.into_iter()
    }

    #[cfg(unix)]
    pub(crate) fn foreground_process_group(&self) -> Option<u32> {
        self.master
            .process_group_leader()
            .or(self.session_leader)
            .and_then(|process_id| u32::try_from(process_id).ok())
    }

    #[cfg(not(unix))]
    pub(crate) const fn root_process_id(&self) -> Option<u32> {
        self.root_process_id
    }

    #[cfg(test)]
    pub(crate) fn request_attention(&self, occasion: Occasion) {
        self.attention.mark(occasion);
    }

    #[cfg(test)]
    pub(crate) fn mark_finished(&self) {
        self.unusable.store(true, Ordering::Release);
    }
}
fn write_messages(
    writer: &mut dyn Write,
    input_receiver: Receiver<Vec<u8>>,
    reply_receiver: Receiver<Vec<u8>>,
) -> io::Result<()> {
    let mut input = None;
    let mut reply = None;
    let mut input_open = true;
    let mut reply_open = true;

    loop {
        if reply.is_none() && reply_open {
            match reply_receiver.try_recv() {
                Ok(bytes) if !bytes.is_empty() => reply = Some(PendingWrite::new(bytes)),
                Ok(_) | Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => reply_open = false,
            }
        }
        if input.is_none() && input_open {
            match input_receiver.try_recv() {
                Ok(bytes) if !bytes.is_empty() => input = Some(PendingWrite::new(bytes)),
                Ok(_) | Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => input_open = false,
            }
        }

        let writing_reply = reply.is_some();
        let Some(pending) = reply.as_mut().or(input.as_mut()) else {
            if !input_open && !reply_open {
                return Ok(());
            }
            if reply_open {
                match reply_receiver.recv_timeout(Duration::from_millis(1)) {
                    Ok(bytes) if !bytes.is_empty() => reply = Some(PendingWrite::new(bytes)),
                    Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => reply_open = false,
                }
            } else if input_open {
                match input_receiver.recv() {
                    Ok(bytes) if !bytes.is_empty() => input = Some(PendingWrite::new(bytes)),
                    Ok(_) => {}
                    Err(_) => input_open = false,
                }
            }
            continue;
        };

        let end = pending
            .offset
            .saturating_add(WRITE_CHUNK_SIZE)
            .min(pending.bytes.len());
        match writer.write(&pending.bytes[pending.offset..end]) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => {
                pending.offset += written;
                writer.flush()?;
                if pending.offset == pending.bytes.len() {
                    if writing_reply {
                        reply = None;
                    } else {
                        input = None;
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let child_exited = self.exited.load(Ordering::Acquire);

        #[cfg(unix)]
        let foreground_group = self.master.process_group_leader();
        #[cfg(unix)]
        if let Some(session_id) = self.session_leader {
            kill_session_processes(session_id);
        }
        if !child_exited {
            let _ = self.killer.kill();
        }

        #[cfg(unix)]
        {
            let own_group = unsafe { libc::getpgrp() };
            let mut killed_group = None;
            for group in [foreground_group, self.session_leader]
                .into_iter()
                .flatten()
            {
                if group > 1 && group != own_group && killed_group != Some(group) {
                    unsafe {
                        libc::kill(-group, libc::SIGKILL);
                    }
                    killed_group = Some(group);
                }
            }
        }
    }
}

#[cfg(unix)]
fn kill_session_processes(session_id: libc::pid_t) {
    let system = sysinfo::System::new_all();
    for pid in system.processes().keys() {
        let pid = pid.as_u32() as libc::pid_t;
        if pid > 1 && unsafe { libc::getsid(pid) } == session_id {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Tests that render a pane inject escape sequences straight into the parser. A real shell
    /// writes its prompt into that same parser from its reader thread, which would race the
    /// injection and move the cursor out from under the assertion. Setting this swaps the shell for
    /// a program that says nothing at all, so the parser only ever holds what the test put there.
    ///
    /// The test harness gives every test its own thread, so this cannot leak into a test running
    /// alongside it.
    static SILENT_SHELL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn silence_spawned_shells() {
    SILENT_SHELL.set(true);
}

#[cfg(test)]
fn silent_shell_requested() -> bool {
    SILENT_SHELL.get()
}

/// Stays alive holding the pty open, and writes nothing unless written to.
#[cfg(all(test, unix))]
fn silent_command() -> CommandBuilder {
    CommandBuilder::new("/bin/cat")
}

fn shell_command(directory: Option<PathBuf>) -> CommandBuilder {
    #[cfg(all(test, unix))]
    let mut command = if silent_shell_requested() {
        silent_command()
    } else {
        CommandBuilder::new("/bin/sh")
    };
    #[cfg(all(test, windows))]
    let mut command = {
        let mut command = CommandBuilder::new("cmd.exe");
        command.arg("/D");
        command.arg("/Q");
        command
    };
    #[cfg(not(test))]
    let mut command = CommandBuilder::new_default_prog();

    // Where the server was started is a poor answer, but it is the only one left for the first
    // shell of a session, which has no pane to have come from.
    if let Some(directory) = directory.or_else(|| env::current_dir().ok()) {
        command.cwd(directory);
    }
    command
}

fn default_shell_name() -> String {
    env::var_os("SHELL")
        .as_deref()
        .and_then(|shell| Path::new(shell).file_name())
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("shell")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::{AppEvent, EventQueue};

    #[test]
    fn terminal_status_queries_receive_protocol_responses() {
        let (sender, receiver) = mpsc::sync_channel(3);
        let unusable = Arc::new(AtomicBool::new(false));
        let mut parser = vt100::Parser::new_with_callbacks(
            24,
            80,
            0,
            TerminalCallbacks {
                sender,
                unusable: Arc::clone(&unusable),
                cursor_style: Arc::new(AtomicU8::new(0)),
                directory: Arc::new(RwLock::new(None)),
            },
        );

        parser.process(b"hello\x1b[5n\x1b[6n\x1b[c");

        assert_eq!(receiver.recv().unwrap(), b"\x1b[0n");
        assert_eq!(receiver.recv().unwrap(), b"\x1b[1;6R");
        assert_eq!(receiver.recv().unwrap(), b"\x1b[?1;2c");
        assert!(!unusable.load(Ordering::Acquire));
    }

    #[test]
    fn callback_queue_overflow_marks_the_session_unusable() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let unusable = Arc::new(AtomicBool::new(false));
        let mut parser = vt100::Parser::new_with_callbacks(
            24,
            80,
            0,
            TerminalCallbacks {
                sender,
                unusable: Arc::clone(&unusable),
                cursor_style: Arc::new(AtomicU8::new(0)),
                directory: Arc::new(RwLock::new(None)),
            },
        );

        parser.process(b"\x1b[5n\x1b[5n");

        assert!(unusable.load(Ordering::Acquire));
    }

    #[test]
    fn terminal_cursor_style_tracks_decscusr() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let cursor_style = Arc::new(AtomicU8::new(0));
        let mut parser = vt100::Parser::new_with_callbacks(
            24,
            80,
            0,
            TerminalCallbacks {
                sender,
                unusable: Arc::new(AtomicBool::new(false)),
                cursor_style: Arc::clone(&cursor_style),
                directory: Arc::new(RwLock::new(None)),
            },
        );

        for (sequence, expected) in [
            (b"\x1b[1 q".as_slice(), 1),
            (b"\x1b[2 q".as_slice(), 2),
            (b"\x1b[3 q".as_slice(), 3),
            (b"\x1b[4 q".as_slice(), 4),
            (b"\x1b[5 q".as_slice(), 5),
            (b"\x1b[6 q".as_slice(), 6),
            (b"\x1b[ q".as_slice(), 0),
        ] {
            parser.process(sequence);
            assert_eq!(cursor_style.load(Ordering::Acquire), expected);
        }

        parser.process(b"\x1b[7 q");
        assert_eq!(cursor_style.load(Ordering::Acquire), 0);
    }
    #[test]
    fn terminal_damage_sends_one_wake_until_rendering_begins() {
        let (mut queue, events) = EventQueue::new();
        let session = SessionId::new(7);
        let dirty = DirtySignal::new(session, events);

        dirty.mark();
        assert!(queue.try_recv().unwrap().is_none());

        dirty.begin_render();
        dirty.mark();
        dirty.mark();

        assert!(matches!(
            queue.try_recv().unwrap(),
            Some(AppEvent::PtyDirty(id)) if id == session
        ));
        assert!(queue.try_recv().unwrap().is_none());

        dirty.begin_render();
        dirty.mark();
        assert!(matches!(
            queue.try_recv().unwrap(),
            Some(AppEvent::PtyDirty(id)) if id == session
        ));
    }

    #[test]
    fn terminal_replies_are_written_before_queued_input() {
        let (input_sender, input_receiver) = mpsc::sync_channel(2);
        let (reply_sender, reply_receiver) = mpsc::sync_channel(2);
        input_sender.send(Vec::new()).unwrap();
        input_sender.send(vec![b'x'; WRITE_CHUNK_SIZE * 2]).unwrap();
        reply_sender.send(b"reply".to_vec()).unwrap();
        drop(input_sender);
        drop(reply_sender);
        let mut output = Vec::new();

        write_messages(&mut output, input_receiver, reply_receiver).unwrap();

        assert_eq!(&output[..5], b"reply");
        assert_eq!(&output[5..], vec![b'x'; WRITE_CHUNK_SIZE * 2]);
    }

    #[test]
    fn an_isolated_empty_message_is_a_noop() {
        let (input_sender, input_receiver) = mpsc::sync_channel(1);
        let (reply_sender, reply_receiver) = mpsc::sync_channel(1);
        input_sender.send(Vec::new()).unwrap();
        drop(input_sender);
        drop(reply_sender);
        let mut output = Vec::new();

        write_messages(&mut output, input_receiver, reply_receiver).unwrap();

        assert!(output.is_empty());
    }

    /// The child sets its directory between the fork and the exec, and a report has to travel the
    /// reader thread, so either answer can lag the call that goes looking for it.
    fn directory_when_settled(session: &Session, expected: &Path) -> Option<PathBuf> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let directory = session.working_directory();
            if directory.as_deref() == Some(expected) || Instant::now() >= deadline {
                return directory;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_shell_starts_in_the_directory_it_was_given() {
        let expected = env::temp_dir()
            .canonicalize()
            .expect("resolve the temporary directory");
        let session = Session::spawn(
            SessionId::new(92),
            ViewportSize::new(10, 40),
            EventSender::disconnected(),
            ShellStart {
                directory: Some(expected.clone()),
                scrollback: 0,
            },
        )
        .expect("spawn test shell");

        assert_eq!(
            directory_when_settled(&session, &expected),
            Some(expected),
            "the operating system should place the shell where it was told to"
        );
    }

    #[test]
    fn real_pty_osc_7_overrides_where_the_process_is() {
        let session = Session::spawn(
            SessionId::new(93),
            ViewportSize::new(10, 40),
            EventSender::disconnected(),
            ShellStart::default(),
        )
        .expect("spawn test shell");
        session
            .write(b"printf '\\033]7;file:///tmp\\007'\r".to_vec())
            .expect("write the directory report");

        // Where the process is would resolve `/tmp` on macOS; the shell's own answer is kept as it
        // was sent, which is the point of preferring it.
        assert_eq!(
            directory_when_settled(&session, Path::new("/tmp")),
            Some(PathBuf::from("/tmp"))
        );
    }

    #[test]
    fn a_directory_report_from_another_machine_leaves_the_pane_where_it_is() {
        let (sender, _receiver) = mpsc::sync_channel(1);
        let directory = Arc::new(RwLock::new(None));
        let mut parser = vt100::Parser::new_with_callbacks(
            24,
            80,
            0,
            TerminalCallbacks {
                sender,
                unusable: Arc::new(AtomicBool::new(false)),
                cursor_style: Arc::new(AtomicU8::new(0)),
                directory: Arc::clone(&directory),
            },
        );

        parser.process(b"\x1b]7;file:///tmp\x1b\\");
        assert_eq!(*directory.read(), Some(PathBuf::from("/tmp")));

        parser.process(b"\x1b]7;file://elsewhere/srv\x1b\\");
        assert_eq!(
            *directory.read(),
            Some(PathBuf::from("/tmp")),
            "a report from the far side of an ssh session names nothing that is here"
        );
    }

    /// A pane holding a shell that says nothing of its own, so the test owns every byte the
    /// terminal sees.
    fn quiet_session(scrollback: usize) -> Session {
        silence_spawned_shells();
        Session::spawn(
            SessionId::new(94),
            ViewportSize::new(4, 20),
            EventSender::disconnected(),
            ShellStart {
                directory: None,
                scrollback,
            },
        )
        .expect("spawn test shell")
    }

    fn print_lines(session: &Session, count: usize) {
        let mut output = Vec::new();
        for line in 0..count {
            output.extend_from_slice(format!("line {line}\r\n").as_bytes());
        }
        session.parser.write().process(&output);
    }

    #[test]
    fn the_view_goes_back_through_the_lines_that_scrolled_off_the_top() {
        let session = quiet_session(100);
        print_lines(&session, 20);
        assert_eq!(session.scrollback(), 0, "a pane starts on the live rows");

        assert!(session.scroll(3, true));
        assert_eq!(session.scrollback(), 3);

        assert!(session.scroll(1, false));
        assert_eq!(session.scrollback(), 2);

        session.scroll(usize::MAX, true);
        let oldest = session.scrollback();
        assert!(oldest > 2, "the whole history should be reachable");
        assert!(
            !session.scroll(10, true),
            "the oldest line is as far back as it goes"
        );
        assert_eq!(session.scrollback(), oldest);
    }

    #[test]
    fn a_pane_that_keeps_no_history_has_nowhere_to_go() {
        let session = quiet_session(0);
        print_lines(&session, 20);

        assert!(!session.scroll(3, true));
        assert_eq!(session.scrollback(), 0);
    }

    #[test]
    fn typing_puts_the_pane_back_on_the_live_rows() {
        let session = quiet_session(100);
        print_lines(&session, 20);
        session.scroll(5, true);
        assert_eq!(session.scrollback(), 5);

        session.write(b"x".to_vec()).expect("write to the shell");

        assert_eq!(session.scrollback(), 0);
    }

    /// A full-screen program is given the whole viewport and nothing scrolls off it, so there is no
    /// history behind it to go back to.
    #[test]
    fn the_alternate_screen_keeps_the_wheel_to_itself() {
        let session = quiet_session(100);
        print_lines(&session, 20);
        session.parser.write().process(b"\x1b[?1049h");

        assert!(!session.scroll(3, true));
        assert_eq!(session.scrollback(), 0);

        session.parser.write().process(b"\x1b[?1049l");
        assert!(session.scroll(3, true), "and the history is still there");
    }

    #[test]
    fn output_arriving_leaves_the_view_where_it_was_put() {
        let session = quiet_session(100);
        print_lines(&session, 20);
        session.scroll(5, true);

        print_lines(&session, 3);

        assert_eq!(
            session.scrollback(),
            8,
            "the lines being read should not slide up the screen"
        );
    }

    #[test]
    fn real_pty_osc_notification_requests_attention() {
        let (mut queue, events) = EventQueue::new();
        let id = SessionId::new(91);
        let session = Session::spawn(id, ViewportSize::new(10, 40), events, ShellStart::default())
            .expect("spawn test shell");
        session
            .write(b"printf '\\033]9;REAL_PTY\\007'\r".to_vec())
            .expect("write notification command");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut received = false;
        while Instant::now() < deadline {
            let timeout = deadline.saturating_duration_since(Instant::now());
            let Some(event) = queue.recv_timeout(timeout).expect("receive PTY event") else {
                break;
            };
            if matches!(event, AppEvent::AttentionRequested(session_id) if session_id == id) {
                received = true;
                break;
            }
        }

        assert!(
            received,
            "notification did not reach the application event queue"
        );
        assert!(session.take_pending_attention().contains(Occasion::Always));
    }
}
