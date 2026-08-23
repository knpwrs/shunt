use std::{
    cell::Cell,
    env,
    ffi::OsStr,
    io::{self, Read, Write},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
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
    attention_since: Cell<Option<Instant>>,
    size: Cell<ViewportSize>,
}

impl Session {
    pub(crate) fn spawn(
        id: SessionId,
        size: ViewportSize,
        events: EventSender,
    ) -> io::Result<Self> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(size.as_pty())
            .map_err(|error| io::Error::other(error.to_string()))?;
        let command = shell_command();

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
        let (input_sender, input_receiver) = mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
        let (reply_sender, reply_receiver) = mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
        let parser = Arc::new(RwLock::new(vt100::Parser::new_with_callbacks(
            size.rows,
            size.cols,
            0,
            TerminalCallbacks {
                sender: reply_sender.clone(),
                unusable: Arc::clone(&unusable),
                cursor_style: Arc::clone(&cursor_style),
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
            attention_since: Cell::new(None),
            size: Cell::new(size),
        })
    }
    pub(crate) fn write(&self, bytes: Vec<u8>) -> io::Result<()> {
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

fn shell_command() -> CommandBuilder {
    #[cfg(all(test, unix))]
    if silent_shell_requested() {
        return silent_command();
    }

    #[cfg(all(test, unix))]
    let command = CommandBuilder::new("/bin/sh");
    #[cfg(all(test, windows))]
    let mut command = {
        let mut command = CommandBuilder::new("cmd.exe");
        command.arg("/D");
        command.arg("/Q");
        command
    };
    #[cfg(not(test))]
    let mut command = CommandBuilder::new_default_prog();

    #[cfg(not(test))]
    if let Ok(cwd) = env::current_dir() {
        command.cwd(cwd);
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
    #[test]
    fn real_pty_osc_notification_requests_attention() {
        let (mut queue, events) = EventQueue::new();
        let id = SessionId::new(91);
        let session =
            Session::spawn(id, ViewportSize::new(10, 40), events).expect("spawn test shell");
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
