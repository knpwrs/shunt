use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode, MouseButton, MouseEvent,
    MouseEventKind,
};

use crate::{
    config::{Config, Theme},
    keys::{Action, Bindings, Command},
    notifications::Occasion,
    picker::{PaneCandidate, PanePicker, PanePlacement, Selection},
    process::ProcessTracker,
    runtime::EventSender,
    session::{Session, SessionId, ShellStart, ViewportSize},
    ui::{HitTarget, contains},
};

pub(crate) const RAIL_WIDTH: u16 = 5;
/// Lines a notch of the wheel moves a pane through its history.
const SCROLL_LINES: usize = 3;
const DEFAULT_DRAWER_WIDTH: u16 = 40;
const MIN_PANE_WIDTH: u16 = 20;
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(400);
const SHORTCUT_HINT_DELAY: Duration = Duration::from_millis(350);

fn adjacent_index(current: usize, len: usize, down: bool) -> usize {
    if down {
        (current + 1) % len
    } else if current == 0 {
        len - 1
    } else {
        current - 1
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PaneFocus {
    Main,
    Drawer,
}

/// A tab rename in progress. While one is open every key belongs to it rather than to the focused
/// shell, so it has to be checked before any other shortcut.
#[derive(Clone, Debug)]
struct TabRename {
    tab: usize,
    buffer: String,
}

/// A pane rename in progress. The pane is held by id rather than by position, because a shell
/// exiting elsewhere renumbers the rail under an open editor.
#[derive(Clone, Debug)]
struct PaneRename {
    session: SessionId,
    buffer: String,
}

/// What a key means to a one-line editor. The two renames read their keys the same way, so they
/// share this rather than each spelling out the same match.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LineEdit {
    Insert(char),
    Delete,
    Clear,
    Commit,
    Cancel,
    Ignore,
}

fn line_edit(key: KeyEvent) -> LineEdit {
    if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
        return LineEdit::Ignore;
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => LineEdit::Cancel,
        KeyCode::Enter => LineEdit::Commit,
        KeyCode::Backspace => LineEdit::Delete,
        // Ctrl-U clears the line, as it does at a shell prompt, which is the quickest way to
        // replace what the editor was seeded with rather than back over it.
        KeyCode::Char('u') if control => LineEdit::Clear,
        KeyCode::Char(character) if !control && !key.modifiers.contains(KeyModifiers::ALT) => {
            LineEdit::Insert(character)
        }
        _ => LineEdit::Ignore,
    }
}

/// Applies an edit to a buffer, reporting whether anything changed on screen.
fn apply_line_edit(buffer: &mut String, edit: LineEdit) -> bool {
    match edit {
        LineEdit::Insert(character) => {
            buffer.push(character);
            true
        }
        LineEdit::Delete => buffer.pop().is_some(),
        LineEdit::Clear => {
            let had_text = !buffer.is_empty();
            buffer.clear();
            had_text
        }
        LineEdit::Commit | LineEdit::Cancel | LineEdit::Ignore => false,
    }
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
        start: ShellStart,
    ) -> io::Result<Self> {
        let session = Session::spawn(id, size, events, start)?;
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

    /// Where a pane of this tab is showing. Every tab has a main pane; the drawer shows a second
    /// one when it is open, and the rest are running with nothing on screen.
    fn placement_of(&self, index: usize) -> PanePlacement {
        if index == self.main_session {
            PanePlacement::Main
        } else if self.drawer_open && self.drawer_session == Some(index) {
            PanePlacement::Drawer
        } else {
            PanePlacement::Hidden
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
    rename: Option<TabRename>,
    pane_rename: Option<PaneRename>,
    picker: Option<PanePicker>,
    bindings: Bindings,
    pub(crate) theme: Theme,
    /// Lines of history each new pane keeps, from the configuration.
    scrollback: usize,
}

impl App {
    /// Only tests build an App without a configuration; the server always has one.
    #[cfg(test)]
    pub(crate) fn new(size: ViewportSize, events: EventSender) -> io::Result<Self> {
        Self::with_config(size, events, Config::defaults())
    }

    pub(crate) fn with_config(
        size: ViewportSize,
        events: EventSender,
        config: Config,
    ) -> io::Result<Self> {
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
            rename: None,
            pane_rename: None,
            picker: None,
            bindings: config.bindings,
            theme: config.theme,
            scrollback: config.scrollback,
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

    pub(crate) fn focused_session(&self) -> &Session {
        let tab = self.active_tab();
        &tab.sessions[tab.focused_session_index()]
    }

    pub(crate) fn focused_session_mut(&mut self) -> &mut Session {
        let tab = &mut self.tabs[self.active_tab];
        let index = tab.focused_session_index();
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
        // A rename owns the keyboard outright, so it is resolved before the hint tracking and
        // before anything can be forwarded to a shell. The picker owns it the same way.
        if self.rename.is_some() {
            return self.handle_rename_key(key);
        }
        if self.pane_rename.is_some() {
            return self.handle_pane_rename_key(key);
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key, false);
        }
        if let Some(action) = self.shortcut_hints.handle_option_key(key, now) {
            return action;
        }
        if !key.modifiers.contains(KeyModifiers::ALT) {
            return ShortcutAction::Forward;
        }

        if let Some(command) = self.bindings.resolve(&key, false) {
            return self.run_command(command, key.kind);
        }

        // Whatever the bindings did not claim may still belong to the two families that are
        // generated rather than bound: the select modifier with a digit picks a shell from the rail,
        // and with a shifted digit picks a tab.
        if key.modifiers.difference(KeyModifiers::SHIFT) != self.bindings.select_modifier() {
            return ShortcutAction::Forward;
        }
        let KeyCode::Char(character) = key.code else {
            return ShortcutAction::Forward;
        };
        let Some((tab_shortcut, index)) =
            select_target(character, key.modifiers.contains(KeyModifiers::SHIFT))
        else {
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

    /// Runs a bound command. Movement repeats when a key is held; the rest waits for a fresh press,
    /// which is what the hand-written dispatch did before bindings were configurable.
    fn run_command(&mut self, command: Command, kind: KeyEventKind) -> ShortcutAction {
        let Command::Server(action) = command else {
            // Detaching belongs to the client, so the server never acts on it.
            return ShortcutAction::Consumed;
        };
        let repeatable = matches!(
            action,
            Action::TabPrevious
                | Action::TabNext
                | Action::MoveTabLeft
                | Action::MoveTabRight
                | Action::RailNext
                | Action::RailPrevious
                | Action::FocusDrawer
                | Action::FocusMain
        );
        let accepted = if repeatable {
            matches!(kind, KeyEventKind::Press | KeyEventKind::Repeat)
        } else {
            kind == KeyEventKind::Press
        };
        if !accepted {
            return ShortcutAction::Consumed;
        }

        let changed = match action {
            Action::NewShell => return ShortcutAction::NewSession,
            Action::NewTab => return ShortcutAction::NewTab,
            Action::TabPrevious => self.cycle_tabs(false),
            Action::TabNext => self.cycle_tabs(true),
            Action::MoveTabLeft => self.move_active_tab(false),
            Action::MoveTabRight => self.move_active_tab(true),
            Action::RailNext => self.cycle_rail(true),
            Action::RailPrevious => self.cycle_rail(false),
            Action::FocusDrawer => self.focus_drawer(),
            Action::FocusMain => self.focus_main(),
            Action::ToggleDrawer => {
                let was_visible = self.drawer_is_visible();
                self.toggle_drawer();
                self.drawer_is_visible() != was_visible
            }
            Action::RenameTab => self.begin_tab_rename(),
            Action::RenamePane => self.begin_pane_rename(),
            Action::PanePicker => self.toggle_pane_picker(),
        };
        if changed {
            ShortcutAction::Redraw
        } else {
            ShortcutAction::Consumed
        }
    }

    /// Resolves a key pressed after the prefix. The client forwards everything it does not own
    /// itself, so an unbound key lands here and is dropped.
    pub(crate) fn handle_prefix_key(&mut self, key: KeyEvent) -> ShortcutAction {
        if self.rename.is_some() {
            return self.handle_rename_key(key);
        }
        if self.pane_rename.is_some() {
            return self.handle_pane_rename_key(key);
        }
        if self.picker.is_some() {
            return self.handle_picker_key(key, true);
        }
        match self.bindings.resolve(&key, true) {
            Some(command) => self.run_command(command, key.kind),
            None => ShortcutAction::Consumed,
        }
    }

    /// Opens a rename on the active tab, seeded with its current title.
    pub(crate) fn begin_tab_rename(&mut self) -> bool {
        if self.rename.is_some() || self.tabs.is_empty() {
            return false;
        }
        // Holding Option and then renaming would leave the hints painted over the editor.
        self.shortcut_hints.clear();
        self.rename = Some(TabRename {
            tab: self.active_tab,
            buffer: self.tabs[self.active_tab].title.clone(),
        });
        true
    }

    /// The tab being renamed and the text typed so far, for the tab bar to draw.
    pub(crate) fn renaming_tab(&self) -> Option<(usize, &str)> {
        self.rename
            .as_ref()
            .map(|rename| (rename.tab, rename.buffer.as_str()))
    }

    pub(crate) fn cancel_tab_rename(&mut self) -> bool {
        self.rename.take().is_some()
    }

    fn commit_tab_rename(&mut self) -> bool {
        let Some(rename) = self.rename.take() else {
            return false;
        };
        let title = rename.buffer.trim();
        // An empty name would leave a tab with nothing to click on, so it keeps the old one.
        if title.is_empty() {
            return true;
        }
        if let Some(tab) = self.tabs.get_mut(rename.tab) {
            tab.title = title.to_owned();
        }
        true
    }

    /// Every key is consumed while a rename is open; none may reach the focused shell.
    fn handle_rename_key(&mut self, key: KeyEvent) -> ShortcutAction {
        match line_edit(key) {
            LineEdit::Cancel => {
                self.cancel_tab_rename();
                ShortcutAction::Redraw
            }
            LineEdit::Commit => {
                self.commit_tab_rename();
                ShortcutAction::Redraw
            }
            edit => {
                let Some(rename) = self.rename.as_mut() else {
                    return ShortcutAction::Consumed;
                };
                if apply_line_edit(&mut rename.buffer, edit) {
                    ShortcutAction::Redraw
                } else {
                    ShortcutAction::Consumed
                }
            }
        }
    }

    /// Opens the pane picker over everything, or closes it when it is already open, so the binding
    /// that summons it also dismisses it.
    fn toggle_pane_picker(&mut self) -> bool {
        if self.picker.take().is_some() {
            return true;
        }
        // Holding Option and then opening the picker would leave the hints painted under it.
        self.shortcut_hints.clear();
        self.picker = Some(PanePicker::new(self.pane_candidates()));
        true
    }

    pub(crate) fn pane_picker(&self) -> Option<&PanePicker> {
        self.picker.as_ref()
    }

    /// Every pane in the session, described for the picker. Panes are named by what is running in
    /// them rather than by the shell they started as, which is what the rail icons already show.
    fn pane_candidates(&self) -> Vec<PaneCandidate> {
        let focused = (self.active_tab, self.active_tab().focused_session_index());
        self.tabs
            .iter()
            .enumerate()
            .flat_map(|(tab_index, tab)| {
                tab.sessions
                    .iter()
                    .enumerate()
                    .map(move |(index, session)| PaneCandidate {
                        tab: tab_index,
                        session: index,
                        tab_title: tab.title.clone(),
                        label: session.display_name().to_owned(),
                        glyph: session.icon().glyph,
                        color: session.icon().color,
                        placement: tab.placement_of(index),
                        attention: session.attention_since().is_some(),
                        current: (tab_index, index) == focused,
                    })
            })
            .collect()
    }

    /// Closes the picker on whatever it had selected. A tab header goes to that tab and leaves what
    /// it is showing alone; a pane goes to the pane. A query that matched nothing simply closes.
    fn activate_selection(&mut self) -> bool {
        let Some(picker) = self.picker.take() else {
            return false;
        };
        let Some(selection) = picker.selection() else {
            return true;
        };
        match selection {
            Selection::Tab(tab) => {
                self.select_tab(tab);
            }
            Selection::Pane { tab, session } => {
                self.activate_pane(tab, session);
            }
        }
        true
    }

    /// Goes to a pane, wherever it is. The tab always changes to the one that owns it. A pane that
    /// is already on screen keeps the place it has, and a hidden one opens in the drawer rather
    /// than displacing whatever the main pane is showing.
    fn activate_pane(&mut self, tab_index: usize, session_index: usize) -> bool {
        if tab_index >= self.tabs.len() {
            return false;
        }
        self.active_tab = tab_index;
        let tab = &mut self.tabs[tab_index];
        if session_index >= tab.sessions.len() {
            return false;
        }
        if session_index == tab.main_session {
            tab.focus = PaneFocus::Main;
        } else if tab.drawer_open && tab.drawer_session == Some(session_index) {
            tab.focus = PaneFocus::Drawer;
        } else {
            tab.drawer_session = Some(session_index);
            tab.drawer_open = true;
            tab.focus = PaneFocus::Drawer;
        }
        tab.sessions[session_index].clear_attention();
        self.drag = None;
        self.last_rail_click = None;
        true
    }

    /// Every key belongs to the picker while it is open, so nothing reaches the focused shell and
    /// no other shortcut fires.
    fn handle_picker_key(&mut self, key: KeyEvent, prefixed: bool) -> ShortcutAction {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return ShortcutAction::Consumed;
        }
        // The binding that opened the picker closes it, however it is spelled.
        if self.bindings.resolve(&key, prefixed) == Some(Command::Server(Action::PanePicker)) {
            self.picker = None;
            return ShortcutAction::Redraw;
        }
        // A prefix command the picker does not answer is dropped, the way any unrecognised one is.
        // Falling through would type the command letter into the query instead.
        if prefixed {
            return ShortcutAction::Consumed;
        }
        match key.code {
            KeyCode::Esc => {
                self.picker = None;
                return ShortcutAction::Redraw;
            }
            KeyCode::Enter => {
                self.activate_selection();
                return ShortcutAction::Redraw;
            }
            _ => {}
        }

        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let Some(picker) = self.picker.as_mut() else {
            return ShortcutAction::Consumed;
        };
        let changed = match key.code {
            KeyCode::Up | KeyCode::BackTab => picker.move_selection(false),
            KeyCode::Down | KeyCode::Tab => picker.move_selection(true),
            KeyCode::Char('p') if control => picker.move_selection(false),
            KeyCode::Char('n') if control => picker.move_selection(true),
            // Ctrl-U clears the line, as it does at a shell prompt and in the tab rename.
            KeyCode::Char('u') if control => picker.clear_query(),
            KeyCode::Backspace => picker.backspace(),
            KeyCode::Char(character) if !control && !alt => picker.push(character),
            _ => false,
        };
        if changed {
            ShortcutAction::Redraw
        } else {
            ShortcutAction::Consumed
        }
    }

    /// The picker floats over everything, so the mouse belongs to it too: a click on a row goes
    /// there, and a click outside dismisses it rather than reaching the pane underneath.
    fn handle_picker_mouse(&mut self, mouse: MouseEvent, targets: &[HitTarget]) {
        let over = targets
            .iter()
            .find(|target| {
                matches!(
                    target,
                    HitTarget::PickerRow { .. } | HitTarget::Picker { .. }
                ) && contains(target.area(), mouse.column, mouse.row)
            })
            .map(HitTarget::action);
        match mouse.kind {
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.move_selection(mouse.kind == MouseEventKind::ScrollDown);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => match over {
                Some(HitTarget::PickerRow { index, .. }) => {
                    if let Some(picker) = self.picker.as_mut() {
                        picker.select(index);
                    }
                    self.activate_selection();
                }
                Some(_) => {}
                None => self.picker = None,
            },
            _ => {}
        }
    }

    /// Opens a rename on the focused pane, seeded with the name it was given before, if any. An
    /// empty editor means the pane is still called after whatever is running in it.
    fn begin_pane_rename(&mut self) -> bool {
        if self.rename.is_some() || self.pane_rename.is_some() || self.picker.is_some() {
            return false;
        }
        // Holding Option and then renaming would leave the hints painted over the editor.
        self.shortcut_hints.clear();
        let session = self.focused_session();
        self.pane_rename = Some(PaneRename {
            session: session.id(),
            buffer: session.name().unwrap_or_default().to_owned(),
        });
        true
    }

    /// The text typed so far and the name the pane goes back to when the editor is left empty, for
    /// the prompt to draw.
    pub(crate) fn renaming_pane(&self) -> Option<(&str, &str)> {
        let rename = self.pane_rename.as_ref()?;
        let session = self.session_by_id(rename.session)?;
        Some((rename.buffer.as_str(), session.application()))
    }

    fn session_by_id(&self, id: SessionId) -> Option<&Session> {
        self.tabs
            .iter()
            .flat_map(|tab| &tab.sessions)
            .find(|session| session.id() == id)
    }

    pub(crate) fn cancel_pane_rename(&mut self) -> bool {
        self.pane_rename.take().is_some()
    }

    fn commit_pane_rename(&mut self) -> bool {
        let Some(rename) = self.pane_rename.take() else {
            return false;
        };
        let name = rename.buffer.trim();
        // An empty name is how a pane goes back to being called after what is running in it, which
        // it can always be told apart from by the rail icon.
        let name = (!name.is_empty()).then(|| name.to_owned());
        if let Some(session) = self
            .tabs
            .iter_mut()
            .flat_map(|tab| &mut tab.sessions)
            .find(|session| session.id() == rename.session)
        {
            session.set_name(name);
        }
        true
    }

    /// Every key belongs to the pane rename while it is open, as it does to a tab rename.
    fn handle_pane_rename_key(&mut self, key: KeyEvent) -> ShortcutAction {
        match line_edit(key) {
            LineEdit::Cancel => {
                self.cancel_pane_rename();
                ShortcutAction::Redraw
            }
            LineEdit::Commit => {
                self.commit_pane_rename();
                ShortcutAction::Redraw
            }
            edit => {
                let Some(rename) = self.pane_rename.as_mut() else {
                    return ShortcutAction::Consumed;
                };
                if apply_line_edit(&mut rename.buffer, edit) {
                    ShortcutAction::Redraw
                } else {
                    ShortcutAction::Consumed
                }
            }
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

    fn cycle_tabs(&mut self, next: bool) -> bool {
        if self.tabs.is_empty() {
            return false;
        }
        self.select_tab(adjacent_index(self.active_tab, self.tabs.len(), next))
    }

    fn move_active_tab(&mut self, right: bool) -> bool {
        if self.tabs.len() < 2 {
            return false;
        }
        let destination = adjacent_index(self.active_tab, self.tabs.len(), right);
        let tab = self.tabs.remove(self.active_tab);
        self.tabs.insert(destination, tab);
        self.active_tab = destination;
        self.drag = None;
        self.last_rail_click = None;
        true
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

    fn cycle_rail(&mut self, down: bool) -> bool {
        let tab = &mut self.tabs[self.active_tab];
        if tab.sessions.len() < 2 {
            return false;
        }

        let changed = if tab.drawer_open {
            if !tab.ensure_drawer_session() {
                return false;
            }
            let Some(current) = tab.drawer_session else {
                return false;
            };
            let mut target = adjacent_index(current, tab.sessions.len(), down);
            if target == tab.main_session {
                target = adjacent_index(target, tab.sessions.len(), down);
            }
            let changed = target != current || tab.focus != PaneFocus::Drawer;
            tab.drawer_session = Some(target);
            tab.focus = PaneFocus::Drawer;
            changed || tab.sessions[target].clear_attention()
        } else {
            let current = tab.main_session;
            let target = adjacent_index(current, tab.sessions.len(), down);
            let acknowledged = tab.sessions[target].attention_since().is_some();
            tab.select_main(target);
            target != current || acknowledged
        };
        self.drag = None;
        self.last_rail_click = None;
        changed
    }

    fn focus_drawer(&mut self) -> bool {
        let tab = &mut self.tabs[self.active_tab];
        let was_open = tab.drawer_open;
        if !tab.drawer_open {
            if !tab.ensure_drawer_session() {
                return false;
            }
            tab.drawer_open = true;
        }
        let Some(index) = tab.drawer_session else {
            return false;
        };
        let changed = !was_open || tab.focus != PaneFocus::Drawer;
        tab.focus = PaneFocus::Drawer;
        let acknowledged = tab.sessions[index].clear_attention();
        self.drag = None;
        self.last_rail_click = None;
        changed || acknowledged
    }

    fn focus_main(&mut self) -> bool {
        let tab = &mut self.tabs[self.active_tab];
        let changed = tab.focus != PaneFocus::Main;
        tab.focus = PaneFocus::Main;
        let acknowledged = tab.sessions[tab.main_session].clear_attention();
        self.drag = None;
        self.last_rail_click = None;
        changed || acknowledged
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
        let start = self.shell_start();
        let id = self.take_session_id();
        let tab = Tab::new(self.next_tab_number, id, size, self.events.clone(), start)?;
        self.next_tab_number += 1;
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        Ok(())
    }

    pub(crate) fn add_session(&mut self, size: ViewportSize) -> io::Result<()> {
        let start = self.shell_start();
        let id = self.take_session_id();
        let events = self.events.clone();
        let tab = &mut self.tabs[self.active_tab];
        let previous_main = tab.main_session;
        tab.sessions.push(Session::spawn(id, size, events, start)?);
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

    /// How the next pane starts: wherever the focused one is, keeping the history depth the
    /// configuration asks for.
    fn shell_start(&self) -> ShellStart {
        ShellStart {
            directory: self.focused_directory(),
            scrollback: self.scrollback,
        }
    }

    /// Where a new pane should start: wherever the focused one is. The very first pane of a
    /// session has nothing to inherit from, and starts where the server is.
    fn focused_directory(&self) -> Option<PathBuf> {
        let tab = self.tabs.get(self.active_tab)?;
        tab.sessions
            .get(tab.focused_session_index())
            .and_then(Session::working_directory)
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
            self.picker = None;
        } else {
            self.active_tab = retained_active_tab
                .unwrap_or_else(|| retained_before_active.min(self.tabs.len() - 1));
            // The picker holds pane indices, which a removal has just renumbered. Rebuilding keeps
            // the query and the frame on screen rather than pointing Enter at the wrong shell.
            if changed && self.picker.is_some() {
                let candidates = self.pane_candidates();
                if let Some(picker) = self.picker.as_mut() {
                    picker.reload(candidates);
                }
            }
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
        if self.picker.is_some() {
            self.handle_picker_mouse(mouse, targets);
            return Ok(());
        }
        if self.pane_rename.is_some() {
            // A click past the prompt abandons the edit rather than reaching the pane under it.
            if mouse.kind == MouseEventKind::Down(MouseButton::Left)
                && !targets.iter().any(|target| {
                    matches!(target, HitTarget::Prompt { .. })
                        && contains(target.area(), mouse.column, mouse.row)
                })
            {
                self.cancel_pane_rename();
            }
            return Ok(());
        }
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

    /// The pane on screen under the pointer, if it is over one.
    fn pane_under(&self, x: u16, y: u16, targets: &[HitTarget]) -> Option<usize> {
        let tab = self.active_tab();
        targets.iter().find_map(|target| match target {
            HitTarget::MainPane { area } if contains(*area, x, y) => Some(tab.main_session),
            HitTarget::DrawerPane { area } if contains(*area, x, y) && self.drawer_is_visible() => {
                tab.drawer_session
            }
            _ => None,
        })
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

        if let Some(index) = self.pane_under(x, y, targets) {
            // The wheel belongs to the pane it is over, focused or not: looking back through a
            // shell in the drawer should not take the keyboard away from the one being typed in.
            self.tabs[self.active_tab].sessions[index].scroll(SCROLL_LINES, !forward);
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
/// What a US layout produces for shift and the digits `1` through `9`. Terminals disagree about how
/// they spell a shifted digit: with the keyboard enhancement flags it arrives as the digit with the
/// shift modifier, and without them only as the punctuation the shift produced. Both are answered,
/// the same way `opt-shift-[` and `opt-{` are both bound to moving a tab.
pub(crate) const SHIFTED_DIGITS: [char; 9] = ['!', '@', '#', '$', '%', '^', '&', '*', '('];

/// Resolves a character pressed with the select modifier into one of the two generated families:
/// `(true, index)` picks a tab, `(false, index)` picks a shell from the rail.
fn select_target(character: char, shift: bool) -> Option<(bool, usize)> {
    if let Some(index) = SHIFTED_DIGITS
        .iter()
        .position(|shifted| *shifted == character)
    {
        return Some((true, index));
    }
    let digit = character.to_digit(10).filter(|digit| *digit != 0)?;
    Some((shift, digit as usize - 1))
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
    fn option_shift_number_switches_tabs_by_visible_position() {
        let mut app = app_with_three_tabs();
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_shift_digit('1'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 0);
        assert_eq!(
            app.handle_shortcut_key(option_shift_digit('3'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 2);
        assert_eq!(
            app.handle_shortcut_key(option_shift_digit('9'), now),
            ShortcutAction::Consumed
        );
        assert_eq!(app.active_tab, 2);
    }

    // Terminals disagree about how a shifted digit is spelled: with the enhancement flags it is the
    // digit plus shift, without them only the punctuation. Both have to reach the same tab.
    #[test]
    fn both_spellings_of_a_shifted_digit_reach_the_tab() {
        let mut app = app_with_three_tabs();
        let now = Instant::now();

        for (index, punctuation) in ['!', '@', '#'].into_iter().enumerate() {
            app.select_tab(2);
            assert_eq!(
                app.handle_shortcut_key(option_character(punctuation), now),
                if index == 2 {
                    ShortcutAction::Consumed
                } else {
                    ShortcutAction::Redraw
                },
                "{punctuation}"
            );
            assert_eq!(app.active_tab, index, "{punctuation}");

            app.select_tab(2);
            assert_eq!(
                app.handle_shortcut_key(
                    option_shift_digit(char::from_digit(index as u32 + 1, 10).unwrap()),
                    now
                ),
                if index == 2 {
                    ShortcutAction::Consumed
                } else {
                    ShortcutAction::Redraw
                },
            );
            assert_eq!(app.active_tab, index);
        }
    }

    #[test]
    fn option_brackets_cycle_tabs_with_wrapping() {
        let mut app = app_with_three_tabs();
        let now = Instant::now();
        assert_eq!(app.active_tab, 2);

        for (character, expected) in [(']', 0), ('[', 2), ('[', 1), (']', 2)] {
            assert_eq!(
                app.handle_shortcut_key(option_character(character), now),
                ShortcutAction::Redraw
            );
            assert_eq!(app.active_tab, expected);
        }
    }

    #[test]
    fn option_braces_move_the_active_tab_with_wrapping() {
        let mut app = app_with_three_tabs();
        let original = tab_ids(&app);
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('}'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 0);
        assert_eq!(tab_ids(&app), [original[2], original[0], original[1]]);

        assert_eq!(
            app.handle_shortcut_key(option_character('{'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 2);
        assert_eq!(tab_ids(&app), original);

        assert_eq!(
            app.handle_shortcut_key(option_character('{'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 1);
        assert_eq!(tab_ids(&app), [original[0], original[2], original[1]]);

        assert_eq!(
            app.handle_shortcut_key(
                key_code(KeyCode::Char(']'), KeyModifiers::ALT | KeyModifiers::SHIFT,),
                now
            ),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab, 2);
        assert_eq!(tab_ids(&app), original);
    }

    #[test]
    fn bracket_keys_without_option_are_forwarded() {
        let mut app = app_with_three_tabs();
        for character in ['[', ']', '{', '}'] {
            assert_eq!(
                app.handle_shortcut_key(
                    key_code(KeyCode::Char(character), KeyModifiers::NONE),
                    Instant::now(),
                ),
                ShortcutAction::Forward
            );
        }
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

    fn test_app() -> App {
        App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell")
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new_with_kind(code, KeyModifiers::NONE, KeyEventKind::Press)
    }

    fn clear_buffer(app: &mut App) {
        app.handle_shortcut_key(
            KeyEvent::new_with_kind(
                KeyCode::Char('u'),
                KeyModifiers::CONTROL,
                KeyEventKind::Press,
            ),
            Instant::now(),
        );
    }

    fn typed(app: &mut App, text: &str) {
        for character in text.chars() {
            app.handle_shortcut_key(press(KeyCode::Char(character)), Instant::now());
        }
    }

    #[test]
    fn option_comma_opens_a_rename() {
        let mut app = test_app();

        let action = app.handle_shortcut_key(
            KeyEvent::new_with_kind(KeyCode::Char(','), KeyModifiers::ALT, KeyEventKind::Press),
            Instant::now(),
        );

        assert_eq!(action, ShortcutAction::Redraw);
        assert_eq!(
            app.renaming_tab(),
            Some((0, app.tabs[0].title.as_str())),
            "the editor starts out holding the current name"
        );
    }

    // Without Option it is ordinary punctuation and belongs to the shell.
    #[test]
    fn an_unmodified_comma_reaches_the_shell() {
        let mut app = test_app();

        let action = app.handle_shortcut_key(press(KeyCode::Char(',')), Instant::now());

        assert_eq!(action, ShortcutAction::Forward);
        assert!(app.renaming_tab().is_none());
    }

    #[test]
    fn only_a_press_of_option_comma_opens_a_rename() {
        let mut app = test_app();

        let action = app.handle_shortcut_key(
            KeyEvent::new_with_kind(KeyCode::Char(','), KeyModifiers::ALT, KeyEventKind::Release),
            Instant::now(),
        );

        assert_eq!(action, ShortcutAction::Consumed);
        assert!(app.renaming_tab().is_none());
    }

    #[test]
    fn the_prefix_comma_opens_a_tab_rename() {
        let mut app = test_app();

        let action = app.handle_prefix_key(press(KeyCode::Char(',')));

        assert_eq!(action, ShortcutAction::Redraw);
        assert!(app.renaming_tab().is_some());
    }

    #[test]
    fn an_unbound_prefix_key_is_dropped() {
        let mut app = test_app();

        for code in [KeyCode::Char('q'), KeyCode::F(4), KeyCode::Esc] {
            assert_eq!(
                app.handle_prefix_key(press(code)),
                ShortcutAction::Consumed,
                "{code:?}"
            );
        }
        assert!(app.renaming_tab().is_none());
    }

    // Detaching is the client's to run, so the server must not act on it a second time.
    #[test]
    fn the_prefix_detach_key_does_nothing_on_the_server() {
        let mut app = test_app();

        let action = app.handle_prefix_key(press(KeyCode::Char('d')));

        assert_eq!(action, ShortcutAction::Consumed);
        assert_eq!(app.tabs.len(), 1);
    }

    #[test]
    fn a_release_does_not_run_a_prefix_command() {
        let mut app = test_app();

        let action = app.handle_prefix_key(KeyEvent::new_with_kind(
            KeyCode::Char(','),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ));

        assert_eq!(action, ShortcutAction::Consumed);
        assert!(app.renaming_tab().is_none());
    }

    // A configured binding has to drive the same dispatch the defaults do.
    #[test]
    fn a_configured_binding_replaces_the_default() {
        let config = Config::from_toml("[keys]\nnew-tab = \"prefix-c\"\n").expect("config");
        let mut app = App::with_config(MAIN_SIZE, EventSender::disconnected(), config)
            .expect("spawn initial shell");

        assert_eq!(
            app.handle_prefix_key(press(KeyCode::Char('c'))),
            ShortcutAction::NewTab
        );
        // Option-Shift-N no longer opens a tab. It falls back to the still-bound Option-N, which is
        // the same leniency that keeps Option-Shift-T toggling the drawer.
        assert_eq!(
            app.handle_shortcut_key(
                KeyEvent::new_with_kind(
                    KeyCode::Char('N'),
                    KeyModifiers::ALT | KeyModifiers::SHIFT,
                    KeyEventKind::Press
                ),
                Instant::now()
            ),
            ShortcutAction::NewSession
        );
    }

    // A rebound theme has to reach the renderer, which reads it off the App.
    #[test]
    fn a_configured_colour_reaches_the_app() {
        let config = Config::from_toml("[colors]\nactive = \"#010203\"\n").expect("config");

        let app = App::with_config(MAIN_SIZE, EventSender::disconnected(), config)
            .expect("spawn initial shell");

        assert_eq!(
            app.theme.active,
            ratatui::style::Color::Rgb(0x01, 0x02, 0x03)
        );
    }

    #[test]
    fn a_rename_is_seeded_with_the_current_title() {
        let mut app = test_app();
        let original = app.active_tab().title.clone();

        assert!(app.begin_tab_rename());

        assert_eq!(app.renaming_tab(), Some((0, original.as_str())));
    }

    #[test]
    fn a_second_rename_does_not_restart_the_first() {
        let mut app = test_app();
        app.begin_tab_rename();
        typed(&mut app, "x");

        assert!(!app.begin_tab_rename());

        let (_, buffer) = app.renaming_tab().expect("still renaming");
        assert!(buffer.ends_with('x'), "the typed text must survive");
    }

    #[test]
    fn enter_commits_the_typed_title() {
        let mut app = test_app();
        app.begin_tab_rename();
        clear_buffer(&mut app);
        typed(&mut app, "build");

        let action = app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        assert_eq!(action, ShortcutAction::Redraw);
        assert_eq!(app.active_tab().title, "build");
        assert_eq!(app.renaming_tab(), None);
    }

    #[test]
    fn escape_cancels_without_changing_the_title() {
        let mut app = test_app();
        let original = app.active_tab().title.clone();
        app.begin_tab_rename();
        typed(&mut app, "throwaway");

        let action = app.handle_shortcut_key(press(KeyCode::Esc), Instant::now());

        assert_eq!(action, ShortcutAction::Redraw);
        assert_eq!(app.active_tab().title, original);
        assert_eq!(app.renaming_tab(), None);
    }

    #[test]
    fn backspace_edits_and_ctrl_u_clears() {
        let mut app = test_app();
        app.begin_tab_rename();
        clear_buffer(&mut app);
        typed(&mut app, "abc");
        app.handle_shortcut_key(press(KeyCode::Backspace), Instant::now());

        assert_eq!(app.renaming_tab(), Some((0, "ab")));

        clear_buffer(&mut app);

        assert_eq!(app.renaming_tab(), Some((0, "")));
        // Backspacing an empty buffer is a no-op rather than a redraw.
        assert_eq!(
            app.handle_shortcut_key(press(KeyCode::Backspace), Instant::now()),
            ShortcutAction::Consumed
        );
    }

    #[test]
    fn committing_an_empty_name_keeps_the_old_title() {
        let mut app = test_app();
        let original = app.active_tab().title.clone();
        app.begin_tab_rename();
        clear_buffer(&mut app);

        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        assert_eq!(app.active_tab().title, original);
    }

    // The whole point of the mode: nothing may reach the shell, and no other shortcut may fire.
    #[test]
    fn a_rename_swallows_every_key_including_shortcuts() {
        let mut app = test_app();
        app.begin_tab_rename();
        let tabs_before = app.tabs.len();
        let sessions_before = app.active_tab().sessions.len();

        for key in [
            KeyEvent::new_with_kind(
                KeyCode::Char('N'),
                KeyModifiers::ALT | KeyModifiers::SHIFT,
                KeyEventKind::Press,
            ),
            KeyEvent::new_with_kind(KeyCode::Char('n'), KeyModifiers::ALT, KeyEventKind::Press),
            KeyEvent::new_with_kind(KeyCode::Char('t'), KeyModifiers::ALT, KeyEventKind::Press),
            press(KeyCode::Char('q')),
        ] {
            let action = app.handle_shortcut_key(key, Instant::now());
            assert_ne!(action, ShortcutAction::Forward, "{key:?} reached the shell");
            assert_ne!(action, ShortcutAction::NewTab, "{key:?} created a tab");
            assert_ne!(
                action,
                ShortcutAction::NewSession,
                "{key:?} created a shell"
            );
        }

        assert_eq!(app.tabs.len(), tabs_before);
        assert_eq!(app.active_tab().sessions.len(), sessions_before);
    }

    #[test]
    fn renaming_the_second_tab_leaves_the_first_alone() {
        let mut app = test_app();
        let first = app.active_tab().title.clone();
        app.add_tab(ViewportSize::new(29, 95)).expect("add a tab");
        app.begin_tab_rename();
        clear_buffer(&mut app);
        typed(&mut app, "second");
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        assert_eq!(app.tabs[0].title, first);
        assert_eq!(app.tabs[1].title, "second");
    }

    // A bare digit is the rail, and a letter is no longer a shell selector at all.
    #[test]
    fn option_digits_select_shells_by_rail_position() {
        let mut app = app_with_three_shells();
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('1'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 0);
        assert_eq!(
            app.handle_shortcut_key(option_character('3'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 2);
        // Past the end of the rail, and past the end of the family.
        assert_eq!(
            app.handle_shortcut_key(option_character('9'), now),
            ShortcutAction::Consumed
        );
        assert_eq!(app.active_tab().main_session, 2);
        assert_eq!(
            app.handle_shortcut_key(option_character('0'), now),
            ShortcutAction::Forward
        );
    }

    // Letters belong to the bindings now; an unbound one reaches the shell.
    #[test]
    fn an_unbound_option_letter_is_forwarded() {
        let mut app = app_with_three_shells();

        for letter in ['a', 'q', 'z'] {
            assert_eq!(
                app.handle_shortcut_key(option_character(letter), Instant::now()),
                ShortcutAction::Forward,
                "{letter}"
            );
        }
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
    fn drawer_shortcuts_are_consumed_when_no_drawer_shell_exists() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        for code in [KeyCode::Char('t'), KeyCode::Char('l'), KeyCode::Right] {
            assert_eq!(
                app.handle_shortcut_key(option_code(code), Instant::now()),
                ShortcutAction::Consumed
            );
            assert!(!app.drawer_is_visible());
        }
    }

    #[test]
    fn option_jk_and_arrows_cycle_the_closed_rail_with_wrapping() {
        let mut app = app_with_three_shells();
        let now = Instant::now();
        assert_eq!(app.active_tab().main_session, 2);

        for (code, expected) in [
            (KeyCode::Char('j'), 0),
            (KeyCode::Down, 1),
            (KeyCode::Char('k'), 0),
            (KeyCode::Up, 2),
        ] {
            assert_eq!(
                app.handle_shortcut_key(option_code(code), now),
                ShortcutAction::Redraw
            );
            assert_eq!(app.active_tab().main_session, expected);
            assert!(!app.drawer_is_visible());
        }

        assert_eq!(
            app.handle_shortcut_key(
                KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::ALT, KeyEventKind::Repeat,),
                now,
            ),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 0);
    }

    #[test]
    fn open_drawer_cycle_skips_the_main_without_swapping_roles() {
        let mut app = app_with_three_shells();
        let now = Instant::now();
        let main_index = app.active_tab().main_session;
        let main = Arc::clone(&app.active_tab().sessions[main_index].parser);
        assert_eq!(
            app.handle_shortcut_key(option_character('t'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().drawer_session, Some(0));

        for (code, expected_drawer) in [
            (KeyCode::Char('j'), 1),
            (KeyCode::Down, 0),
            (KeyCode::Char('k'), 1),
            (KeyCode::Up, 0),
        ] {
            assert_eq!(
                app.handle_shortcut_key(option_code(code), now),
                ShortcutAction::Redraw
            );
            assert_eq!(app.active_tab().main_session, main_index);
            assert_eq!(app.active_tab().drawer_session, Some(expected_drawer));
            assert_eq!(app.active_tab().focus, PaneFocus::Drawer);
            assert!(Arc::ptr_eq(
                &app.active_tab().sessions[main_index].parser,
                &main
            ));
        }
    }
    #[test]
    fn open_two_shell_drawer_cycle_never_swaps_the_only_roles() {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        app.add_session(MAIN_SIZE).expect("spawn drawer shell");
        let now = Instant::now();
        let main_index = app.active_tab().main_session;
        let drawer_index = app.active_tab().drawer_session;
        assert_eq!(
            app.handle_shortcut_key(option_character('t'), now),
            ShortcutAction::Redraw
        );

        for code in [
            KeyCode::Char('j'),
            KeyCode::Down,
            KeyCode::Char('k'),
            KeyCode::Up,
        ] {
            assert_eq!(
                app.handle_shortcut_key(option_code(code), now),
                ShortcutAction::Consumed
            );
            assert_eq!(app.active_tab().main_session, main_index);
            assert_eq!(app.active_tab().drawer_session, drawer_index);
        }
    }

    #[test]
    fn option_hl_and_horizontal_arrows_focus_panes() {
        let mut app = app_with_three_shells();
        let now = Instant::now();
        let main_index = app.active_tab().main_session;
        let drawer_index = app.active_tab().drawer_session;

        assert_eq!(
            app.handle_shortcut_key(option_code(KeyCode::Right), now),
            ShortcutAction::Redraw
        );
        assert!(app.drawer_is_visible());
        assert_eq!(app.active_tab().main_session, main_index);
        assert_eq!(app.active_tab().drawer_session, drawer_index);
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);

        for (code, expected_focus) in [
            (KeyCode::Left, PaneFocus::Main),
            (KeyCode::Char('l'), PaneFocus::Drawer),
            (KeyCode::Char('h'), PaneFocus::Main),
        ] {
            assert_eq!(
                app.handle_shortcut_key(option_code(code), now),
                ShortcutAction::Redraw
            );
            assert!(app.drawer_is_visible());
            assert_eq!(app.active_tab().focus, expected_focus);
        }
    }

    #[test]
    fn ghostty_option_arrow_fallbacks_focus_panes() {
        let mut app = app_with_three_shells();
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('f'), now),
            ShortcutAction::Redraw
        );
        assert!(app.drawer_is_visible());
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);

        assert_eq!(
            app.handle_shortcut_key(option_character('b'), now),
            ShortcutAction::Redraw
        );
        assert!(app.drawer_is_visible());
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
    }

    #[test]
    fn navigation_keys_without_option_are_forwarded() {
        let mut app = app_with_three_shells();
        let initial_main = app.active_tab().main_session;
        for code in [KeyCode::Char('j'), KeyCode::Down, KeyCode::Left] {
            assert_eq!(
                app.handle_shortcut_key(key_code(code, KeyModifiers::NONE), Instant::now()),
                ShortcutAction::Forward
            );
        }
        assert_eq!(app.active_tab().main_session, initial_main);
        assert!(!app.drawer_is_visible());
    }

    #[test]
    fn option_digit_switches_the_active_tabs_rail_selection() {
        let mut app = app_with_three_shells();
        let now = Instant::now();

        assert_eq!(
            app.handle_shortcut_key(option_character('1'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 0);

        app.active_tab_mut().drawer_open = true;
        assert_eq!(
            app.handle_shortcut_key(option_character('3'), now),
            ShortcutAction::Redraw
        );
        assert_eq!(app.active_tab().main_session, 2);
        assert_eq!(app.active_tab().drawer_session, Some(0));
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
    }

    #[test]
    fn option_digit_for_the_main_shell_swaps_the_open_panes() {
        let mut app = app_with_three_shells();
        let now = Instant::now();
        app.active_tab_mut().drawer_open = true;
        let previous_main = app.active_tab().main_session;
        let previous_drawer = app.active_tab().drawer_session.unwrap();
        let main = Arc::clone(&app.active_tab().sessions[previous_main].parser);

        assert_eq!(
            app.handle_shortcut_key(option_character('3'), now),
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

    /// Both a new pane and a new tab start from the focused pane, so this covers the pair of them.
    #[test]
    fn a_new_pane_and_a_new_tab_start_where_the_focused_pane_is() {
        let expected = std::env::temp_dir()
            .canonicalize()
            .expect("resolve the temporary directory");
        let report = format!(
            "\x1b]7;file://{}\x1b\\",
            expected.to_str().expect("a temporary directory to name")
        );
        let mut app = test_app();
        app.focused_session()
            .parser
            .write()
            .process(report.as_bytes());

        app.add_session(MAIN_SIZE).expect("spawn second shell");
        assert_eq!(
            settled_directory(app.focused_session(), &expected),
            Some(expected.clone()),
            "a pane opened from that one should have been started there"
        );

        app.add_tab(MAIN_SIZE).expect("spawn second tab");
        assert_eq!(
            settled_directory(app.focused_session(), &expected),
            Some(expected)
        );
    }

    /// A shell sets its directory between the fork and the exec, so the answer can lag the call
    /// that goes looking for it.
    fn settled_directory(session: &Session, expected: &std::path::Path) -> Option<PathBuf> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let directory = session.working_directory();
            if directory.as_deref() == Some(expected) || Instant::now() >= deadline {
                return directory;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn pane_targets() -> [HitTarget; 2] {
        [
            HitTarget::MainPane {
                area: Rect::new(0, 0, 55, 29),
            },
            HitTarget::DrawerPane {
                area: Rect::new(60, 0, 40, 29),
            },
        ]
    }

    fn print_lines(app: &App, index: usize, count: usize) {
        let mut output = Vec::new();
        for line in 0..count {
            output.extend_from_slice(format!("line {line}\r\n").as_bytes());
        }
        app.active_tab().sessions[index]
            .parser
            .write()
            .process(&output);
    }

    #[test]
    fn the_wheel_over_a_pane_goes_back_through_its_history() {
        let mut app = test_app();
        print_lines(&app, 0, 60);
        let targets = pane_targets();

        wheel(&mut app, &targets, MouseEventKind::ScrollUp, 20, 10);
        assert_eq!(app.active_tab().sessions[0].scrollback(), SCROLL_LINES);

        wheel(&mut app, &targets, MouseEventKind::ScrollUp, 20, 10);
        assert_eq!(app.active_tab().sessions[0].scrollback(), SCROLL_LINES * 2);

        wheel(&mut app, &targets, MouseEventKind::ScrollDown, 20, 10);
        assert_eq!(app.active_tab().sessions[0].scrollback(), SCROLL_LINES);
    }

    /// The wheel belongs to whichever pane it is over, and the keyboard stays where it was.
    #[test]
    fn the_wheel_over_the_drawer_leaves_the_main_pane_alone() {
        let mut app = test_app();
        app.add_session(MAIN_SIZE).expect("spawn a second shell");
        app.active_tab_mut().drawer_open = true;
        app.active_tab_mut().drawer_session = Some(0);
        app.active_tab_mut().focus = PaneFocus::Main;
        print_lines(&app, 0, 60);
        print_lines(&app, 1, 60);
        let targets = pane_targets();

        wheel(&mut app, &targets, MouseEventKind::ScrollUp, 70, 10);

        assert_eq!(app.active_tab().sessions[0].scrollback(), SCROLL_LINES);
        assert_eq!(app.active_tab().sessions[1].scrollback(), 0);
        assert_eq!(app.active_tab().focused_session_index(), 1);
    }

    #[test]
    fn the_wheel_over_the_rail_still_changes_shells_rather_than_scrolling_one() {
        let mut app = app_with_three_shells();
        print_lines(&app, app.active_tab().main_session, 60);
        let targets = session_rail_target();

        wheel(&mut app, &targets, MouseEventKind::ScrollUp, 97, 10);

        assert_eq!(app.active_tab().main_session, 1);
        assert_eq!(app.active_tab().sessions[1].scrollback(), 0);
    }

    fn session_rail_target() -> [HitTarget; 1] {
        [HitTarget::SessionRail {
            area: Rect::new(95, 0, 5, 30),
        }]
    }

    fn wheel(app: &mut App, targets: &[HitTarget], kind: MouseEventKind, column: u16, row: u16) {
        app.handle_mouse(mouse(kind, column, row), targets, MAIN_SIZE, MAIN_SIZE, 100)
            .expect("handle the wheel");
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

    fn open_pane_rename(app: &mut App) {
        assert_eq!(
            app.handle_shortcut_key(option_character('.'), Instant::now()),
            ShortcutAction::Redraw
        );
        assert!(app.renaming_pane().is_some());
    }

    fn focused_pane_name(app: &App) -> String {
        app.focused_session().display_name().to_owned()
    }

    #[test]
    fn option_period_names_the_focused_pane() {
        let mut app = test_app();
        let automatic = focused_pane_name(&app);
        open_pane_rename(&mut app);

        // The editor starts empty, showing the name the pane already answers to.
        assert_eq!(app.renaming_pane(), Some(("", automatic.as_str())));
        typed(&mut app, "api server");
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        assert!(app.renaming_pane().is_none());
        assert_eq!(focused_pane_name(&app), "api server");
    }

    // The name pins what the pane is called; the icon still follows whatever is running in it.
    #[test]
    fn a_named_pane_keeps_its_name_when_the_program_changes() {
        let mut app = test_app();
        open_pane_rename(&mut app);
        typed(&mut app, "api");
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        app.focused_session_mut().update_application("nvim");

        assert_eq!(focused_pane_name(&app), "api");
        assert_eq!(app.focused_session().application(), "nvim");
    }

    // Clearing the editor is how a pane goes back to being called after what is running in it.
    #[test]
    fn committing_an_empty_name_returns_the_pane_to_the_application() {
        let mut app = test_app();
        let automatic = focused_pane_name(&app);
        open_pane_rename(&mut app);
        typed(&mut app, "api");
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());
        assert_eq!(focused_pane_name(&app), "api");

        open_pane_rename(&mut app);
        // The editor is seeded with the name it holds now, so clearing it is a deliberate act.
        assert_eq!(app.renaming_pane(), Some(("api", automatic.as_str())));
        clear_buffer(&mut app);
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        assert_eq!(focused_pane_name(&app), automatic);
    }

    #[test]
    fn escape_abandons_a_pane_rename() {
        let mut app = test_app();
        let automatic = focused_pane_name(&app);
        open_pane_rename(&mut app);
        typed(&mut app, "api");

        app.handle_shortcut_key(press(KeyCode::Esc), Instant::now());

        assert!(app.renaming_pane().is_none());
        assert_eq!(focused_pane_name(&app), automatic);
    }

    // While the editor is open every key belongs to it, as with a tab rename.
    #[test]
    fn a_pane_rename_owns_the_keyboard() {
        let mut app = app_with_three_shells();
        let main = app.active_tab().main_session;
        open_pane_rename(&mut app);

        for character in "njk".chars() {
            assert_ne!(
                app.handle_shortcut_key(press(KeyCode::Char(character)), Instant::now()),
                ShortcutAction::Forward
            );
        }

        assert_eq!(app.renaming_pane().map(|(buffer, _)| buffer), Some("njk"));
        assert_eq!(app.active_tab().main_session, main);
        assert!(app.pane_picker().is_none());
    }

    // The editor holds its pane by id, so a shell exiting elsewhere cannot redirect the rename onto
    // whichever pane slid into that position.
    #[test]
    fn a_pane_rename_follows_its_own_pane_when_another_shell_exits() {
        let mut app = app_with_three_shells();
        let renamed = app.focused_session().id();
        assert_eq!(app.active_tab().main_session, 2);
        open_pane_rename(&mut app);
        typed(&mut app, "kept");

        app.active_tab_mut().sessions[0].mark_finished();
        assert!(app.remove_exited_sessions());
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());

        let session = app
            .active_tab()
            .sessions
            .iter()
            .find(|session| session.id() == renamed)
            .expect("the renamed pane is still there");
        assert_eq!(session.display_name(), "kept");
    }

    // The name is what the picker searches and shows, which is the point of setting one.
    #[test]
    fn a_named_pane_is_findable_by_that_name_in_the_picker() {
        let mut app = app_with_three_shells();
        let named = app.focused_session().id();
        open_pane_rename(&mut app);
        typed(&mut app, "gateway");
        app.handle_shortcut_key(press(KeyCode::Enter), Instant::now());
        app.handle_shortcut_key(option_character('1'), Instant::now());
        assert_ne!(app.focused_session().id(), named);

        open_picker(&mut app);
        for character in "gate".chars() {
            picker_key(&mut app, KeyCode::Char(character));
        }
        picker_key(&mut app, KeyCode::Enter);

        assert_eq!(app.focused_session().id(), named);
    }

    fn open_picker(app: &mut App) {
        assert_eq!(
            app.handle_shortcut_key(option_character('p'), Instant::now()),
            ShortcutAction::Redraw
        );
        assert!(app.pane_picker().is_some());
    }

    fn picker_key(app: &mut App, code: KeyCode) -> ShortcutAction {
        app.handle_shortcut_key(key_code(code, KeyModifiers::NONE), Instant::now())
    }

    #[test]
    fn option_p_opens_and_closes_the_pane_picker() {
        let mut app = test_app();

        open_picker(&mut app);
        assert_eq!(
            app.handle_shortcut_key(option_character('p'), Instant::now()),
            ShortcutAction::Redraw
        );

        assert!(app.pane_picker().is_none());
    }

    // A bare `p` is a query character, not the binding; only the modifier tells them apart.
    #[test]
    fn an_unmodified_p_is_typed_into_the_query() {
        let mut app = test_app();
        open_picker(&mut app);

        picker_key(&mut app, KeyCode::Char('p'));
        picker_key(&mut app, KeyCode::Char(' '));

        assert_eq!(app.pane_picker().expect("picker is open").query(), "p ");
    }

    // The prefix stays escapable while the picker is open: a command it does not answer is dropped
    // rather than typing its letter into the query.
    #[test]
    fn an_unanswered_prefix_command_does_not_reach_the_query() {
        let mut app = test_app();
        open_picker(&mut app);

        assert_eq!(
            app.handle_prefix_key(press(KeyCode::Char('q'))),
            ShortcutAction::Consumed
        );

        assert_eq!(app.pane_picker().expect("picker is open").query(), "");
    }

    // While the picker is open every key belongs to it, so nothing reaches the focused shell.
    #[test]
    fn the_picker_owns_the_keyboard_while_it_is_open() {
        let mut app = test_app();
        open_picker(&mut app);

        for character in "zsh".chars() {
            assert_ne!(
                picker_key(&mut app, KeyCode::Char(character)),
                ShortcutAction::Forward
            );
        }

        assert_eq!(app.pane_picker().expect("picker is open").query(), "zsh");
    }

    #[test]
    fn escape_closes_the_picker_without_going_anywhere() {
        let mut app = app_with_three_shells();
        let before = (
            app.active_tab().main_session,
            app.active_tab().drawer_session,
            app.drawer_is_visible(),
        );
        open_picker(&mut app);

        assert_eq!(picker_key(&mut app, KeyCode::Esc), ShortcutAction::Redraw);

        assert!(app.pane_picker().is_none());
        assert_eq!(
            (
                app.active_tab().main_session,
                app.active_tab().drawer_session,
                app.drawer_is_visible()
            ),
            before
        );
    }

    // The point of the picker: a pane nobody can see opens in the drawer, and whatever the main
    // pane was showing stays there.
    #[test]
    fn picking_a_hidden_pane_opens_the_drawer_rather_than_taking_the_main_pane() {
        let mut app = app_with_three_shells();
        assert_eq!(app.active_tab().main_session, 2);
        assert!(!app.drawer_is_visible());
        let hidden = Arc::clone(&app.active_tab().sessions[1].parser);
        let main = Arc::clone(&app.active_tab().sessions[2].parser);
        open_picker(&mut app);

        // The list runs in pane order, so one step down from the top lands on the hidden shell.
        picker_key(&mut app, KeyCode::Down);
        assert_eq!(picker_key(&mut app, KeyCode::Enter), ShortcutAction::Redraw);

        assert!(app.pane_picker().is_none());
        assert_eq!(app.active_tab().main_session, 2);
        assert!(Arc::ptr_eq(&app.active_tab().sessions[2].parser, &main));
        assert_eq!(app.active_tab().drawer_session, Some(1));
        assert!(app.drawer_is_visible());
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);
        assert!(Arc::ptr_eq(&app.active_tab().sessions[1].parser, &hidden));
    }

    #[test]
    fn picking_the_main_pane_focuses_it_and_leaves_the_drawer_shut() {
        let mut app = app_with_three_shells();
        open_picker(&mut app);

        for _ in 0..2 {
            picker_key(&mut app, KeyCode::Down);
        }
        picker_key(&mut app, KeyCode::Enter);

        assert_eq!(app.active_tab().main_session, 2);
        assert!(!app.drawer_is_visible());
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
    }

    // A pane the drawer is already showing is reached by focusing the drawer, not by reopening it
    // somewhere else.
    #[test]
    fn picking_the_open_drawer_pane_only_moves_the_focus() {
        let mut app = app_with_three_shells();
        app.handle_shortcut_key(option_character('t'), Instant::now());
        assert!(app.drawer_is_visible());
        let drawer = app.active_tab().drawer_session.expect("drawer shell");
        app.handle_shortcut_key(option_character('h'), Instant::now());
        assert_eq!(app.active_tab().focus, PaneFocus::Main);
        open_picker(&mut app);

        for _ in 0..drawer {
            picker_key(&mut app, KeyCode::Down);
        }
        picker_key(&mut app, KeyCode::Enter);

        assert_eq!(app.active_tab().drawer_session, Some(drawer));
        assert_eq!(app.active_tab().main_session, 2);
        assert_eq!(app.active_tab().focus, PaneFocus::Drawer);
    }

    #[test]
    fn picking_a_pane_in_another_tab_switches_to_that_tab() {
        let mut app = app_with_three_tabs();
        assert_eq!(app.active_tab, 2);
        let first = app.tabs[0].sessions[0].id();
        open_picker(&mut app);

        picker_key(&mut app, KeyCode::Enter);

        assert_eq!(app.active_tab, 0);
        assert_eq!(app.focused_session().id(), first);
    }

    // Typing narrows the list, and the tab titles carry the numbers that tell them apart.
    #[test]
    fn a_query_reaches_a_pane_by_its_tab_name() {
        let mut app = app_with_three_tabs();
        app.tabs[0].title = "editor".to_owned();
        app.tabs[1].title = "server".to_owned();
        app.tabs[2].title = "notes".to_owned();
        let server = app.tabs[1].sessions[0].id();
        open_picker(&mut app);

        for character in "serv".chars() {
            picker_key(&mut app, KeyCode::Char(character));
        }
        picker_key(&mut app, KeyCode::Enter);

        assert_eq!(app.active_tab, 1);
        assert_eq!(app.focused_session().id(), server);
    }

    #[test]
    fn a_query_that_matches_nothing_leaves_enter_with_nowhere_to_go() {
        let mut app = app_with_three_tabs();
        open_picker(&mut app);

        for character in "qqqq".chars() {
            picker_key(&mut app, KeyCode::Char(character));
        }
        picker_key(&mut app, KeyCode::Enter);

        assert!(app.pane_picker().is_none());
        assert_eq!(app.active_tab, 2);
    }

    // A shell can exit while the picker is open, which renumbers the panes it is holding.
    #[test]
    fn an_exiting_shell_rebuilds_the_open_picker_without_losing_the_query() {
        let mut app = app_with_three_shells();
        let survivor = app.active_tab().sessions[2].id();
        // A query the tab answers whatever the machine's shell is called.
        app.tabs[0].title = "workspace".to_owned();
        open_picker(&mut app);
        picker_key(&mut app, KeyCode::Char('w'));
        let query = app
            .pane_picker()
            .expect("picker is open")
            .query()
            .to_owned();
        app.active_tab_mut().sessions[0].mark_finished();

        assert!(app.remove_exited_sessions());

        let picker = app.pane_picker().expect("the picker stays open");
        assert_eq!(picker.query(), query);
        assert_eq!(picker.panes().len(), 2);
        picker_key(&mut app, KeyCode::Down);
        picker_key(&mut app, KeyCode::Enter);
        assert_eq!(app.focused_session().id(), survivor);
    }

    #[test]
    fn clicking_a_picker_row_goes_to_that_pane() {
        let mut app = app_with_three_shells();
        // Row 0 is the tab header, so row 2 is the second shell.
        let targets = [
            HitTarget::PickerRow {
                index: 2,
                area: Rect::new(20, 10, 40, 1),
            },
            HitTarget::Picker {
                area: Rect::new(18, 8, 44, 8),
            },
        ];
        open_picker(&mut app);

        click(&mut app, &targets, 25, 10);

        assert!(app.pane_picker().is_none());
        assert_eq!(app.active_tab().drawer_session, Some(1));
        assert!(app.drawer_is_visible());
    }

    // A header row is a destination too: it goes to the tab and leaves its panes where they are.
    #[test]
    fn choosing_a_tab_header_switches_tabs_without_moving_its_panes() {
        let mut app = app_with_three_tabs();
        app.select_tab(1);
        app.add_session(MAIN_SIZE).expect("spawn a second shell");
        let arrangement = (
            app.tabs[1].main_session,
            app.tabs[1].drawer_session,
            app.tabs[1].drawer_open,
        );
        app.select_tab(0);
        open_picker(&mut app);

        // Rows run header, pane, header, pane, pane, header, pane; row 2 is the second tab.
        assert_eq!(
            app.pane_picker().expect("picker is open").rows()[2],
            crate::picker::Row::Tab { tab: 1 }
        );
        picker_key(&mut app, KeyCode::Down);
        picker_key(&mut app, KeyCode::Enter);

        assert_eq!(app.active_tab, 1);
        assert_eq!(
            (
                app.tabs[1].main_session,
                app.tabs[1].drawer_session,
                app.tabs[1].drawer_open
            ),
            arrangement,
            "going to a tab must not rearrange what it is showing"
        );
    }

    // Clicking past the frame dismisses the picker rather than reaching the pane underneath it.
    #[test]
    fn clicking_outside_the_picker_dismisses_it() {
        let mut app = app_with_three_shells();
        let targets = [HitTarget::Picker {
            area: Rect::new(18, 8, 44, 8),
        }];
        open_picker(&mut app);

        click(&mut app, &targets, 2, 2);

        assert!(app.pane_picker().is_none());
        assert!(!app.drawer_is_visible());
    }

    fn app_with_three_tabs() -> App {
        let mut app =
            App::new(MAIN_SIZE, EventSender::disconnected()).expect("spawn initial shell");
        app.add_tab(MAIN_SIZE).expect("spawn second tab");
        app.add_tab(MAIN_SIZE).expect("spawn third tab");
        app
    }

    fn tab_ids(app: &App) -> Vec<SessionId> {
        app.tabs.iter().map(|tab| tab.sessions[0].id()).collect()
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
        option_code(KeyCode::Char(character))
    }

    /// The spelling a terminal that honours the keyboard enhancement flags reports.
    fn option_shift_digit(digit: char) -> KeyEvent {
        key_code(
            KeyCode::Char(digit),
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        )
    }

    fn option_code(code: KeyCode) -> KeyEvent {
        key_code(code, KeyModifiers::ALT)
    }

    fn key_code(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new_with_kind(code, modifiers, KeyEventKind::Press)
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
