use std::{
    io,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError},
    time::{Duration, Instant},
};

use ratatui::crossterm::event::{Event, KeyEvent, MouseButton, MouseEventKind};

use crate::{
    protocol::{ClientCapabilities, ClientViewport, ServerMessage},
    session::SessionId,
};

pub(crate) const FRAME_INTERVAL: Duration = Duration::from_millis(16);
const MAX_COALESCED_DRAGS: usize = 256;

#[derive(Debug)]
pub(crate) enum AppEvent {
    /// A terminal event forwarded by the attached client. The server decides what it means, so
    /// keybindings stay next to the code that renders their effect.
    Input(Event),
    /// The key the client saw after its prefix, for the server's prefix table.
    PrefixKey(KeyEvent),
    ClientAttached {
        viewport: ClientViewport,
        capabilities: ClientCapabilities,
        output: SyncSender<ServerMessage>,
    },
    ClientDetached,
    PtyDirty(SessionId),
    AttentionRequested(SessionId),
    ProcessChanged,
}

#[derive(Clone, Debug)]
pub(crate) struct EventSender(Sender<AppEvent>);

impl EventSender {
    pub(crate) fn input(&self, event: Event) -> bool {
        self.0.send(AppEvent::Input(event)).is_ok()
    }

    pub(crate) fn prefix_key(&self, key: KeyEvent) -> bool {
        self.0.send(AppEvent::PrefixKey(key)).is_ok()
    }

    pub(crate) fn client_attached(
        &self,
        viewport: ClientViewport,
        capabilities: ClientCapabilities,
        output: SyncSender<ServerMessage>,
    ) -> bool {
        self.0
            .send(AppEvent::ClientAttached {
                viewport,
                capabilities,
                output,
            })
            .is_ok()
    }

    pub(crate) fn client_detached(&self) {
        let _ = self.0.send(AppEvent::ClientDetached);
    }

    pub(crate) fn pty_dirty(&self, session: SessionId) {
        let _ = self.0.send(AppEvent::PtyDirty(session));
    }

    pub(crate) fn attention_requested(&self, session: SessionId) {
        let _ = self.0.send(AppEvent::AttentionRequested(session));
    }

    pub(crate) fn process_changed(&self) {
        let _ = self.0.send(AppEvent::ProcessChanged);
    }

    #[cfg(test)]
    pub(crate) fn disconnected() -> Self {
        let (sender, receiver) = mpsc::channel();
        drop(receiver);
        Self(sender)
    }
}

pub(crate) struct EventQueue {
    receiver: Receiver<AppEvent>,
    pending: Option<AppEvent>,
}

impl EventQueue {
    pub(crate) fn new() -> (Self, EventSender) {
        let (sender, receiver) = mpsc::channel();
        (
            Self {
                receiver,
                pending: None,
            },
            EventSender(sender),
        )
    }

    pub(crate) fn recv_timeout(&mut self, timeout: Duration) -> io::Result<Option<AppEvent>> {
        let event = if let Some(pending) = self.pending.take() {
            pending
        } else {
            match self.receiver.recv_timeout(timeout) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "application event stream stopped",
                    ));
                }
            }
        };
        Ok(Some(self.coalesce_drag(event)))
    }

    pub(crate) fn try_recv(&mut self) -> io::Result<Option<AppEvent>> {
        self.recv_timeout(Duration::ZERO)
    }

    fn coalesce_drag(&mut self, mut event: AppEvent) -> AppEvent {
        if !is_left_drag(&event) {
            return event;
        }

        for _ in 0..MAX_COALESCED_DRAGS {
            match self.receiver.try_recv() {
                Ok(next) if is_left_drag(&next) => event = next,
                Ok(next) => {
                    self.pending = Some(next);
                    break;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        event
    }
}

fn is_left_drag(event: &AppEvent) -> bool {
    matches!(
        event,
        AppEvent::Input(Event::Mouse(mouse))
            if matches!(mouse.kind, MouseEventKind::Drag(MouseButton::Left))
    )
}

#[derive(Debug)]
pub(crate) struct PresentationScheduler {
    requested: bool,
    last_presented: Option<Instant>,
    frame_interval: Duration,
}

impl PresentationScheduler {
    pub(crate) const fn new(frame_interval: Duration) -> Self {
        Self {
            requested: true,
            last_presented: None,
            frame_interval,
        }
    }

    pub(crate) const fn request(&mut self) {
        self.requested = true;
    }

    pub(crate) fn should_present(&self, now: Instant) -> bool {
        self.requested
            && self
                .last_presented
                .is_none_or(|last| now >= last + self.frame_interval)
    }

    pub(crate) fn deadline(&self, now: Instant) -> Option<Instant> {
        self.requested.then(|| {
            self.last_presented
                .map_or(now, |last| last + self.frame_interval)
        })
    }

    pub(crate) fn presented(&mut self, now: Instant) {
        self.requested = false;
        self.last_presented = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::{KeyModifiers, MouseEvent};

    #[test]
    fn idle_scheduler_has_no_deadline_after_presenting() {
        let now = Instant::now();
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
        assert!(scheduler.should_present(now));

        scheduler.presented(now);

        assert_eq!(scheduler.deadline(now), None);
        assert!(!scheduler.should_present(now + FRAME_INTERVAL));
    }

    #[test]
    fn repeated_requests_coalesce_at_the_next_frame_deadline() {
        let start = Instant::now();
        let mut scheduler = PresentationScheduler::new(FRAME_INTERVAL);
        scheduler.presented(start);

        scheduler.request();
        scheduler.request();

        assert!(!scheduler.should_present(start + FRAME_INTERVAL - Duration::from_nanos(1)));
        assert!(scheduler.should_present(start + FRAME_INTERVAL));
    }

    #[test]
    fn queued_left_drags_keep_the_latest_position_before_release() {
        let (mut queue, sender) = EventQueue::new();
        let drag = |column| {
            Event::Mouse(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column,
                row: 10,
                modifiers: KeyModifiers::NONE,
            })
        };
        sender.input(drag(20));
        sender.input(drag(30));
        sender.input(drag(40));
        sender.input(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 40,
            row: 10,
            modifiers: KeyModifiers::NONE,
        }));

        let Some(AppEvent::Input(Event::Mouse(drag))) = queue.recv_timeout(Duration::ZERO).unwrap()
        else {
            panic!("expected latest drag");
        };
        assert_eq!(drag.column, 40);

        let Some(AppEvent::Input(Event::Mouse(release))) =
            queue.recv_timeout(Duration::ZERO).unwrap()
        else {
            panic!("expected release after drag");
        };
        assert_eq!(release.kind, MouseEventKind::Up(MouseButton::Left));
    }
}
