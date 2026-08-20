use std::{
    io,
    time::{Duration, Instant},
};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};

use crate::{
    notifications::Occasion,
    process::ProcessTracker,
    runtime::EventSender,
    session::{Session, SessionId, ViewportSize},
    ui::{HitTarget, contains},
};

pub(crate) const RAIL_WIDTH: u16 = 5;
pub(crate) const RAIL_SHORTCUT_HINTS: [&str; 24] = [
    "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "o", "p", "q", "r", "s", "u",
    "v", "w", "x", "y", "z",
];
const DEFAULT_DRAWER_WIDTH: u16 = 40;
const MIN_PANE_WIDTH: u16 = 20;
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(400);
const SHORTCUT_HINT_DELAY: Duration = Duration::from_millis(350);

fn rail_shortcut_index(character: char) -> Option<usize> {
    character.is_ascii_lowercase().then_some(())?;
    let key = character as u8;
    RAIL_SHORTCUT_HINTS
        .iter()
        .position(|hint| hint.as_bytes()[0] == key)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PaneFocus {
    Main,
    Drawer,
}

pub(crate) struct Tab {
    pub(crate) title: String,
    pub(crate) sessions: Vec<Session>,
    pub(crate) main_session: usize,
    pub(crate) drawer_session: Option<usize>,
    focus: PaneFocus,
    drawer_open: bool,
    drawer_width: u16,
}

impl Tab {
    fn new(
        number: usize,
        id: SessionId,
        size: ViewportSize,
        events: EventSender,
    ) -> io::Result<Self> {
        let session = Session::spawn(id, size, events)?;
        Ok(Self {
            title: format!("{number} {}", session.label),
            sessions: vec![session],
            main_session: 0,
            drawer_session: None,
            focus: PaneFocus::Main,
            drawer_open: false,
            drawer_width: DEFAULT_DRAWER_WIDTH,
        })
    }

    fn sessions_mut(&mut self) -> impl Iterator<Item = &mut Session> {
        self.sessions.iter_mut()
    }

    pub(crate) fn selected_rail_session(&self) -> usize {
        if self.drawer_open {
            self.drawer_session.unwrap_or(self.main_session)
        } else {
            self.main_session
        }
    }

    pub(crate) fn focused_session_index(&self) -> usize {
        match (self.focus, self.drawer_open, self.drawer_session) {
            (PaneFocus::Drawer, true, Some(index)) => index,
            _ => self.main_session,
        }
    }

    fn clear_focused_attention(&self) -> bool {
        self.sessions
            .get(self.focused_session_index())
            .is_some_and(Session::clear_attention)
    }

    pub(crate) fn attention_since(&self) -> Option<Instant> {
        self.sessions
            .iter()
            .filter_map(Session::attention_since)
            .max()
    }

    fn select_main(&mut self, index: usize) {
        let previous_main = self.main_session;
        if self.drawer_session == Some(index) {
            self.drawer_session = (previous_main != index).then_some(previous_main);
        }
        self.main_session = index;
        self.focus = PaneFocus::Main;
        self.sessions[index].clear_attention();
    }

    fn select_drawer(&mut self, index: usize) {
        let previous_main = self.main_session;
        if index == previous_main {
            let Some(drawer_index) = self.drawer_session.filter(|&drawer| drawer != index) else {
                return;
            };
            self.main_session = drawer_index;
            self.drawer_session = Some(previous_main);
            self.focus = PaneFocus::Drawer;
            self.sessions[index].clear_attention();
            return;
        }
        if self.drawer_session == Some(index) {
            self.main_session = index;
            self.drawer_session = Some(previous_main);
            self.focus = PaneFocus::Main;
            self.sessions[index].clear_attention();
            return;
        }
        self.drawer_session = Some(index);
        self.focus = PaneFocus::Drawer;
        self.sessions[index].clear_attention();
    }

    fn ensure_drawer_session(&mut self) -> bool {
        if self.sessions.len() < 2 {
            self.drawer_session = None;
            return false;
        }
        if self.drawer_session == Some(self.main_session) || self.drawer_session.is_none() {
            self.drawer_session =
                (0..self.sessions.len()).find(|&index| index != self.main_session);
        }
        self.drawer_session.is_some()
    }

    fn remove_exited_sessions(&mut self) -> bool {
        let previous_len = self.sessions.len();
        let previous_main = self.main_session;
        let previous_drawer = self.drawer_session;
        let mut original_index = 0;
        let mut retained_index = 0;
        let mut retained_main = None;
        let mut retained_drawer = None;
        let mut retained_before_main = 0;
        let mut retained_before_drawer = 0;

        self.sessions.retain(|session| {
            let keep = !session.is_finished();
            if keep {
                if original_index == previous_main {
                    retained_main = Some(retained_index);
                }
                if previous_drawer == Some(original_index) {
                    retained_drawer = Some(retained_index);
                }
                if original_index < previous_main {
                    retained_before_main += 1;
                }
                if previous_drawer.is_some_and(|drawer| original_index < drawer) {
                    retained_before_drawer += 1;
                }
                retained_index += 1;
            }
            original_index += 1;
            keep
        });

        if self.sessions.is_empty() {
            return previous_len != 0;
        }

        self.main_session = retained_main
            .or(retained_drawer)
            .unwrap_or_else(|| retained_before_main.min(self.sessions.len() - 1));
        self.drawer_session = retained_drawer.filter(|&index| index != self.main_session);
        if self.drawer_session.is_none() && previous_drawer.is_some() {
            let preferred = retained_before_drawer.min(self.sessions.len() - 1);
            self.drawer_session = (0..self.sessions.len())
                .filter(|&index| index != self.main_session)
                .min_by_key(|&index| index.abs_diff(preferred));
        }
        if self.drawer_open && !self.ensure_drawer_session() {
            self.drawer_open = false;
            self.focus = PaneFocus::Main;
        }
        self.sessions.len() != previous_len
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DragState {
    Tab { index: usize },
    Session { tab: usize, index: usize },
    RailResize { anchor_x: u16, anchor_width: u16 },
}

#[derive(Clone, Copy, Debug)]
struct RailClick {
    at: std::time::Instant,
    column: u16,
    row: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShortcutAction {
    Forward,
    Consumed,
    Redraw,
    NewSession,
    NewTab,
}

#[derive(Debug, Default)]
struct ShortcutHints {
    option_keys: u8,
    pressed_at: Option<Instant>,
    visible: bool,
}

impl ShortcutHints {
    fn handle_option_key(&mut self, key: KeyEvent, now: Instant) -> Option<ShortcutAction> {
        let side = match key.code {
            KeyCode::Modifier(ModifierKeyCode::LeftAlt) => 1,
            KeyCode::Modifier(ModifierKeyCode::RightAlt) => 2,
            _ => return None,
        };

        match key.kind {
            KeyEventKind::Press => {
                if self.option_keys == 0 {
                    self.pressed_at = Some(now);
                }
                self.option_keys |= side;
                Some(ShortcutAction::Consumed)
            }
            KeyEventKind::Release => {
                self.option_keys &= !side;
                if self.option_keys != 0 {
                    return Some(ShortcutAction::Consumed);
                }
                self.pressed_at = None;
                let redraw = self.visible;
                self.visible = false;
                Some(if redraw {
                    ShortcutAction::Redraw
                } else {
                    ShortcutAction::Consumed
                })
            }
            KeyEventKind::Repeat => Some(ShortcutAction::Consumed),
        }
    }

    fn deadline(&self) -> Option<Instant> {
        (!self.visible && self.option_keys != 0)
            .then(|| self.pressed_at.map(|started| started + SHORTCUT_HINT_DELAY))
            .flatten()
    }

    fn update(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.visible = true;
            return true;
        }
        false
    }

    fn clear(&mut self) -> bool {
        self.option_keys = 0;
        self.pressed_at = None;
        std::mem::take(&mut self.visible)
    }
}
pub(crate) struct App {
    pub(crate) tabs: Vec<Tab>,
    pub(crate) active_tab: usize,
    next_tab_number: usize,
    next_session_id: u64,
    events: EventSender,
    should_quit: bool,
    processes: ProcessTracker,
    drag: Option<DragState>,
    last_rail_click: Option<RailClick>,
    shortcut_hints: ShortcutHints,
    terminal_focused: bool,
}

impl App {
    pub(crate) fn new(size: ViewportSize, events: EventSender) -> io::Result<Self> {
        let mut app = Self {
            tabs: Vec::new(),
            active_tab: 0,
            next_tab_number: 1,
            next_session_id: 1,
            events,
            should_quit: false,
            processes: ProcessTracker::new(),
            drag: None,
            last_rail_click: None,
            shortcut_hints: ShortcutHints::default(),
            terminal_focused: true,
        };
        app.add_tab(size)?;
        Ok(app)
    }

    pub(crate) fn active_tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }
    #[cfg(test)]
    fn active_tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    pub(crate) fn focused_session_mut(&mut self) -> &mut Session {
        let tab = &mut self.tabs[self.active_tab];
        let index = match (tab.focus, tab.drawer_open, tab.drawer_session) {
            (PaneFocus::Drawer, true, Some(index)) => index,
            _ => tab.main_session,
        };
        &mut tab.sessions[index]
    }

    pub(crate) fn handle_attention_requested(&self, id: SessionId, now: Instant) -> bool {
        for (tab_index, tab) in self.tabs.iter().enumerate() {
            let Some(session_index) = tab.sessions.iter().position(|session| session.id() == id)
            else {
                continue;
            };
            let occasions = tab.sessions[session_index].take_pending_attention();
            if occasions.is_empty() {
                return false;
            }

            let visible = tab_index == self.active_tab
                && (session_index == tab.main_session
                    || (tab.drawer_open && tab.drawer_session == Some(session_index)));
            let selected = tab_index == self.active_tab
                && session_index == tab.focused_session_index()
                && self.terminal_focused;
            let should_mark = !selected
                && (occasions.contains(Occasion::Always)
                    || (occasions.contains(Occasion::Unfocused) && !selected)
                    || (occasions.contains(Occasion::Invisible) && !visible));

            if should_mark {
                tab.sessions[session_index].mark_attention(now);
            }
            return should_mark;
        }
        false
    }

    pub(crate) fn set_terminal_focused(&mut self, focused: bool, now: Instant) -> bool {
        if self.terminal_focused == focused {
            return false;
        }
        self.terminal_focused = focused;
        if focused {
            for tab in &self.tabs {
                for session in &tab.sessions {
                    session.restart_attention_animation(now);
                }
            }
        }
        true
    }

    pub(crate) const fn terminal_focused(&self) -> bool {
        self.terminal_focused
    }

    pub(crate) fn has_attention(&self) -> bool {
        self.tabs.iter().any(|tab| tab.attention_since().is_some())
    }

    pub(crate) fn handle_shortcut_key(&mut self, key: KeyEvent, now: Instant) -> ShortcutAction {
        if let Some(action) = self.shortcut_hints.handle_option_key(key, now) {
            return action;
        }
        if !key.modifiers.contains(KeyModifiers::ALT) {
            return ShortcutAction::Forward;
        }

        let KeyCode::Char(character) = key.code else {
            return ShortcutAction::Forward;
        };
        let character = character.to_ascii_lowercase();
        if character == 'n' {
            if key.kind != KeyEventKind::Press {
                return ShortcutAction::Consumed;
            }
            return if key.modifiers.contains(KeyModifiers::SHIFT)
                || matches!(key.code, KeyCode::Char(character) if character.is_ascii_uppercase())
            {
                ShortcutAction::NewTab
            } else {
                ShortcutAction::NewSession
            };
        }
        if character == 't' {
            if key.kind != KeyEventKind::Press {
                return ShortcutAction::Consumed;
            }
            let was_visible = self.drawer_is_visible();
            self.toggle_drawer();
            return if self.drawer_is_visible() != was_visible {
                ShortcutAction::Redraw
            } else {
                ShortcutAction::Consumed
            };
        }
        let target = match character {
            tab @ '1'..='9' => Some((true, tab as usize - '1' as usize)),
            session => rail_shortcut_index(session).map(|index| (false, index)),
        };
        let Some((tab_shortcut, index)) = target else {
            return ShortcutAction::Forward;
        };
        if key.kind != KeyEventKind::Press {
            return ShortcutAction::Consumed;
        }

        let changed = if tab_shortcut {
            self.select_tab_shortcut(index)
        } else {
            self.select_session_shortcut(index)
        };
        if changed {
            ShortcutAction::Redraw
        } else {
            ShortcutAction::Consumed
        }
    }

    pub(crate) const fn shortcut_hints_visible(&self) -> bool {
        self.shortcut_hints.visible
    }

    pub(crate) fn shortcut_hint_deadline(&self) -> Option<Instant> {
        self.shortcut_hints.deadline()
    }

    pub(crate) fn update_shortcut_hints(&mut self, now: Instant) -> bool {
        self.shortcut_hints.update(now)
    }

    pub(crate) fn clear_shortcut_hints(&mut self) -> bool {
        self.shortcut_hints.clear()
    }

    fn select_tab_shortcut(&mut self, index: usize) -> bool {
        self.select_tab(index)
    }

    fn select_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        let changed = index != self.active_tab;
        self.active_tab = index;
        let acknowledged = self.tabs[index].clear_focused_attention();
        self.drag = None;
        self.last_rail_click = None;
        changed || acknowledged
    }

    fn select_session_shortcut(&mut self, index: usize) -> bool {
        let tab = &mut self.tabs[self.active_tab];
        if index >= tab.sessions.len() {
            return false;
        }
        let before = (tab.main_session, tab.drawer_session, tab.focus);
        let acknowledged = tab.sessions[index].attention_since().is_some();
        if tab.drawer_open {
            tab.select_drawer(index);
        } else {
            tab.select_main(index);
        }
        self.drag = None;
        self.last_rail_click = None;
        before != (tab.main_session, tab.drawer_session, tab.focus) || acknowledged
    }

    pub(crate) fn is_visible_session(&self, id: SessionId) -> bool {
        let Some(tab) = self.tabs.get(self.active_tab) else {
            return false;
        };
        tab.sessions[tab.main_session].id() == id
            || (tab.drawer_open
                && tab
                    .drawer_session
                    .is_some_and(|index| tab.sessions[index].id() == id))
    }

    pub(crate) fn begin_visible_render(&self) {
        let tab = self.active_tab();
        tab.sessions[tab.main_session].begin_render();
        if tab.drawer_open
            && let Some(index) = tab.drawer_session
        {
            tab.sessions[index].begin_render();
        }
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

    pub(crate) fn drawer_width(&self, screen_width: u16) -> u16 {
        self.active_tab().drawer_width.clamp(
            MIN_PANE_WIDTH.min(maximum_drawer_width(screen_width)),
            maximum_drawer_width(screen_width),
        )
    }

    pub(crate) fn drawer_is_visible(&self) -> bool {
        let tab = self.active_tab();
        tab.drawer_open && tab.drawer_session.is_some()
    }

    pub(crate) fn add_tab(&mut self, size: ViewportSize) -> io::Result<()> {
        let id = self.take_session_id();
        let tab = Tab::new(self.next_tab_number, id, size, self.events.clone())?;
        self.next_tab_number += 1;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        Ok(())
    }

    pub(crate) fn add_session(&mut self, size: ViewportSize) -> io::Result<()> {
        let id = self.take_session_id();
        let events = self.events.clone();
        let tab = &mut self.tabs[self.active_tab];
        let previous_main = tab.main_session;
        tab.sessions.push(Session::spawn(id, size, events)?);
        let index = tab.sessions.len() - 1;
        if tab.drawer_open {
            tab.select_drawer(index);
        } else {
            if tab.drawer_session.is_none() {
                tab.drawer_session = Some(previous_main);
            }
            tab.select_main(index);
        }
        Ok(())
    }

    fn take_session_id(&mut self) -> SessionId {
        let id = SessionId::new(self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1);
        id
    }

    pub(crate) fn resize(&self, main_size: ViewportSize, drawer_size: ViewportSize) {
        let tab = self.active_tab();
        let _ = tab.sessions[tab.main_session].resize(main_size);
        if tab.drawer_open
            && let Some(index) = tab.drawer_session
        {
            let _ = tab.sessions[index].resize(drawer_size);
        }
    }

    pub(crate) fn refresh_process_icons(&mut self) -> bool {
        #[cfg(windows)]
        self.processes.set_roots(
            self.tabs
                .iter()
                .flat_map(|tab| &tab.sessions)
                .filter_map(Session::root_process_id)
                .collect(),
        );
        if !self.processes.refresh() {
            return false;
        }
        let mut changed = false;
        let processes = &self.processes;
        for session in self.tabs.iter_mut().flat_map(Tab::sessions_mut) {
            #[cfg(unix)]
            let application = session
                .foreground_process_group()
                .and_then(|group| processes.application_in_group(group));
            #[cfg(not(unix))]
            let application = session
                .root_process_id()
                .and_then(|root| processes.application_below(root));
            if let Some(application) = application {
                changed |= session.update_application(application);
            }
        }
        changed
    }

    pub(crate) fn remove_exited_sessions(&mut self) -> bool {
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
        let changed = removed_session || self.tabs.len() != previous_tab_count;

        if changed {
            self.drag = None;
        }
        if self.tabs.is_empty() {
            self.active_tab = 0;
            self.should_quit = true;
        } else {
            self.active_tab = retained_active_tab
                .unwrap_or_else(|| retained_before_active.min(self.tabs.len() - 1));
        }
        changed
    }

    pub(crate) fn handle_mouse(
        &mut self,
        mouse: MouseEvent,
        targets: &[HitTarget],
        main_size: ViewportSize,
        drawer_size: ViewportSize,
        screen_width: u16,
    ) -> io::Result<()> {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                self.last_rail_click = None;
                self.scroll(mouse.column, mouse.row, targets, false);
                return Ok(());
            }
            MouseEventKind::ScrollDown => {
                self.last_rail_click = None;
                self.scroll(mouse.column, mouse.row, targets, true);
                return Ok(());
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag = None;
                return Ok(());
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                self.drag_to(mouse.column, mouse.row, targets, screen_width);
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
                self.select_tab(index);
                self.drag = Some(DragState::Tab { index });
            }
            Some(HitTarget::Session { index, .. }) if index < self.active_tab().sessions.len() => {
                self.last_rail_click = None;
                let tab = &mut self.tabs[self.active_tab];
                if tab.drawer_open {
                    tab.select_drawer(index);
                } else {
                    tab.select_main(index);
                }
                self.drag = Some(DragState::Session {
                    tab: self.active_tab,
                    index,
                });
            }
            Some(HitTarget::MainPane { .. }) => {
                self.last_rail_click = None;
                let tab = &mut self.tabs[self.active_tab];
                tab.focus = PaneFocus::Main;
                tab.sessions[tab.main_session].clear_attention();
            }
            Some(HitTarget::DrawerPane { .. }) if self.drawer_is_visible() => {
                self.last_rail_click = None;
                let tab = &mut self.tabs[self.active_tab];
                tab.focus = PaneFocus::Drawer;
                if let Some(index) = tab.drawer_session {
                    tab.sessions[index].clear_attention();
                }
            }
            Some(HitTarget::SessionRail { .. }) => {
                self.begin_rail_interaction(mouse, screen_width);
            }
            Some(HitTarget::NewTab { .. }) => {
                self.last_rail_click = None;
                self.add_tab(main_size)?;
            }
            Some(HitTarget::NewSession { .. }) => {
                self.last_rail_click = None;
                let size = if self.drawer_is_visible() {
                    drawer_size
                } else {
                    main_size
                };
                self.add_session(size)?;
            }
            _ => {
                self.last_rail_click = None;
            }
        }
        Ok(())
    }

    fn begin_rail_interaction(&mut self, mouse: MouseEvent, screen_width: u16) {
        let now = std::time::Instant::now();
        let double_click = self.last_rail_click.take().is_some_and(|previous| {
            now.duration_since(previous.at) <= DOUBLE_CLICK_INTERVAL
                && mouse.column.abs_diff(previous.column) <= 1
                && mouse.row.abs_diff(previous.row) <= 1
        });
        if double_click {
            self.toggle_drawer();
            return;
        }

        self.last_rail_click = Some(RailClick {
            at: now,
            column: mouse.column,
            row: mouse.row,
        });
        if !self.drawer_is_visible() {
            return;
        }
        self.drag = Some(DragState::RailResize {
            anchor_x: mouse.column,
            anchor_width: self.drawer_width(screen_width),
        });
    }

    fn toggle_drawer(&mut self) {
        let tab = &mut self.tabs[self.active_tab];
        if tab.drawer_open {
            tab.drawer_open = false;
            tab.focus = PaneFocus::Main;
        } else if tab.ensure_drawer_session() {
            tab.drawer_open = true;
            tab.focus = PaneFocus::Drawer;
        }
    }

    fn drag_to(&mut self, x: u16, y: u16, targets: &[HitTarget], screen_width: u16) {
        self.last_rail_click = None;
        if let Some(DragState::RailResize {
            anchor_x,
            anchor_width,
        }) = self.drag
        {
            if self.active_tab().sessions.len() < 2 {
                return;
            }
            let maximum = maximum_drawer_width(screen_width);
            let minimum = MIN_PANE_WIDTH.min(maximum);
            let width = i32::from(anchor_width) + i32::from(anchor_x) - i32::from(x);
            let tab = &mut self.tabs[self.active_tab];
            if !tab.ensure_drawer_session() {
                return;
            }
            tab.drawer_width = u16::try_from(width.clamp(i32::from(minimum), i32::from(maximum)))
                .expect("clamped drawer width fits u16");
            debug_assert!(tab.drawer_open);
            tab.focus = PaneFocus::Drawer;
            return;
        }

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
                let tab = &mut self.tabs[tab];
                if index != destination {
                    let session = tab.sessions.remove(index);
                    tab.sessions.insert(destination, session);
                    tab.main_session = remap_moved_index(tab.main_session, index, destination);
                    tab.drawer_session = tab
                        .drawer_session
                        .map(|selected| remap_moved_index(selected, index, destination));
                }
                self.drag = Some(DragState::Session {
                    tab: self.active_tab,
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
            let current = tab.selected_rail_session();
            let excluded = tab.drawer_open.then_some(tab.main_session);
            let next = if forward {
                (current.saturating_add(1)..tab.sessions.len())
                    .find(|index| Some(*index) != excluded)
            } else {
                (0..current).rev().find(|index| Some(*index) != excluded)
            };
            if let Some(index) = next {
                if tab.drawer_open {
                    tab.select_drawer(index);
                } else {
                    tab.select_main(index);
                }
            }
        }
    }

    pub(crate) const fn should_quit(&self) -> bool {
        self.should_quit
    }
}
const fn remap_moved_index(current: usize, source: usize, destination: usize) -> usize {
    if current == source {
        destination
    } else if source < destination && current > source && current <= destination {
        current - 1
    } else if destination < source && current >= destination && current < source {
        current + 1
    } else {
        current
    }
}

const fn maximum_drawer_width(screen_width: u16) -> u16 {
    screen_width
        .saturating_sub(RAIL_WIDTH)
        .saturating_sub(MIN_PANE_WIDTH)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use ratatui::{
        crossterm::event::{KeyEvent, ModifierKeyCode},
        layout::Rect,
    };

    const MAIN_SIZE: ViewportSize = ViewportSize::new(24, 60);
    const DRAWER_SIZE: ViewportSize = ViewportSize::new(24, 35);
    #[test]
    fn option_number_switches_tabs_by_visible_position() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        app.add_tab(MAIN_SIZE).expect("spawn second tab");
        app.add_tab(MAIN_SIZE).expect("spawn third tab");
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('1'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 0);
        assert_eq!(
            app.handle_shortcut_key(option_character('3'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 2);
        assert_eq!(
            app.handle_shortcut_key(option_character('9'), now),
            ShortcutAction::Consumed
        );
        assert_eq!(app.active_tab, 2);
    }

    #[test]
    fn option_n_is_reserved_for_shell_and_tab_creation() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('n'), now),
            ShortcutAction::NewSession
        );
        assert_eq!(
            app.handle_shortcut_key(option_character('N'), now),
            ShortcutAction::NewTab
        );
        assert_eq!(
            app.handle_shortcut_key(
                KeyEvent::new_with_kind(
                    KeyCode::Char('n'),
                    KeyModifiers::ALT | KeyModifiers::SHIFT,
                    KeyEventKind::Press,
                ),
                now,
            ),
            ShortcutAction::NewTab
        );
    }

    #[test]
    fn rail_shortcut_positions_skip_reserved_n_and_t() {
        assert_eq!(rail_shortcut_index('m'), Some(12));
        assert_eq!(rail_shortcut_index('n'), None);
        assert_eq!(rail_shortcut_index('o'), Some(13));
        assert_eq!(rail_shortcut_index('s'), Some(17));
        assert_eq!(rail_shortcut_index('t'), None);
        assert_eq!(rail_shortcut_index('u'), Some(18));
    }

    #[test]
    fn option_t_toggles_the_active_tabs_drawer() {
        let mut app = app_with_three_shells();
        let now = Instant::now();
        assert!(!app.drawer_is_visible());

        assert_eq!(
            app.handle_shortcut_key(option_character('t'), now),
            ShortcutAction::Redraw
        );
        assert!(app.drawer_is_visible());
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);

        assert_eq!(
            app.handle_shortcut_key(option_character('T'), now),
            ShortcutAction::Redraw
        );
        assert!(!app.drawer_is_visible());
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
    }

    #[test]
    fn option_t_is_consumed_when_no_drawer_shell_exists() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        assert_eq!(
            app.handle_shortcut_key(option_character('t'), Instant::now()),
            ShortcutAction::Consumed
        );
        assert!(!app.drawer_is_visible());
    }

    #[test]
    fn option_letter_switches_the_active_tabs_rail_selection() {
        let mut app = app_with_three_shells();
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('a'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 0);

        app.active_tab_mut().drawer_open = true;
        assert_eq!(
            app.handle_shortcut_key(option_character('C'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 2);
        assert_eq!(app.active_tab().drawer_session, Some(0));
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
    }

    #[test]
    fn option_letter_for_the_main_shell_swaps_the_open_panes() {
        let mut app = app_with_three_shells();
        let now = Instant::now();
        app.active_tab_mut().drawer_open = true;
        let previous_main = app.active_tab().main_session;
        let previous_drawer = app.active_tab().drawer_session.unwrap();
        let main = Arc::clone(&app.active_tab().sessions[previous_main].parser);

        assert_eq!(
            app.handle_shortcut_key(option_character('c'), now),
            ShortcutAction::Redraw
        );

        assert_eq!(app.active_tab().main_session, previous_drawer);
        assert_eq!(app.active_tab().drawer_session, Some(previous_main));
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);
        assert!(Arc::ptr_eq(&app.focused_session_mut().parser, &main));
    }

    #[test]
    fn holding_option_reveals_hints_after_the_delay() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        let started = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_modifier(KeyEventKind::Press), started),
            ShortcutAction::Consumed
        );
        assert_eq!(
            app.shortcut_hint_deadline(),
            Some(started + SHORTCUT_HINT_DELAY)
        );
        assert!(
            !app.update_shortcut_hints(started + SHORTCUT_HINT_DELAY - Duration::from_nanos(1))
        );
        assert!(!app.shortcut_hints_visible());

        assert!(app.update_shortcut_hints(started + SHORTCUT_HINT_DELAY));
        assert!(app.shortcut_hints_visible());
        assert_eq!(
            app.handle_shortcut_key(
                option_modifier(KeyEventKind::Release),
                started + SHORTCUT_HINT_DELAY,
            ),
            ShortcutAction::Redraw
        );
        assert!(!app.shortcut_hints_visible());
        assert_eq!(app.shortcut_hint_deadline(), None);
    }

    #[test]
    fn creating_a_shell_while_closed_selects_it_as_the_main_shell() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        let first = Arc::clone(&app.active_tab().sessions[0].parser);
        app.add_session(MAIN_SIZE).expect("spawn second shell");

        assert!(!app.drawer_is_visible());
        assert_eq!(app.active_tab().main_session, 1);
        assert_eq!(app.active_tab().drawer_session, Some(0));
        assert!(Arc::ptr_eq(&app.active_tab().sessions[0].parser, &first));
    }

    #[test]
    fn clicking_a_rail_icon_while_closed_switches_the_main_shell() {
        let mut app = app_with_three_shells();
        let first = Arc::clone(&app.active_tab().sessions[0].parser);
        let targets = session_targets();

        click(&mut app, &targets, 97, 1);

        assert!(!app.drawer_is_visible());
        assert_eq!(app.active_tab().main_session, 0);
        assert!(Arc::ptr_eq(&app.focused_session_mut().parser, &first));
    }

    #[test]
    fn clicking_a_rail_icon_while_open_switches_only_the_drawer_shell() {
        let mut app = app_with_three_shells();
        let targets = session_targets();
        let main = Arc::clone(&app.active_tab().sessions[2].parser);
        app.active_tab_mut().drawer_open = true;
        app.active_tab_mut().focus = PaneFocus::Drawer;

        click(&mut app, &targets, 97, 4);

        assert_eq!(app.active_tab().main_session, 2);
        assert_eq!(app.active_tab().drawer_session, Some(1));
        assert!(Arc::ptr_eq(
            &app.active_tab().sessions[app.active_tab().main_session].parser,
            &main
        ));
        assert!(app.drawer_is_visible());
    }

    #[test]
    fn clicking_the_main_shell_icon_while_open_swaps_the_main_and_drawer_shells() {
        let mut app = app_with_three_shells();
        let targets = session_targets();
        app.active_tab_mut().drawer_open = true;
        let previous_main = app.active_tab().main_session;
        let previous_drawer = app.active_tab().drawer_session.unwrap();
        let main = Arc::clone(&app.active_tab().sessions[previous_main].parser);
        let drawer = Arc::clone(&app.active_tab().sessions[previous_drawer].parser);

        click(&mut app, &targets, 97, 7);

        assert_eq!(app.active_tab().main_session, previous_drawer);
        assert_eq!(app.active_tab().drawer_session, Some(previous_main));
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);
        assert!(Arc::ptr_eq(
            &app.active_tab().sessions[app.active_tab().main_session].parser,
            &drawer
        ));
        assert!(Arc::ptr_eq(
            &app.active_tab().sessions[app.active_tab().drawer_session.unwrap()].parser,
            &main
        ));
    }

    #[test]
    fn clicking_the_drawer_shell_icon_while_open_swaps_the_main_and_drawer_shells() {
        let mut app = app_with_three_shells();
        let targets = session_targets();
        app.active_tab_mut().drawer_open = true;
        let previous_main = app.active_tab().main_session;
        let previous_drawer = app.active_tab().drawer_session.unwrap();
        let main = Arc::clone(&app.active_tab().sessions[previous_main].parser);
        let drawer = Arc::clone(&app.active_tab().sessions[previous_drawer].parser);

        click(&mut app, &targets, 97, 1);

        assert_eq!(app.active_tab().main_session, previous_drawer);
        assert_eq!(app.active_tab().drawer_session, Some(previous_main));
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
        assert!(Arc::ptr_eq(&app.focused_session_mut().parser, &drawer));
        assert!(Arc::ptr_eq(
            &app.active_tab().sessions[app.active_tab().drawer_session.unwrap()].parser,
            &main
        ));
    }

    #[test]
    fn clicking_each_pane_routes_input_focus_to_its_shell() {
        let mut app = app_with_three_shells();
        app.active_tab_mut().drawer_open = true;
        app.active_tab_mut().focus = PaneFocus::Drawer;
        let main_index = app.active_tab().main_session;
        let drawer_index = app.active_tab().drawer_session.unwrap();
        let main = Arc::clone(&app.active_tab().sessions[main_index].parser);
        let drawer = Arc::clone(&app.active_tab().sessions[drawer_index].parser);
        let targets = [
            HitTarget::MainPane {
                area: Rect::new(0, 0, 55, 24),
            },
            HitTarget::DrawerPane {
                area: Rect::new(60, 0, 40, 24),
            },
        ];

        click(&mut app, &targets, 10, 10);
        assert!(Arc::ptr_eq(&app.focused_session_mut().parser, &main));
        click(&mut app, &targets, 70, 10);
        assert!(Arc::ptr_eq(&app.focused_session_mut().parser, &drawer));
    }

    #[test]
    fn exiting_the_main_shell_promotes_a_remaining_shell() {
        let mut app = app_with_three_shells();
        app.active_tab_mut().drawer_open = true;
        let exiting = app.active_tab().main_session;
        app.active_tab_mut().sessions[exiting].mark_finished();

        app.remove_exited_sessions();

        assert_eq!(app.tabs.len(), 1);
        assert_eq!(app.active_tab().sessions.len(), 2);
        assert!(app.active_tab().main_session < 2);
        assert_ne!(
            app.active_tab().drawer_session,
            Some(app.active_tab().main_session)
        );
        assert!(!app.should_quit());
    }

    #[test]
    fn a_tab_closes_only_after_all_of_its_shells_exit() {
        let mut app = app_with_three_shells();
        for session in &mut app.active_tab_mut().sessions {
            session.mark_finished();
        }

        app.remove_exited_sessions();

        assert!(app.tabs.is_empty());
        assert!(app.should_quit());
    }

    #[test]
    fn each_tab_preserves_contextual_shell_and_drawer_state() {
        let mut app = app_with_three_shells();
        app.active_tab_mut().drawer_open = true;
        app.active_tab_mut().drawer_width = 33;
        app.active_tab_mut().select_drawer(1);
        app.add_tab(MAIN_SIZE).expect("spawn second tab");

        assert!(!app.drawer_is_visible());
        assert_eq!(app.active_tab().sessions.len(), 1);

        app.active_tab = 0;
        assert!(app.drawer_is_visible());
        assert_eq!(app.drawer_width(100), 33);
        assert_eq!(app.active_tab().main_session, 2);
        assert_eq!(app.active_tab().drawer_session, Some(1));
    }

    #[test]
    fn double_clicking_the_rail_toggles_the_drawer() {
        let mut app = app_with_three_shells();
        let targets = [HitTarget::SessionRail {
            area: Rect::new(95, 12, 5, 9),
        }];

        click(&mut app, &targets, 97, 13);
        click(&mut app, &targets, 97, 13);
        assert!(app.drawer_is_visible());

        app.last_rail_click = None;
        let open_targets = [HitTarget::SessionRail {
            area: Rect::new(55, 12, 5, 9),
        }];
        click(&mut app, &open_targets, 57, 13);
        click(&mut app, &open_targets, 57, 13);
        assert!(!app.drawer_is_visible());
    }

    #[test]
    fn dragging_the_closed_rail_does_not_open_the_drawer() {
        let mut app = app_with_three_shells();
        let targets = [HitTarget::SessionRail {
            area: Rect::new(95, 12, 5, 9),
        }];
        let initial_width = app.drawer_width(100);

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 97, 13),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();
        app.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 87, 13),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();

        assert!(!app.drawer_is_visible());
        assert_eq!(app.drawer_width(100), initial_width);
        assert!(app.drag.is_none());
        assert!(app.last_rail_click.is_none());
    }

    #[test]
    fn dragging_the_relocated_rail_updates_before_mouse_release() {
        let mut app = app_with_three_shells();
        app.active_tab_mut().drawer_open = true;
        let targets = [HitTarget::SessionRail {
            area: Rect::new(55, 12, 5, 9),
        }];

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 57, 13),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();
        app.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 52, 13),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();
        assert_eq!(app.drawer_width(100), 45);

        app.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 47, 13),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();
        assert_eq!(app.drawer_width(100), 50);
        assert_eq!(RAIL_WIDTH, 5);
    }

    #[test]
    fn dragging_a_rail_icon_remaps_both_shell_selections() {
        let mut app = app_with_three_shells();
        let selected = Arc::clone(&app.active_tab().sessions[2].parser);
        let targets = session_targets();

        app.handle_mouse(
            mouse(MouseEventKind::Down(MouseButton::Left), 97, 7),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();
        app.handle_mouse(
            mouse(MouseEventKind::Drag(MouseButton::Left), 97, 1),
            &targets,
            MAIN_SIZE,
            DRAWER_SIZE,
            100,
        )
        .unwrap();

        assert_eq!(app.active_tab().main_session, 0);
        assert_eq!(app.active_tab().drawer_session, Some(1));
        assert!(Arc::ptr_eq(&app.active_tab().sessions[0].parser, &selected));
    }

    fn app_with_three_shells() -> App {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        app.add_session(MAIN_SIZE).expect("spawn second shell");
        app.add_session(MAIN_SIZE).expect("spawn third shell");
        app
    }

    fn session_targets() -> [HitTarget; 3] {
        [
            HitTarget::Session {
                index: 0,
                area: Rect::new(95, 0, 5, 3),
            },
            HitTarget::Session {
                index: 1,
                area: Rect::new(95, 3, 5, 3),
            },
            HitTarget::Session {
                index: 2,
                area: Rect::new(95, 6, 5, 3),
            },
        ]
    }

    #[test]
    fn selected_focused_session_does_not_mark_attention() {
        let app = App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        let session = &app.active_tab().sessions[0];
        let id = session.id();
        session.request_attention(Occasion::Always);

        assert!(!app.handle_attention_requested(id, Instant::now()));
        assert_eq!(session.attention_since(), None);
    }

    #[test]
    fn inactive_session_marks_its_tab_until_selected() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        let source = app.tabs[0].sessions[0].id();
        app.add_tab(MAIN_SIZE).expect("spawn second tab");
        let now = Instant::now();
        app.tabs[0].sessions[0].request_attention(Occasion::Always);

        assert!(app.handle_attention_requested(source, now));
        assert_eq!(app.tabs[0].attention_since(), Some(now));
        assert!(app.select_tab(0));
        assert_eq!(app.tabs[0].attention_since(), None);
    }

    #[test]
    fn unfocused_occasion_marks_selected_session_after_window_focus_loss() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        let source = app.active_tab().sessions[0].id();
        let now = Instant::now();
        assert!(app.set_terminal_focused(false, now));
        app.active_tab().sessions[0].request_attention(Occasion::Unfocused);

        assert!(app.handle_attention_requested(source, now));
        assert_eq!(app.active_tab().attention_since(), Some(now));
    }

    #[test]
    fn selecting_a_tab_only_acknowledges_its_focused_session() {
        let mut app = app_with_three_shells();
        let source = app.tabs[0].sessions[0].id();
        app.add_tab(MAIN_SIZE).expect("spawn second tab");
        let now = Instant::now();
        app.tabs[0].sessions[0].request_attention(Occasion::Always);
        assert!(app.handle_attention_requested(source, now));

        assert!(app.select_tab(0));
        assert_eq!(app.tabs[0].sessions[0].attention_since(), Some(now));
        assert!(app.select_session_shortcut(0));
        assert_eq!(app.tabs[0].sessions[0].attention_since(), None);
        assert_eq!(app.tabs[0].attention_since(), None);
    }

    #[test]
    fn real_background_session_notification_marks_attention() {
        let (mut queue, events) = crate::runtime::EventQueue::new();
        let mut app = App::new(MAIN_SIZE, events).expect("spawn initial shell");
        app.add_session(MAIN_SIZE)
            .expect("spawn notification shell");
        let source = app.active_tab().main_session;
        let source_id = app.active_tab().sessions[source].id();
        assert!(app.select_session_shortcut(0));
        app.active_tab().sessions[source]
            .write(b"printf '\\033]9;APP_PTY\\007'\r".to_vec())
            .expect("write notification command");

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline
            && app.active_tab().sessions[source]
                .attention_since()
                .is_none()
        {
            let timeout = deadline.saturating_duration_since(Instant::now());
            let Some(event) = queue.recv_timeout(timeout).expect("receive app event") else {
                break;
            };
            if let crate::runtime::AppEvent::AttentionRequested(id) = event {
                app.handle_attention_requested(id, Instant::now());
            }
        }

        assert_eq!(source_id, app.active_tab().sessions[source].id());
        assert!(
            app.active_tab().sessions[source]
                .attention_since()
                .is_some()
        );
    }
    fn option_character(character: char) -> KeyEvent {
        KeyEvent::new_with_kind(
            KeyCode::Char(character),
            KeyModifiers::ALT,
            KeyEventKind::Press,
        )
    }

    fn option_modifier(kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(
            KeyCode::Modifier(ModifierKeyCode::LeftAlt),
            KeyModifiers::ALT,
            kind,
        )
    }

    fn click(app: &mut App, targets: &[HitTarget], column: u16, row: u16) {
        for kind in [
            MouseEventKind::Down(MouseButton::Left),
            MouseEventKind::Up(MouseButton::Left),
        ] {
            app.handle_mouse(
                mouse(kind, column, row),
                targets,
                MAIN_SIZE,
                DRAWER_SIZE,
                100,
            )
            .unwrap();
        }
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }
}
