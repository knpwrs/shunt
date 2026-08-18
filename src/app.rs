use std::io;

use ratatui::crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

use crate::{
    process::ProcessTracker,
    session::{Session, ViewportSize},
    ui::{HitTarget, contains},
};

pub(crate) struct Tab {
    pub(crate) title: String,
    pub(crate) sessions: Vec<Session>,
    pub(crate) active_session: Option<usize>,
}

impl Tab {
    fn new(number: usize, size: ViewportSize) -> io::Result<Self> {
        let session = Session::spawn(size)?;
        Ok(Self {
            title: format!("{number} {}", session.label),
            sessions: vec![session],
            active_session: Some(0),
        })
    }

    fn remove_exited_sessions(&mut self) -> bool {
        let previous_len = self.sessions.len();
        let previous_active = self.active_session;
        let mut original_index = 0;
        let mut retained_index = 0;
        let mut retained_active = None;
        let mut retained_before_active = 0;

        self.sessions.retain(|session| {
            let keep = !session.is_finished();
            if keep {
                if previous_active == Some(original_index) {
                    retained_active = Some(retained_index);
                }
                if previous_active.is_some_and(|active| original_index < active) {
                    retained_before_active += 1;
                }
                retained_index += 1;
            }
            original_index += 1;
            keep
        });

        self.active_session = retained_active.or_else(|| {
            (!self.sessions.is_empty()).then(|| retained_before_active.min(self.sessions.len() - 1))
        });
        self.sessions.len() != previous_len
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DragState {
    Tab { index: usize },
    Session { tab: usize, index: usize },
}

pub(crate) struct App {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active_tab: usize,
    next_tab_number: usize,
    should_quit: bool,
    processes: ProcessTracker,
    drag: Option<DragState>,
}

impl App {
    pub(crate) fn new(size: ViewportSize) -> io::Result<Self> {
        let mut app = Self {
            tabs: Vec::new(),
            active_tab: 0,
            next_tab_number: 1,
            should_quit: false,
            processes: ProcessTracker::new(),
            drag: None,
        };
        app.add_tab(size)?;
        Ok(app)
    }

    pub(crate) fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    pub(crate) fn active_session_mut(&mut self) -> Option<&mut Session> {
        let tab = &mut self.tabs[self.active_tab];
        tab.active_session
            .and_then(|index| tab.sessions.get_mut(index))
    }

    pub(crate) const fn dragged_tab_index(&self) -> Option<usize> {
        match self.drag {
            Some(DragState::Tab { index }) => Some(index),
            _ => None,
        }
    }

    pub(crate) const fn dragged_session_index(&self) -> Option<usize> {
        match self.drag {
            Some(DragState::Session { tab, index }) if tab == self.active_tab => Some(index),
            _ => None,
        }
    }

    pub(crate) fn add_tab(&mut self, size: ViewportSize) -> io::Result<()> {
        let tab = Tab::new(self.next_tab_number, size)?;
        self.next_tab_number += 1;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        Ok(())
    }

    pub(crate) fn add_session(&mut self, size: ViewportSize) -> io::Result<()> {
        let tab = &mut self.tabs[self.active_tab];
        tab.sessions.push(Session::spawn(size)?);
        tab.active_session = Some(tab.sessions.len() - 1);
        Ok(())
    }

    pub(crate) fn resize(&self, size: ViewportSize) {
        for tab in &self.tabs {
            for session in &tab.sessions {
                let _ = session.resize(size);
            }
        }
    }

    pub(crate) fn refresh_process_icons(&mut self) {
        #[cfg(windows)]
        self.processes.set_roots(
            self.tabs
                .iter()
                .flat_map(|tab| &tab.sessions)
                .filter_map(Session::root_process_id)
                .collect(),
        );
        if !self.processes.refresh() {
            return;
        }
        let processes = &self.processes;
        for session in self.tabs.iter_mut().flat_map(|tab| &mut tab.sessions) {
            #[cfg(unix)]
            let application = session
                .foreground_process_group()
                .and_then(|group| processes.application_in_group(group));
            #[cfg(not(unix))]
            let application = session
                .root_process_id()
                .and_then(|root| processes.application_below(root));
            if let Some(application) = application {
                session.update_application(application);
            }
        }
    }

    pub(crate) fn remove_exited_sessions(&mut self) {
        let previous_tab_count = self.tabs.len();
        let previous_active_tab = self.active_tab;
        let mut removed_session = false;
        let mut original_index = 0;
        let mut retained_index = 0;
        let mut retained_active_tab = None;
        let mut retained_before_active = 0;

        self.tabs.retain_mut(|tab| {
            removed_session |= tab.remove_exited_sessions();
            let keep = !tab.sessions.is_empty();
            if keep {
                if previous_active_tab == original_index {
                    retained_active_tab = Some(retained_index);
                }
                if original_index < previous_active_tab {
                    retained_before_active += 1;
                }
                retained_index += 1;
            }
            original_index += 1;
            keep
        });

        if removed_session || self.tabs.len() != previous_tab_count {
            self.drag = None;
        }
        if self.tabs.is_empty() {
            self.active_tab = 0;
            self.should_quit = true;
        } else {
            self.active_tab = retained_active_tab
                .unwrap_or_else(|| retained_before_active.min(self.tabs.len() - 1));
        }
    }

    pub(crate) fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        targets: &[HitTarget],
        size: ViewportSize,
    ) -> io::Result<()> {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.scroll(mouse.column, mouse.row, targets, false);
                return Ok(());
            }
            MouseEventKind::ScrollDown => {
                self.scroll(mouse.column, mouse.row, targets, true);
                return Ok(());
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag = None;
                return Ok(());
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.drag_to(mouse.column, mouse.row, targets);
                return Ok(());
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = None;
            }
            _ => return Ok(()),
        }

        let target = targets
            .iter()
            .find(|target| contains(target.area(), mouse.column, mouse.row))
            .map(HitTarget::action);

        match target {
            Some(HitTarget::Tab { index, .. }) if index < self.tabs.len() => {
                self.active_tab = index;
                self.drag = Some(DragState::Tab { index });
            }
            Some(HitTarget::Session { index, .. }) if index < self.active_tab().sessions.len() => {
                self.tabs[self.active_tab].active_session = Some(index);
                self.drag = Some(DragState::Session {
                    tab: self.active_tab,
                    index,
                });
            }
            Some(HitTarget::NewTab { .. }) => self.add_tab(size)?,
            Some(HitTarget::NewSession { .. }) => self.add_session(size)?,
            Some(HitTarget::Quit { .. }) => self.should_quit = true,
            _ => {}
        }
        Ok(())
    }

    fn drag_to(&mut self, x: u16, y: u16, targets: &[HitTarget]) {
        let target = targets
            .iter()
            .find(|target| contains(target.area(), x, y))
            .map(HitTarget::action);

        match (self.drag, target) {
            (
                Some(DragState::Tab { index }),
                Some(HitTarget::Tab {
                    index: destination, ..
                }),
            ) if index < self.tabs.len() && destination < self.tabs.len() => {
                if index != destination {
                    let tab = self.tabs.remove(index);
                    self.tabs.insert(destination, tab);
                }
                self.active_tab = destination;
                self.drag = Some(DragState::Tab { index: destination });
            }
            (
                Some(DragState::Session { tab, index }),
                Some(HitTarget::Session {
                    index: destination, ..
                }),
            ) if tab == self.active_tab
                && index < self.tabs[tab].sessions.len()
                && destination < self.tabs[tab].sessions.len() =>
            {
                let sessions = &mut self.tabs[tab].sessions;
                if index != destination {
                    let session = sessions.remove(index);
                    sessions.insert(destination, session);
                }
                self.tabs[tab].active_session = Some(destination);
                self.drag = Some(DragState::Session {
                    tab,
                    index: destination,
                });
            }
            _ => {}
        }
    }

    fn scroll(&mut self, x: u16, y: u16, targets: &[HitTarget], forward: bool) {
        let over_tab_strip = targets.iter().any(|target| {
            matches!(target, HitTarget::TabStrip { .. }) && contains(target.area(), x, y)
        });
        if over_tab_strip {
            if forward {
                self.active_tab = self.active_tab.saturating_add(1).min(self.tabs.len() - 1);
            } else {
                self.active_tab = self.active_tab.saturating_sub(1);
            }
            return;
        }

        let over_session_rail = targets.iter().any(|target| {
            matches!(target, HitTarget::SessionRail { .. }) && contains(target.area(), x, y)
        });
        if over_session_rail {
            let tab = &mut self.tabs[self.active_tab];
            let Some(active_session) = tab.active_session else {
                return;
            };
            tab.active_session = Some(if forward {
                active_session.saturating_add(1).min(tab.sessions.len() - 1)
            } else {
                active_session.saturating_sub(1)
            });
        }
    }

    pub(crate) const fn should_quit(&self) -> bool {
        self.should_quit
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    use super::*;
    use ratatui::{crossterm::event::KeyModifiers, layout::Rect};

    #[test]
    fn exited_session_is_removed_and_remaining_session_is_selected() {
        let size = ViewportSize::new(24, 80);
        let mut app = App::new(size).expect("spawn initial shell");
        app.add_session(size).expect("spawn second shell");

        app.active_session_mut()
            .expect("second shell is active")
            .write(b"exit\r".to_vec())
            .expect("exit second shell");
        wait_for_session_count(&mut app, 1);

        assert_eq!(app.active_tab().active_session, Some(0));
        assert!(!app.should_quit());
    }

    #[test]
    fn empty_tabs_close_and_the_last_tab_exits_shunt() {
        let size = ViewportSize::new(24, 80);
        let mut app = App::new(size).expect("spawn first tab");
        app.add_tab(size).expect("spawn second tab");
        app.add_tab(size).expect("spawn third tab");

        app.tabs[0].sessions[0]
            .write(b"exit\r".to_vec())
            .expect("exit inactive first tab");
        wait_for_tab_count(&mut app, 2);
        assert_eq!(app.active_tab, 1);
        assert!(app.active_tab().title.starts_with("3 "));

        app.active_session_mut()
            .expect("third tab is active")
            .write(b"exit\r".to_vec())
            .expect("exit active third tab");
        wait_for_tab_count(&mut app, 1);
        assert_eq!(app.active_tab, 0);
        assert!(app.active_tab().title.starts_with("2 "));

        app.active_session_mut()
            .expect("second tab is active")
            .write(b"exit\r".to_vec())
            .expect("exit final tab");
        wait_for_tab_count(&mut app, 0);
        assert!(app.should_quit());
    }

    #[test]
    fn mouse_wheel_reaches_overflowed_tabs_and_sessions() {
        let size = ViewportSize::new(24, 80);
        let mut app = App::new(size).expect("spawn first tab");
        app.add_tab(size).expect("spawn second tab");
        app.add_tab(size).expect("spawn third tab");
        let tab_strip = [HitTarget::TabStrip {
            area: ratatui::layout::Rect::new(0, 23, 75, 1),
        }];

        app.scroll(1, 23, &tab_strip, false);
        app.scroll(1, 23, &tab_strip, false);
        assert_eq!(app.active_tab, 0);
        app.scroll(1, 23, &tab_strip, true);
        app.scroll(1, 23, &tab_strip, true);
        assert_eq!(app.active_tab, 2);

        app.add_session(size).expect("spawn second session");
        app.add_session(size).expect("spawn third session");
        let session_rail = [HitTarget::SessionRail {
            area: ratatui::layout::Rect::new(75, 0, 5, 24),
        }];

        app.scroll(77, 1, &session_rail, false);
        app.scroll(77, 1, &session_rail, false);
        assert_eq!(app.active_tab().active_session, Some(0));
        app.scroll(77, 1, &session_rail, true);
        app.scroll(77, 1, &session_rail, true);
        assert_eq!(app.active_tab().active_session, Some(2));
    }

    #[test]
    fn dragging_a_tab_moves_it_and_keeps_it_active() {
        let size = ViewportSize::new(24, 80);
        let mut app = App::new(size).expect("spawn first tab");
        app.add_tab(size).expect("spawn second tab");
        app.add_tab(size).expect("spawn third tab");
        let targets = [
            HitTarget::Tab {
                index: 0,
                area: Rect::new(0, 23, 8, 1),
            },
            HitTarget::Tab {
                index: 1,
                area: Rect::new(8, 23, 8, 1),
            },
            HitTarget::Tab {
                index: 2,
                area: Rect::new(16, 23, 8, 1),
            },
        ];

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 1, 23),
            &targets,
            size,
        )
        .unwrap();
        app.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 17, 23),
            &targets,
            size,
        )
        .unwrap();

        assert!(app.tabs[0].title.starts_with("2 "));
        assert!(app.tabs[1].title.starts_with("3 "));
        assert!(app.tabs[2].title.starts_with("1 "));
        assert_eq!(app.active_tab, 2);
        assert_eq!(app.dragged_tab_index(), Some(2));

        app.handle_mouse(
            mouse(MouseEventKind::Up(MouseButton::Left), 17, 23),
            &targets,
            size,
        )
        .unwrap();
        assert_eq!(app.dragged_tab_index(), None);
    }

    #[test]
    fn dragging_a_rail_icon_moves_its_session_and_keeps_it_active() {
        let size = ViewportSize::new(24, 80);
        let mut app = App::new(size).expect("spawn first session");
        app.add_session(size).expect("spawn second session");
        app.add_session(size).expect("spawn third session");
        let third_parser = Arc::clone(&app.tabs[0].sessions[2].parser);
        let targets = [
            HitTarget::Session {
                index: 0,
                area: Rect::new(75, 0, 5, 3),
            },
            HitTarget::Session {
                index: 1,
                area: Rect::new(75, 3, 5, 3),
            },
            HitTarget::Session {
                index: 2,
                area: Rect::new(75, 6, 5, 3),
            },
        ];

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 77, 7),
            &targets,
            size,
        )
        .unwrap();
        app.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 77, 1),
            &targets,
            size,
        )
        .unwrap();

        assert!(Arc::ptr_eq(&app.tabs[0].sessions[0].parser, &third_parser));
        assert_eq!(app.active_tab().active_session, Some(0));
        assert_eq!(app.dragged_session_index(), Some(0));

        app.handle_mouse(
            mouse(MouseEventKind::Up(MouseButton::Left), 77, 1),
            &targets,
            size,
        )
        .unwrap();
        assert_eq!(app.dragged_session_index(), None);
    }

    #[test]
    fn simultaneous_exits_select_the_adjacent_retained_session() {
        let size = ViewportSize::new(24, 80);
        let mut app = App::new(size).expect("spawn first session");
        app.add_session(size).expect("spawn second session");
        app.add_session(size).expect("spawn third session");
        app.add_session(size).expect("spawn fourth session");
        app.tabs[0].active_session = Some(1);

        app.tabs[0].sessions[0].mark_finished();
        app.tabs[0].sessions[1].mark_finished();
        app.remove_exited_sessions();

        assert_eq!(app.active_tab().sessions.len(), 2);
        assert_eq!(app.active_tab().active_session, Some(0));
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn wait_for_session_count(app: &mut App, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.active_tab().sessions.len() != expected && Instant::now() < deadline {
            app.remove_exited_sessions();
            thread::sleep(Duration::from_millis(10));
        }
        app.remove_exited_sessions();
        assert_eq!(app.active_tab().sessions.len(), expected);
    }

    fn wait_for_tab_count(app: &mut App, expected: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.tabs.len() != expected && Instant::now() < deadline {
            app.remove_exited_sessions();
            thread::sleep(Duration::from_millis(10));
        }
        app.remove_exited_sessions();
        assert_eq!(app.tabs.len(), expected);
    }
}
