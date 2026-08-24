use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use tui_term::widget::{Cursor, PseudoTerminal, Screen as TerminalScreen};

use crate::{
    agent_icons::{self, AgentIcons},
    app::{App, RAIL_WIDTH, SHIFTED_DIGITS},
    config::Theme,
    picker::{PanePicker, Row},
    session::ViewportSize,
};

const TAB_BAR_HEIGHT: u16 = 1;
const RAIL_ITEM_HEIGHT: u16 = 3;
const ACTION_WIDTH: u16 = 3;
const ROLE_BORDER_GLYPH: &str = "┃";
const IDLE_BORDER_GLYPH: &str = "│";

const RENAME_CARET_GLYPH: &str = "▏";
/// The picker's preferred width, narrowed to fit a small terminal and never drawn below the
/// minimum, where the columns it needs would collide.
const PICKER_WIDTH: u16 = 64;
const PICKER_MIN_WIDTH: u16 = 24;
const PICKER_MIN_HEIGHT: u16 = 6;
const PICKER_PROMPT: &str = " > ";
const PICKER_CURRENT_GLYPH: &str = "●";
const SCROLLBACK_GLYPH: &str = "▲";
/// A frame around a single editable line: the line, and a border above and below it.
const PROMPT_HEIGHT: u16 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RailRole {
    Idle,
    Main,
    Drawer,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HitTarget {
    MainPane {
        area: Rect,
    },
    DrawerPane {
        area: Rect,
    },
    Tab {
        index: usize,
        area: Rect,
    },
    TabStrip {
        area: Rect,
    },
    NewTab {
        area: Rect,
    },
    Session {
        index: usize,
        area: Rect,
    },
    NewSession {
        area: Rect,
    },
    SessionRail {
        area: Rect,
    },
    /// The pane picker's frame, which swallows a click rather than letting it reach the pane the
    /// picker is floating over.
    Picker {
        area: Rect,
    },
    PickerRow {
        index: usize,
        area: Rect,
    },
    /// The pane rename's frame, which swallows a click the same way.
    Prompt {
        area: Rect,
    },
}

impl HitTarget {
    pub(crate) const fn area(self) -> Rect {
        match self {
            Self::MainPane { area }
            | Self::DrawerPane { area }
            | Self::Tab { area, .. }
            | Self::TabStrip { area }
            | Self::NewTab { area }
            | Self::Session { area, .. }
            | Self::SessionRail { area }
            | Self::Picker { area }
            | Self::PickerRow { area, .. }
            | Self::Prompt { area }
            | Self::NewSession { area } => area,
        }
    }

    pub(crate) const fn action(&self) -> Self {
        *self
    }
}

pub(crate) struct RenderedFrame {
    pub(crate) hit_targets: Vec<HitTarget>,
    pub(crate) cursor_position: Option<Position>,
}

pub(crate) fn render(
    frame: &mut Frame<'_>,
    app: &App,
    agent_icons: &AgentIcons,
    now: Instant,
) -> RenderedFrame {
    let area = frame.area();
    let [content, tab_bar] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(TAB_BAR_HEIGHT)]).areas(area);
    let drawer_width = app.drawer_width(area.width);
    let (main, drawer, rail, bottom_bar, drawer_bottom) = if app.drawer_is_visible() {
        let [main, upper_rail, drawer] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(RAIL_WIDTH),
            Constraint::Length(drawer_width),
        ])
        .areas(content);
        let [bottom_bar, lower_rail, drawer_bottom] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(RAIL_WIDTH),
            Constraint::Length(drawer_width),
        ])
        .areas(tab_bar);
        (
            main,
            Some(drawer),
            Rect::new(
                upper_rail.x,
                upper_rail.y,
                upper_rail.width,
                upper_rail.height.saturating_add(lower_rail.height),
            ),
            bottom_bar,
            Some(drawer_bottom),
        )
    } else {
        let [main, upper_rail] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(RAIL_WIDTH)])
                .areas(content);
        let [bottom_bar, lower_rail] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(RAIL_WIDTH)])
                .areas(tab_bar);
        (
            main,
            None,
            Rect::new(
                upper_rail.x,
                upper_rail.y,
                upper_rail.width,
                upper_rail.height.saturating_add(lower_rail.height),
            ),
            bottom_bar,
            None,
        )
    };

    frame.render_widget(Block::new().style(Style::new().bg(app.theme.canvas)), main);
    if main.width > 0 && main.height > 0 {
        let tab = app.active_tab();
        let parser = tab.sessions[tab.main_session].parser.read();
        render_terminal(frame, parser.screen(), main);
        render_scrollback_marker(frame, &app.theme, parser.screen().scrollback(), main);
        if tab.focused_session_index() == tab.main_session {
            render_pane_title(
                frame,
                &app.theme,
                tab.sessions[tab.main_session].name(),
                main,
            );
        }
    }

    let mut targets = vec![HitTarget::MainPane { area: main }];
    if let Some(drawer) = drawer {
        frame.render_widget(
            Block::new().style(Style::new().bg(app.theme.canvas)),
            drawer,
        );
        if drawer.width > 0
            && drawer.height > 0
            && let Some(index) = app.active_tab().drawer_session
        {
            let tab = app.active_tab();
            let parser = tab.sessions[index].parser.read();
            render_terminal(frame, parser.screen(), drawer);
            render_scrollback_marker(frame, &app.theme, parser.screen().scrollback(), drawer);
            if tab.focused_session_index() == index {
                render_pane_title(frame, &app.theme, tab.sessions[index].name(), drawer);
            }
        }
        targets.push(HitTarget::DrawerPane { area: drawer });
    }

    targets.extend(render_tabs(frame, app, bottom_bar, now));
    if let Some(drawer_bottom) = drawer_bottom {
        frame.render_widget(
            Block::new().style(Style::new().bg(app.theme.chrome)),
            drawer_bottom,
        );
    }
    targets.extend(render_rail(frame, app, agent_icons, rail, now));
    let mut cursor_position = focused_cursor_position(area, app);
    // The picker floats over the finished screen, and takes the cursor with it so that it blinks
    // where the query is being typed rather than in a pane nobody is looking at.
    // The picker and the pane rename are the same piece of furniture, and never both open.
    let overlay = match (app.pane_picker(), app.renaming_pane()) {
        (Some(picker), _) => Some(render_picker(frame, app, picker, area)),
        (None, Some((buffer, fallback))) => Some(render_pane_rename(
            frame, &app.theme, buffer, fallback, area,
        )),
        (None, None) => None,
    };
    if let Some(drawn) = overlay {
        cursor_position = None;
        if let Some(drawn) = drawn {
            targets.splice(0..0, drawn.targets);
            cursor_position = drawn.caret;
        }
    }
    if let Some(position) = cursor_position {
        frame.set_cursor_position(position);
    }
    RenderedFrame {
        hit_targets: targets,
        cursor_position,
    }
}

/// The name a pane was given, drawn over the top of it while it holds the keyboard. A pane that was
/// never named shows nothing, which is most of them.
///
/// The label sits on the pane's first row rather than pushing the shell's output down: reserving a
/// row would resize the shell every time the focus moved, and reflow a program that was minding its
/// own business.
fn render_pane_title(frame: &mut Frame<'_>, theme: &Theme, name: Option<&str>, area: Rect) {
    let Some(name) = name else {
        return;
    };
    if area.width == 0 || area.height == 0 {
        return;
    }
    let label = format!(" {name} ");
    let width = u16::try_from(Line::from(label.as_str()).width())
        .unwrap_or(u16::MAX)
        .min(area.width);
    frame.render_widget(
        Paragraph::new(label).style(
            Style::new()
                .fg(theme.chrome)
                .bg(theme.active)
                .add_modifier(Modifier::BOLD),
        ),
        Rect::new(area.x, area.y, width, 1),
    );
}

/// How far back a pane is looking, drawn at its top right, opposite the pane name. A pane that has
/// been scrolled has stopped following its shell, and nothing else on screen would say why.
fn render_scrollback_marker(frame: &mut Frame<'_>, theme: &Theme, lines: usize, area: Rect) {
    if lines == 0 || area.width == 0 || area.height == 0 {
        return;
    }
    let label = format!(" {SCROLLBACK_GLYPH} {lines} ");
    let width = u16::try_from(Line::from(label.as_str()).width()).unwrap_or(u16::MAX);
    if width > area.width {
        return;
    }
    frame.render_widget(
        Paragraph::new(label).style(
            Style::new()
                .fg(theme.chrome)
                .bg(theme.active)
                .add_modifier(Modifier::BOLD),
        ),
        Rect::new(area.right() - width, area.y, width, 1),
    );
}

fn render_terminal(frame: &mut Frame<'_>, screen: &vt100::Screen, area: Rect) {
    frame.render_widget(
        PseudoTerminal::new(screen).cursor(Cursor::default().visibility(false)),
        area,
    );
}

fn focused_cursor_position(area: Rect, app: &App) -> Option<Position> {
    if !app.terminal_focused() {
        return None;
    }
    let tab = app.active_tab();
    let index = tab.focused_session_index();
    let sizes = pane_sizes(area, app);
    let pane = if index == tab.main_session {
        Rect::new(area.x, area.y, sizes.main.cols, sizes.main.rows)
    } else if app.drawer_is_visible() {
        Rect::new(
            area.x
                .saturating_add(sizes.main.cols)
                .saturating_add(RAIL_WIDTH),
            area.y,
            sizes.drawer.cols,
            sizes.drawer.rows,
        )
    } else {
        return None;
    };
    let parser = tab.sessions[index].parser.read();
    let screen = parser.screen();
    // The cursor sits on the live rows, which are not the ones being looked at.
    if TerminalScreen::hide_cursor(screen) || screen.scrollback() > 0 {
        return None;
    }
    let (row, column) = TerminalScreen::cursor_position(screen);
    (row < pane.height && column < pane.width)
        .then_some(Position::new(pane.x + column, pane.y + row))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PaneSizes {
    pub(crate) main: ViewportSize,
    pub(crate) drawer: ViewportSize,
}

pub(crate) fn viewport_size(area: Rect) -> ViewportSize {
    ViewportSize::new(
        area.height.saturating_sub(TAB_BAR_HEIGHT),
        area.width.saturating_sub(RAIL_WIDTH),
    )
}

pub(crate) fn pane_sizes(area: Rect, app: &App) -> PaneSizes {
    let rows = area.height.saturating_sub(TAB_BAR_HEIGHT);
    let workspace_columns = area.width.saturating_sub(RAIL_WIDTH);
    let drawer_width = app.drawer_width(area.width);
    PaneSizes {
        main: ViewportSize::new(
            rows,
            workspace_columns.saturating_sub(if app.drawer_is_visible() {
                drawer_width
            } else {
                0
            }),
        ),
        drawer: ViewportSize::new(rows, drawer_width),
    }
}

/// The key that selects the rail item at `index`: the select modifier and a bare digit, so only
/// the first nine items carry a hint.
fn rail_hint(index: usize) -> Option<char> {
    let position = u32::try_from(index).ok().filter(|position| *position < 9)?;
    char::from_digit(position + 1, 10)
}

/// The key that selects the tab at `index`. Tabs are reached with shift as well, so the hint shows
/// the character that combination produces, taken from the same table the dispatch matches against
/// rather than restated here.
fn tab_hint(index: usize) -> Option<char> {
    SHIFTED_DIGITS.get(index).copied()
}

pub(crate) const fn contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x
        && x < area.x.saturating_add(area.width)
        && y >= area.y
        && y < area.y.saturating_add(area.height)
}

pub(crate) fn attention_is_visible(app: &App, screen: Rect) -> bool {
    if !app.has_attention() || screen.width <= RAIL_WIDTH {
        return false;
    }
    let drawer_width = if app.drawer_is_visible() {
        app.drawer_width(screen.width)
    } else {
        0
    };
    let tab_bar_width = screen
        .width
        .saturating_sub(RAIL_WIDTH)
        .saturating_sub(drawer_width);
    let available_for_tabs = tab_bar_width.saturating_sub(ACTION_WIDTH);
    if available_for_tabs == 0 {
        return false;
    }

    let tab_width = |index: usize| {
        Line::from(app.tabs[index].title.as_str())
            .width()
            .saturating_add(2)
            .min(u16::MAX as usize) as u16
    };
    let mut first_visible = app.active_tab;
    let mut occupied = tab_width(first_visible);
    while first_visible > 0 {
        let previous_width = tab_width(first_visible - 1);
        if occupied.saturating_add(previous_width) > available_for_tabs {
            break;
        }
        occupied = occupied.saturating_add(previous_width);
        first_visible -= 1;
    }

    let mut used = 0;
    for (index, tab) in app.tabs.iter().enumerate().skip(first_visible) {
        let width = tab_width(index);
        let rendered_width = width.min(available_for_tabs.saturating_sub(used));
        if rendered_width == 0 {
            break;
        }
        if tab.attention_since().is_some() {
            return true;
        }
        used = used.saturating_add(rendered_width);
        if rendered_width < width {
            break;
        }
    }
    false
}

/// How far a breath carries a surface towards the attention colour, at the bottom and the top of
/// it. A tab is lettered in the dark ink the accents were picked for, so it goes bright and stays
/// bright enough to read against for the whole breath. A rail item carries the running program's
/// own colour, which is light and not ours to change, so it only ever takes a tint.
const TAB_PULSE: Pulse = Pulse(0.75, 1.0);
const RAIL_PULSE: Pulse = Pulse(0.10, 0.34);

#[derive(Clone, Copy)]
struct Pulse(f64, f64);

fn attention_background(
    base: Color,
    since: Instant,
    now: Instant,
    animated: bool,
    theme: &Theme,
    pulse: Pulse,
) -> Color {
    const PERIOD: Duration = Duration::from_millis(1_600);
    let Pulse(quietest, loudest) = pulse;
    let wave = if animated {
        let phase = now.saturating_duration_since(since).as_secs_f64() / PERIOD.as_secs_f64();
        0.5 + 0.5 * (phase * std::f64::consts::TAU).cos()
    } else {
        1.0
    };
    blend_rgb(
        base,
        theme.attention,
        quietest + (loudest - quietest) * wave,
    )
}

fn blend_rgb(base: Color, target: Color, amount: f64) -> Color {
    let (Color::Rgb(base_r, base_g, base_b), Color::Rgb(target_r, target_g, target_b)) =
        (base, target)
    else {
        return target;
    };
    let blend = |from: u8, to: u8| {
        (f64::from(from) + (f64::from(to) - f64::from(from)) * amount).round() as u8
    };
    Color::Rgb(
        blend(base_r, target_r),
        blend(base_g, target_g),
        blend(base_b, target_b),
    )
}

fn render_tabs(frame: &mut Frame<'_>, app: &App, area: Rect, now: Instant) -> Vec<HitTarget> {
    frame.render_widget(Block::new().style(Style::new().bg(app.theme.chrome)), area);
    if area.width == 0 {
        return Vec::new();
    }

    let available_for_tabs = area.width.saturating_sub(ACTION_WIDTH);
    let renaming = app.renaming_tab();
    let tab_width = |index: usize| {
        // A rename is edited inside the tab, so the tab has to grow and shrink with the text. The
        // extra column past the padding is the caret.
        let (text, padding) = match renaming {
            Some((tab, buffer)) if tab == index => (buffer, 3),
            _ => (app.tabs[index].title.as_str(), 2),
        };
        Line::from(text)
            .width()
            .saturating_add(padding)
            .min(u16::MAX as usize) as u16
    };
    let mut first_visible = app.active_tab;
    let mut occupied = tab_width(first_visible);
    while first_visible > 0 {
        let previous_width = tab_width(first_visible - 1);
        if occupied.saturating_add(previous_width) > available_for_tabs {
            break;
        }
        occupied = occupied.saturating_add(previous_width);
        first_visible -= 1;
    }

    let mut targets = Vec::new();
    let mut x = area.x;
    let tabs_end = area.x.saturating_add(available_for_tabs);
    for (index, tab) in app.tabs.iter().enumerate().skip(first_visible) {
        let remaining = tabs_end.saturating_sub(x);
        let width = tab_width(index).min(remaining);
        if width == 0 {
            break;
        }
        let tab_area = Rect::new(x, area.y, width, area.height);
        let selected = index == app.active_tab;
        let dragging = app.dragged_tab_index() == Some(index);
        let attention = tab.attention_since().map(|since| {
            attention_background(
                if selected {
                    app.theme.active
                } else {
                    app.theme.chrome
                },
                since,
                now,
                app.terminal_focused(),
                &app.theme,
                TAB_PULSE,
            )
        });
        let editing = matches!(renaming, Some((tab, _)) if tab == index);
        let style = if editing {
            Style::new()
                .fg(app.theme.text)
                .bg(app.theme.drag_surface)
                .add_modifier(Modifier::BOLD)
        } else if dragging {
            Style::new()
                .fg(app.theme.canvas)
                .bg(app.theme.drag)
                .add_modifier(Modifier::BOLD)
        } else if let Some(background) = attention {
            // A tab that is calling is bright for the whole of its breath, so it takes the dark
            // ink whether it is the selected tab or not; the grey it used to keep was all but
            // invisible against the colour behind it. Weight is what still tells the two apart.
            let style = Style::new().fg(app.theme.chrome).bg(background);
            if selected {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            }
        } else if selected {
            Style::new()
                .fg(app.theme.chrome)
                .bg(app.theme.active)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(app.theme.muted).bg(app.theme.chrome)
        };
        let line = if let Some((_, buffer)) = renaming.filter(|(tab, _)| *tab == index) {
            Line::from(vec![
                Span::raw(" "),
                Span::raw(buffer),
                Span::styled(
                    RENAME_CARET_GLYPH,
                    Style::new().fg(app.theme.drag).add_modifier(Modifier::BOLD),
                ),
                Span::raw(" "),
            ])
        } else if let Some(hint) = tab_hint(index).filter(|_| app.shortcut_hints_visible()) {
            let label = tab
                .title
                .split_once(' ')
                .map_or(tab.title.as_str(), |(_, label)| label);
            Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    hint.to_string(),
                    Style::new()
                        .fg(app.theme.drag)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                ),
                Span::raw(" "),
                Span::raw(label),
                Span::raw(" "),
            ])
        } else {
            Line::from(format!(" {} ", tab.title))
        };
        frame.render_widget(Paragraph::new(line).style(style), tab_area);
        targets.push(HitTarget::Tab {
            index,
            area: tab_area,
        });
        x = x.saturating_add(width);
        if width < tab_width(index) {
            break;
        }
    }

    let plus_area = Rect::new(
        x.min(area.right().saturating_sub(1)),
        area.y,
        ACTION_WIDTH.min(area.right().saturating_sub(x)),
        area.height,
    );
    if plus_area.width > 0 {
        frame.render_widget(
            Paragraph::new("+").alignment(Alignment::Center).style(
                Style::new()
                    .fg(app.theme.text)
                    .bg(app.theme.chrome)
                    .add_modifier(Modifier::BOLD),
            ),
            plus_area,
        );
        if app.shortcut_hints_visible() && plus_area.width >= 2 {
            frame.render_widget(
                Paragraph::new("N").style(
                    Style::new()
                        .fg(app.theme.drag)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                ),
                Rect::new(plus_area.x, plus_area.y, 1, plus_area.height),
            );
        }
        targets.push(HitTarget::NewTab { area: plus_area });
    }
    targets.push(HitTarget::TabStrip { area });

    targets
}

fn render_rail(
    frame: &mut Frame<'_>,
    app: &App,
    agent_icons: &AgentIcons,
    area: Rect,
    now: Instant,
) -> Vec<HitTarget> {
    frame.render_widget(
        Block::new()
            .borders(Borders::LEFT)
            .border_style(Style::new().fg(app.theme.muted))
            .style(Style::new().bg(app.theme.rail)),
        area,
    );
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }

    let tab = app.active_tab();
    let reserved = RAIL_ITEM_HEIGHT;
    let visible_slots = area.height.saturating_sub(reserved) / RAIL_ITEM_HEIGHT;
    let visible_slots = visible_slots as usize;
    let selected = tab.selected_rail_session();
    let first_visible = selected.saturating_add(1).saturating_sub(visible_slots);
    let drawer_session = if app.drawer_is_visible() {
        tab.drawer_session
    } else {
        None
    };

    let mut targets = Vec::new();
    let mut y = area.y;
    for (index, session) in tab
        .sessions
        .iter()
        .enumerate()
        .skip(first_visible)
        .take(visible_slots)
    {
        let item_area = Rect::new(area.x, y, area.width, RAIL_ITEM_HEIGHT);
        let role = if index == tab.main_session {
            RailRole::Main
        } else if drawer_session == Some(index) {
            RailRole::Drawer
        } else {
            RailRole::Idle
        };
        let dragging = app.dragged_session_index() == Some(index);
        let icon = session.icon();
        let foreground = if session.is_finished() {
            app.theme.muted
        } else {
            icon.color
        };
        let attention = session.attention_since().map(|since| {
            attention_background(
                app.theme.rail,
                since,
                now,
                app.terminal_focused(),
                &app.theme,
                RAIL_PULSE,
            )
        });
        let agent = icon
            .agent
            .filter(|_| !session.is_finished() && agent_icons.is_enabled());
        let glyph = if agent.is_some() { "" } else { icon.glyph };
        render_rail_item(
            &app.theme,
            frame,
            item_area,
            RailItem {
                glyph,
                foreground,
                role,
                dragging,
                attention,
            },
        );
        if let Some(agent) = agent {
            agent_icons.render(frame, agent, rail_agent_icon_area(item_area, role));
        }
        if app.shortcut_hints_visible()
            && let Some(hint) = rail_hint(index)
        {
            render_rail_hint(frame, item_area, hint, &app.theme);
        }
        targets.push(HitTarget::Session {
            index,
            area: item_area,
        });
        y = y.saturating_add(RAIL_ITEM_HEIGHT);
    }

    if y.saturating_add(RAIL_ITEM_HEIGHT) <= area.bottom() {
        let plus_area = Rect::new(area.x, y, area.width, RAIL_ITEM_HEIGHT);
        render_rail_item(
            &app.theme,
            frame,
            plus_area,
            RailItem {
                glyph: "+",
                foreground: app.theme.active,
                role: RailRole::Idle,
                dragging: false,
                attention: None,
            },
        );
        if app.shortcut_hints_visible() {
            render_rail_hint(frame, plus_area, 'n', &app.theme);
        }
        targets.push(HitTarget::NewSession { area: plus_area });
    }

    targets.push(HitTarget::SessionRail { area });

    targets
}

fn rail_agent_icon_area(area: Rect, role: RailRole) -> Rect {
    let border_width = if role == RailRole::Drawer { 2 } else { 1 };
    let content_width = area.width.saturating_sub(border_width);
    let preferred_width = if role == RailRole::Drawer {
        agent_icons::BORDERED_WIDTH
    } else {
        agent_icons::WIDTH
    };
    let width = preferred_width.min(content_width);
    let height = agent_icons::HEIGHT.min(area.height);
    Rect::new(
        area.x
            .saturating_add(area.width.min(1))
            .saturating_add(content_width.saturating_sub(width) / 2),
        area.y
            .saturating_add(area.height.saturating_sub(height) / 2),
        width,
        height,
    )
}

fn render_rail_hint(frame: &mut Frame<'_>, rail_item_area: Rect, hint: char, theme: &Theme) {
    if rail_item_area.x == 0 || rail_item_area.height == 0 {
        return;
    }

    let content_y = rail_item_area
        .y
        .saturating_add(rail_item_area.height.saturating_sub(1) / 2);
    let hint_area = Rect::new(rail_item_area.x - 1, content_y, 1, 1);
    frame.render_widget(
        Paragraph::new(hint.to_string()).style(
            Style::new()
                .fg(theme.drag)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        ),
        hint_area,
    );
}

/// How one rail item looks, bundled so the renderer keeps a readable signature.
struct RailItem {
    glyph: &'static str,
    foreground: Color,
    role: RailRole,
    dragging: bool,
    attention: Option<Color>,
}

fn render_rail_item(theme: &Theme, frame: &mut Frame<'_>, area: Rect, item: RailItem) {
    let RailItem {
        glyph,
        foreground,
        role,
        dragging,
        attention,
    } = item;
    if area.width == 0 || area.height == 0 {
        return;
    }

    let background = if dragging {
        theme.drag_surface
    } else {
        attention.unwrap_or(theme.rail)
    };
    frame.render_widget(Block::new().style(Style::new().bg(background)), area);

    let content_y = area.y.saturating_add(area.height.saturating_sub(1) / 2);
    let glyph_area = Rect::new(
        area.x,
        content_y,
        RAIL_WIDTH.min(area.width),
        1.min(area.height),
    );
    frame.render_widget(
        Paragraph::new(glyph)
            .alignment(Alignment::Center)
            .style(Style::new().fg(foreground).bg(background)),
        glyph_area,
    );

    let (left_symbol, left_foreground) = match (dragging, role) {
        (true, _) => (IDLE_BORDER_GLYPH, theme.drag),
        (false, RailRole::Main) => (ROLE_BORDER_GLYPH, theme.rail_role_border),
        (false, RailRole::Idle | RailRole::Drawer) => (IDLE_BORDER_GLYPH, theme.muted),
    };
    paint_rail_border(
        frame,
        area,
        area.x,
        left_symbol,
        left_foreground,
        background,
    );
    if !dragging && role == RailRole::Drawer {
        paint_rail_border(
            frame,
            area,
            area.right() - 1,
            ROLE_BORDER_GLYPH,
            theme.rail_role_border,
            background,
        );
    }
}

/// What the picker overlay contributed to the frame: the places a click can land, and where the
/// cursor belongs while the query is being typed.
struct PickerOverlay {
    targets: Vec<HitTarget>,
    caret: Option<Position>,
}

/// Draws a frame floating over the finished screen and returns it with the area inside it. The
/// picker and the pane rename share this so the two read as one piece of furniture. Returns nothing
/// when the terminal is too small to hold one: the caller is still open and still owns the
/// keyboard, there is simply nowhere to put it.
fn render_floating_frame(
    frame: &mut Frame<'_>,
    theme: &Theme,
    area: Rect,
    title: &'static str,
    wanted_height: u16,
) -> Option<(Rect, Rect)> {
    let width = PICKER_WIDTH.min(area.width.saturating_sub(4));
    if width < PICKER_MIN_WIDTH || area.height < PICKER_MIN_HEIGHT.saturating_add(2) {
        return None;
    }
    let height = wanted_height.clamp(PROMPT_HEIGHT, area.height.saturating_sub(2));
    // A third of the way down rather than dead centre, which leaves a list room to grow downwards
    // without the whole frame shifting under the reader as the query narrows it.
    let frame_area = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 3,
        width,
        height,
    );

    let block = Block::bordered()
        .border_style(Style::new().fg(theme.muted))
        .title(Span::styled(
            title,
            Style::new().fg(theme.active).add_modifier(Modifier::BOLD),
        ))
        .style(Style::new().bg(theme.chrome).fg(theme.text));
    let inner = block.inner(frame_area);
    // The frame covers live terminal output, so the cells underneath have to go before it is drawn.
    frame.render_widget(Clear, frame_area);
    frame.render_widget(block, frame_area);
    (inner.width > 0 && inner.height > 0).then_some((frame_area, inner))
}

/// Draws the pane rename over the finished screen. The rail has no room to edit a name in place the
/// way a tab does, so the editor floats in the picker's frame instead.
fn render_pane_rename(
    frame: &mut Frame<'_>,
    theme: &Theme,
    buffer: &str,
    fallback: &str,
    area: Rect,
) -> Option<PickerOverlay> {
    let (frame_area, inner) =
        render_floating_frame(frame, theme, area, " name this pane ", PROMPT_HEIGHT)?;
    let caret = render_prompt_line(
        frame,
        theme,
        buffer,
        fallback,
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    Some(PickerOverlay {
        targets: vec![HitTarget::Prompt { area: frame_area }],
        caret,
    })
}

/// The editable line. An empty buffer shows the name the pane falls back to, so that leaving it
/// empty reads as a choice rather than as a blank.
fn render_prompt_line(
    frame: &mut Frame<'_>,
    theme: &Theme,
    buffer: &str,
    fallback: &str,
    area: Rect,
) -> Option<Position> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let prompt = Span::styled(
        PICKER_PROMPT,
        Style::new().fg(theme.active).add_modifier(Modifier::BOLD),
    );
    let typed = Line::from(vec![prompt.clone(), Span::raw(buffer.to_owned())]);
    let caret_at = u16::try_from(typed.width()).unwrap_or(u16::MAX);
    let line = if buffer.is_empty() {
        Line::from(vec![
            prompt,
            Span::styled(
                fallback.to_owned(),
                Style::new().fg(theme.muted).add_modifier(Modifier::ITALIC),
            ),
        ])
    } else {
        typed
    };
    frame.render_widget(
        Paragraph::new(line).style(Style::new().fg(theme.text).bg(theme.chrome)),
        area,
    );
    (caret_at < area.width).then(|| Position::new(area.x.saturating_add(caret_at), area.y))
}

/// Draws the pane picker in a frame floating over the finished screen. Returns nothing when the
/// terminal is too small to hold one: the picker is still open and still owns the keyboard, there is
/// simply nowhere to put it.
fn render_picker(
    frame: &mut Frame<'_>,
    app: &App,
    picker: &PanePicker,
    area: Rect,
) -> Option<PickerOverlay> {
    let rows = u16::try_from(picker.rows().len())
        .unwrap_or(u16::MAX)
        .max(1);
    // The query line, the list, and the frame around the pair.
    let height = rows.saturating_add(3).max(PICKER_MIN_HEIGHT);
    let (frame_area, inner) = render_floating_frame(frame, &app.theme, area, " panes ", height)?;

    let [query_area, list_area] =
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
    let caret = render_picker_query(frame, app, picker, query_area);
    let mut targets = render_picker_rows(frame, app, picker, list_area);
    // Last, so a click on a row is found before the frame that swallows the rest.
    targets.push(HitTarget::Picker { area: frame_area });
    Some(PickerOverlay { targets, caret })
}

fn render_picker_query(
    frame: &mut Frame<'_>,
    app: &App,
    picker: &PanePicker,
    area: Rect,
) -> Option<Position> {
    if area.width == 0 || area.height == 0 {
        return None;
    }
    let style = Style::new().fg(app.theme.text).bg(app.theme.chrome);
    let line = Line::from(vec![
        Span::styled(
            PICKER_PROMPT,
            Style::new()
                .fg(app.theme.active)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(picker.query().to_owned()),
    ]);
    let used = u16::try_from(line.width()).unwrap_or(u16::MAX);
    frame.render_widget(Paragraph::new(line).style(style), area);
    (used < area.width).then(|| Position::new(area.x.saturating_add(used), area.y))
}

fn render_picker_rows(
    frame: &mut Frame<'_>,
    app: &App,
    picker: &PanePicker,
    area: Rect,
) -> Vec<HitTarget> {
    let mut targets = Vec::new();
    if area.width == 0 || area.height == 0 {
        return targets;
    }
    if picker.rows().is_empty() {
        frame.render_widget(
            Paragraph::new(" no pane matches").style(
                Style::new()
                    .fg(app.theme.muted)
                    .bg(app.theme.chrome)
                    .add_modifier(Modifier::ITALIC),
            ),
            area,
        );
        return targets;
    }

    // The list scrolls only as far as it must to keep the selection in view, so the hierarchy above
    // it stays put while the selection moves through a tab.
    let visible = area.height as usize;
    let selected_row = picker.selected();
    let first = selected_row.saturating_add(1).saturating_sub(visible);
    for (offset, row) in picker.rows().iter().enumerate().skip(first).take(visible) {
        let Ok(down) = u16::try_from(offset - first) else {
            break;
        };
        let row_area = Rect::new(area.x, area.y.saturating_add(down), area.width, 1);
        let selected = picker.is_selected(offset);
        match row {
            Row::Tab { tab } => render_picker_tab(frame, app, picker, *tab, selected, row_area),
            Row::Pane { index } => {
                render_picker_pane(frame, app, picker, *index, selected, row_area);
            }
        }
        // Headers are choosable too, so every row is somewhere a click can land.
        targets.push(HitTarget::PickerRow {
            index: offset,
            area: row_area,
        });
    }
    targets
}

fn render_picker_tab(
    frame: &mut Frame<'_>,
    app: &App,
    picker: &PanePicker,
    tab: usize,
    selected: bool,
    area: Rect,
) {
    let background = if selected {
        app.theme.active
    } else {
        app.theme.chrome
    };
    // The tab the keyboard is on is marked by weight rather than by a glyph, which would cost the
    // column that sets the headers apart from the panes indented under them.
    let base = Style::new()
        .fg(if selected {
            app.theme.chrome
        } else if picker.tab_is_current(tab) {
            app.theme.text
        } else {
            app.theme.muted
        })
        .bg(background)
        .add_modifier(Modifier::BOLD);
    let accent = if selected {
        base.add_modifier(Modifier::UNDERLINED)
    } else {
        Style::new()
            .fg(app.theme.drag)
            .bg(background)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };
    frame.render_widget(Block::new().style(Style::new().bg(background)), area);
    let mut spans = vec![Span::styled(" ", base)];
    spans.extend(highlighted(
        picker.tab_title(tab),
        picker.tab_matches(tab),
        base,
        accent,
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(base), area);
}

fn render_picker_pane(
    frame: &mut Frame<'_>,
    app: &App,
    picker: &PanePicker,
    index: usize,
    selected: bool,
    area: Rect,
) {
    let pane = &picker.panes()[index];
    let candidate = picker.candidate_of(pane);
    let background = if selected {
        app.theme.active
    } else {
        app.theme.chrome
    };
    let foreground = if selected {
        app.theme.chrome
    } else if candidate.attention {
        app.theme.attention
    } else {
        app.theme.text
    };
    let base = Style::new().fg(foreground).bg(background);
    let accent = if selected {
        base.add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        Style::new()
            .fg(app.theme.drag)
            .bg(background)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    };
    frame.render_widget(Block::new().style(Style::new().bg(background)), area);

    let marker = if selected {
        app.theme.chrome
    } else {
        app.theme.active
    };
    let mut spans = vec![
        Span::styled(" ", base),
        Span::styled(
            if candidate.current {
                PICKER_CURRENT_GLYPH
            } else {
                " "
            },
            Style::new().fg(marker).bg(background),
        ),
        Span::styled(" ", base),
        Span::styled(
            candidate.glyph,
            if selected {
                base
            } else {
                Style::new().fg(candidate.color).bg(background)
            },
        ),
        Span::styled(" ", base),
    ];
    spans.extend(highlighted(
        &candidate.label,
        &pane.label_matches,
        base,
        accent,
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)).style(base), area);

    // Where the pane is showing, in a fixed column at the right. The picker reaches panes that are
    // running with nothing on screen, so saying which those are is the point.
    let placement = candidate.placement.label();
    // One column wider than the word, so it never sits flush against the frame.
    let placement_width = u16::try_from(placement.len().saturating_add(1)).unwrap_or(u16::MAX);
    if area.width > placement_width {
        frame.render_widget(
            Paragraph::new(placement).style(if selected {
                base
            } else {
                Style::new().fg(app.theme.muted).bg(background)
            }),
            Rect::new(
                area.right().saturating_sub(placement_width),
                area.y,
                placement_width,
                1,
            ),
        );
    }
}

/// Splits text into spans so that the characters the query matched are drawn in `accent`. Offsets
/// count characters, which is what skim reports.
fn highlighted(text: &str, matches: &[usize], base: Style, accent: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_matched = false;
    for (index, character) in text.chars().enumerate() {
        let matched = matches.contains(&index);
        if matched != run_matched && !run.is_empty() {
            spans.push(Span::styled(
                std::mem::take(&mut run),
                if run_matched { accent } else { base },
            ));
        }
        run_matched = matched;
        run.push(character);
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, if run_matched { accent } else { base }));
    }
    spans
}

fn paint_rail_border(
    frame: &mut Frame<'_>,
    area: Rect,
    x: u16,
    symbol: &'static str,
    foreground: Color,
    background: Color,
) {
    for y in area.y..area.bottom() {
        if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
            cell.set_symbol(symbol)
                .set_fg(foreground)
                .set_bg(background);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::EventSender;
    use ratatui::{
        Terminal,
        backend::TestBackend,
        crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    };

    #[test]
    fn viewport_reserves_bottom_bar_and_closed_right_rail() {
        assert_eq!(
            viewport_size(Rect::new(0, 0, 100, 30)),
            ViewportSize::new(29, 95)
        );
    }

    #[test]
    fn open_drawer_reduces_only_the_main_viewport() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn main shell for layout test");
        open_drawer(&mut app);

        assert_eq!(
            pane_sizes(Rect::new(0, 0, 100, 30), &app),
            PaneSizes {
                main: ViewportSize::new(29, 55),
                drawer: ViewportSize::new(29, 40),
            }
        );
    }

    #[test]
    fn open_drawer_places_the_rail_between_main_and_drawer() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn main shell for render test");
        open_drawer(&mut app);
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut targets = Vec::new();

        terminal
            .draw(|frame| {
                targets = render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
            })
            .unwrap();

        assert!(targets.contains(&HitTarget::MainPane {
            area: Rect::new(0, 0, 55, 29)
        }));
        assert!(targets.contains(&HitTarget::SessionRail {
            area: Rect::new(55, 0, 5, 30)
        }));

        assert!(targets.contains(&HitTarget::DrawerPane {
            area: Rect::new(60, 0, 40, 29)
        }));
    }
    #[test]
    fn focused_shell_controls_terminal_cursor_visibility() {
        crate::session::silence_spawned_shells();
        let app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for cursor visibility test");
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        app.active_tab().sessions[0]
            .parser
            .write()
            .process(b"\x1b[2J\x1b[5;6H\x1b[?25l");
        terminal
            .draw(|frame| {
                let _ = render(frame, &app, &AgentIcons::disabled(), Instant::now());
            })
            .unwrap();
        assert!(!terminal.backend().cursor_visible());

        app.active_tab().sessions[0]
            .parser
            .write()
            .process(b"\x1b[?25h");
        terminal
            .draw(|frame| {
                let _ = render(frame, &app, &AgentIcons::disabled(), Instant::now());
            })
            .unwrap();
        assert!(terminal.backend().cursor_visible());
        assert_eq!(terminal.backend().cursor_position(), (5, 4).into());
    }

    #[test]
    fn only_the_focused_pane_owns_the_terminal_cursor() {
        crate::session::silence_spawned_shells();
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn main shell for cursor test");
        open_drawer(&mut app);
        for session in &app.active_tab().sessions {
            session.parser.write().process(b"\x1b[2J\x1b[5;6H");
        }
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| {
                let _ = render(frame, &app, &AgentIcons::disabled(), Instant::now());
            })
            .unwrap();

        assert_ne!(rendered.buffer[(5, 4)].symbol(), "█");
        assert_ne!(rendered.buffer[(65, 4)].symbol(), "█");
        assert!(terminal.backend().cursor_visible());
        assert_eq!(terminal.backend().cursor_position(), (65, 4).into());
    }

    #[test]
    fn hit_testing_excludes_right_and_bottom_edges() {
        let area = Rect::new(4, 7, 3, 2);
        assert!(contains(area, 4, 7));
        assert!(contains(area, 6, 8));
        assert!(!contains(area, 7, 8));
        assert!(!contains(area, 6, 9));
    }

    #[test]
    fn agent_icons_are_centered_after_the_rail_border() {
        let area = Rect::new(10, 20, 5, 3);
        assert_eq!(
            rail_agent_icon_area(area, RailRole::Main),
            Rect::new(11, 20, 4, 3)
        );
        assert_eq!(
            rail_agent_icon_area(area, RailRole::Drawer),
            Rect::new(11, 20, 3, 3)
        );
    }

    #[test]
    fn rail_item_renders_the_process_color() {
        let color = Color::Rgb(255, 212, 59);
        let backend = TestBackend::new(5, 3);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| {
                render_rail_item(
                    &Theme::default(),
                    frame,
                    frame.area(),
                    RailItem {
                        glyph: "P",
                        foreground: color,
                        role: RailRole::Idle,
                        dragging: false,
                        attention: None,
                    },
                );
            })
            .unwrap();
        let glyph = &rendered.buffer[(2, 1)];

        assert_eq!(glyph.symbol(), "P");
        assert_eq!(glyph.fg, color);
        assert_eq!(glyph.bg, Theme::default().rail);
        for y in 0..3 {
            let edge = &rendered.buffer[(0, y)];
            assert_eq!(edge.symbol(), IDLE_BORDER_GLYPH);
            assert_eq!(edge.fg, Theme::default().muted);
            assert_eq!(edge.bg, Theme::default().rail);
        }
    }

    #[test]
    fn rail_roles_repaint_every_edge_row_consistently() {
        let process_color = Color::Rgb(116, 156, 205);
        let backend = TestBackend::new(10, 3);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| {
                render_rail_item(
                    &Theme::default(),
                    frame,
                    Rect::new(0, 0, 5, 3),
                    RailItem {
                        glyph: "M",
                        foreground: process_color,
                        role: RailRole::Main,
                        dragging: false,
                        attention: None,
                    },
                );
                render_rail_item(
                    &Theme::default(),
                    frame,
                    Rect::new(5, 0, 5, 3),
                    RailItem {
                        glyph: "D",
                        foreground: process_color,
                        role: RailRole::Drawer,
                        dragging: false,
                        attention: None,
                    },
                );
            })
            .unwrap();
        let main_glyph = &rendered.buffer[(2, 1)];
        let drawer_glyph = &rendered.buffer[(7, 1)];
        for y in 0..3 {
            let main_edge = &rendered.buffer[(0, y)];
            let drawer_edge = &rendered.buffer[(9, y)];
            assert_eq!(main_edge.symbol(), ROLE_BORDER_GLYPH);
            assert_eq!(main_edge.fg, Theme::default().rail_role_border);
            assert_eq!(main_edge.bg, Theme::default().rail);
            assert_eq!(drawer_edge.symbol(), ROLE_BORDER_GLYPH);
            assert_eq!(drawer_edge.fg, Theme::default().rail_role_border);
            assert_eq!(drawer_edge.bg, Theme::default().rail);
        }
        assert_eq!(main_glyph.bg, Theme::default().rail);
        assert_eq!(drawer_glyph.bg, Theme::default().rail);
    }

    /// The rename is edited in place inside the tab, so the tab bar has to show the buffer, mark a
    /// caret, and grow the tab to fit what is typed.
    #[test]
    fn a_rename_is_edited_inside_the_tab_itself() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn second tab");
        let untouched = app.tabs[0].title.clone();
        app.begin_tab_rename();
        for key in [KeyCode::Char('h'), KeyCode::Char('i')] {
            app.handle_shortcut_key(
                KeyEvent::new_with_kind(key, KeyModifiers::NONE, KeyEventKind::Press),
                Instant::now(),
            );
        }
        let (_, buffer) = app.renaming_tab().expect("renaming");
        let expected = buffer.to_owned();
        let mut targets = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        let rendered = terminal
            .draw(|frame| {
                targets = render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
            })
            .unwrap();

        let area = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Tab { index: 1, area } => Some(*area),
                _ => None,
            })
            .expect("the renamed tab must still be clickable");
        let row: String = (area.x..area.right())
            .map(|x| rendered.buffer[(x, area.y)].symbol())
            .collect();

        assert!(
            row.contains(&expected),
            "the tab must show the typed text, got {row:?}"
        );
        assert!(
            row.contains(RENAME_CARET_GLYPH),
            "the tab must show a caret, got {row:?}"
        );
        // Buffer, one space either side, and the caret.
        assert_eq!(area.width as usize, expected.chars().count() + 3);

        let first = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Tab { index: 0, area } => Some(*area),
                _ => None,
            })
            .expect("the other tab is still drawn");
        let first_row: String = (first.x..first.right())
            .map(|x| rendered.buffer[(x, first.y)].symbol())
            .collect();
        assert!(first_row.contains(untouched.as_str()));
        assert!(!first_row.contains(RENAME_CARET_GLYPH));
    }

    #[test]
    fn option_hints_mark_tabs_shells_and_creation_actions() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn second tab");
        app.add_session(ViewportSize::new(29, 95))
            .expect("spawn second rail session");
        show_shortcut_hints(&mut app);
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut targets = Vec::new();

        let rendered = terminal
            .draw(|frame| {
                targets = render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
            })
            .unwrap();

        for index in 0..2 {
            let expected = tab_hint(index).expect("a tab hint").to_string();
            let area = targets
                .iter()
                .find_map(|target| match target {
                    HitTarget::Tab {
                        index: target_index,
                        area,
                    } if *target_index == index => Some(*area),
                    _ => None,
                })
                .expect("hinted tab target");
            let hint = &rendered.buffer[(area.x + 1, area.y)];
            assert_eq!(hint.symbol(), expected);
            assert_eq!(hint.fg, Theme::default().drag);
        }

        for index in 0..2 {
            let expected = rail_hint(index).expect("a rail hint").to_string();
            let area = targets
                .iter()
                .find_map(|target| match target {
                    HitTarget::Session {
                        index: target_index,
                        area,
                    } if *target_index == index => Some(*area),
                    _ => None,
                })
                .expect("hinted rail target");
            let hint_x = area.x.checked_sub(1).expect("rail has room for hint");
            let hint = &rendered.buffer[(hint_x, area.y + 1)];
            let icon = &rendered.buffer[(area.x + 2, area.y + 1)];
            assert!(hint_x < area.x);
            assert_eq!(hint.symbol(), expected);
            assert_eq!(hint.fg, Theme::default().drag);
            assert_eq!(icon.symbol(), app.active_tab().sessions[index].icon().glyph);
            assert_ne!(icon.symbol(), expected);
        }

        let new_tab = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::NewTab { area } => Some(*area),
                _ => None,
            })
            .expect("new tab target");
        assert_eq!(rendered.buffer[(new_tab.x, new_tab.y)].symbol(), "N");
        assert_eq!(
            rendered.buffer[(new_tab.x, new_tab.y)].fg,
            Theme::default().drag
        );
        assert_eq!(rendered.buffer[(new_tab.x + 1, new_tab.y)].symbol(), "+");

        let new_session = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::NewSession { area } => Some(*area),
                _ => None,
            })
            .expect("new session target");
        let hint_x = new_session
            .x
            .checked_sub(1)
            .expect("rail has room for hint");
        assert_eq!(rendered.buffer[(hint_x, new_session.y + 1)].symbol(), "n");
        assert_eq!(
            rendered.buffer[(hint_x, new_session.y + 1)].fg,
            Theme::default().drag
        );
        assert_eq!(
            rendered.buffer[(new_session.x + 2, new_session.y + 1)].symbol(),
            "+"
        );
    }

    #[test]
    fn rail_role_borders_distinguish_main_and_drawer_shells() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn main shell");
        app.add_session(ViewportSize::new(29, 95))
            .expect("spawn drawer shell");
        let main_session = app.active_tab().main_session;
        let drawer_session = app
            .active_tab()
            .drawer_session
            .expect("drawer shell assigned");
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut targets = Vec::new();

        {
            let rendered = terminal
                .draw(|frame| {
                    targets =
                        render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
                })
                .unwrap();
            assert_eq!(
                rail_item_background(rendered.buffer, &targets, main_session),
                Theme::default().rail
            );
            assert_eq!(
                rail_item_left_border(rendered.buffer, &targets, main_session).fg,
                Theme::default().rail_role_border
            );
            assert_eq!(
                rail_item_left_border(rendered.buffer, &targets, main_session).symbol(),
                ROLE_BORDER_GLYPH
            );
            assert_eq!(
                rail_item_background(rendered.buffer, &targets, drawer_session),
                Theme::default().rail
            );
        }

        double_click_rail(&mut app);
        assert!(app.drawer_is_visible());
        {
            let rendered = terminal
                .draw(|frame| {
                    targets =
                        render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
                })
                .unwrap();
            assert_eq!(
                rail_item_background(rendered.buffer, &targets, main_session),
                Theme::default().rail
            );
            assert_eq!(
                rail_item_left_border(rendered.buffer, &targets, main_session).fg,
                Theme::default().rail_role_border
            );
            assert_eq!(
                rail_item_left_border(rendered.buffer, &targets, main_session).symbol(),
                ROLE_BORDER_GLYPH
            );
            assert_eq!(
                rail_item_background(rendered.buffer, &targets, drawer_session),
                Theme::default().rail
            );
            assert_eq!(
                rail_item_right_border(rendered.buffer, &targets, drawer_session).fg,
                Theme::default().rail_role_border
            );
            assert_eq!(
                rail_item_right_border(rendered.buffer, &targets, drawer_session).symbol(),
                ROLE_BORDER_GLYPH
            );
        }
    }

    #[test]
    fn dragged_rail_item_uses_grabbed_surface() {
        let backend = TestBackend::new(5, 3);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| {
                render_rail_item(
                    &Theme::default(),
                    frame,
                    frame.area(),
                    RailItem {
                        glyph: "P",
                        foreground: Theme::default().text,
                        role: RailRole::Main,
                        dragging: true,
                        attention: None,
                    },
                );
            })
            .unwrap();
        let glyph = &rendered.buffer[(2, 1)];
        for y in 0..3 {
            let edge = &rendered.buffer[(0, y)];
            assert_eq!(edge.symbol(), IDLE_BORDER_GLYPH);
            assert_eq!(edge.fg, Theme::default().drag);
            assert_eq!(edge.bg, Theme::default().drag_surface);
        }
        assert_eq!(glyph.bg, Theme::default().drag_surface);
    }

    #[test]
    fn attention_breathes_on_the_session_tile_and_tab() {
        let app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for attention test");
        let now = Instant::now();
        app.active_tab().sessions[0].mark_attention(now);
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut targets = Vec::new();

        let bright = terminal
            .draw(|frame| targets = render(frame, &app, &AgentIcons::disabled(), now).hit_targets)
            .unwrap();
        let theme = Theme::default();
        let Pulse(quietest, loudest) = RAIL_PULSE;
        assert_eq!(
            rail_item_background(bright.buffer, &targets, 0),
            blend_rgb(theme.rail, theme.attention, loudest),
            "a rail item only ever takes a tint, so the program's own icon stays readable on it"
        );
        let tab = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Tab { index: 0, area } => Some(*area),
                _ => None,
            })
            .expect("first tab target");
        assert_eq!(bright.buffer[(tab.x, tab.y)].bg, theme.attention);
        assert_eq!(bright.buffer[(tab.x, tab.y)].fg, theme.chrome);

        let dim = terminal
            .draw(|frame| {
                targets = render(
                    frame,
                    &app,
                    &AgentIcons::disabled(),
                    now + Duration::from_millis(800),
                )
                .hit_targets;
            })
            .unwrap();
        assert_eq!(
            rail_item_background(dim.buffer, &targets, 0),
            blend_rgb(theme.rail, theme.attention, quietest)
        );
        assert_ne!(
            rail_item_background(dim.buffer, &targets, 0),
            blend_rgb(theme.rail, theme.attention, loudest)
        );
        // The tab breathes between the accent it is selected in and the one calling it, and never
        // down into the ground, which is what used to swallow its lettering.
        assert_eq!(
            dim.buffer[(tab.x, tab.y)].bg,
            blend_rgb(theme.active, theme.attention, TAB_PULSE.0)
        );
        assert_eq!(dim.buffer[(tab.x, tab.y)].fg, theme.chrome);
    }

    /// WCAG relative luminance, so the tab bar can be held to a number rather than to an opinion.
    fn luminance(color: Color) -> f64 {
        let Color::Rgb(red, green, blue) = color else {
            panic!("the theme is written in RGB triples");
        };
        let channel = |value: u8| {
            let value = f64::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(red) + 0.7152 * channel(green) + 0.0722 * channel(blue)
    }

    fn contrast(one: Color, other: Color) -> f64 {
        let (one, other) = (luminance(one), luminance(other));
        (one.max(other) + 0.05) / (one.min(other) + 0.05)
    }

    /// Every state a tab can be drawn in, at both ends of the attention breath. A pulsing tab used
    /// to letter itself in grey on a colour of much the same lightness, which left the title all
    /// but unreadable for the half of every breath it spent at the loud end.
    #[test]
    fn a_tab_is_legible_in_every_state_it_is_drawn_in() {
        const AA: f64 = 4.5;
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for the tab legibility test");
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn a second tab");
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn a third tab");
        let now = Instant::now();
        // Tab 1 is left quiet, and tab 2 is the selected one, so a single frame covers a plain
        // tab, a calling one, the selected one, and the selected one calling.
        app.tabs[0].sessions[0].mark_attention(now);
        app.tabs[2].sessions[0].mark_attention(now);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut targets = Vec::new();

        // A quarter of the period apart, so the breath is sampled at both ends and in between.
        for offset in [0, 400, 800, 1_200] {
            let frame = now + Duration::from_millis(offset);
            let buffer = terminal
                .draw(|drawn| {
                    targets = render(drawn, &app, &AgentIcons::disabled(), frame).hit_targets;
                })
                .unwrap()
                .buffer
                .clone();

            for target in &targets {
                let HitTarget::Tab { index, area } = target else {
                    continue;
                };
                for x in area.x..area.right() {
                    let cell = &buffer[(x, area.y)];
                    if cell.symbol().trim().is_empty() {
                        continue;
                    }
                    let ratio = contrast(cell.fg, cell.bg);
                    assert!(
                        ratio >= AA,
                        "tab {index} at {offset}ms writes '{}' at {ratio:.2}:1",
                        cell.symbol()
                    );
                }
            }
        }
    }

    #[test]
    fn focus_loss_uses_static_maximum_attention() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for attention test");
        let now = Instant::now();
        app.active_tab().sessions[0].mark_attention(now);
        app.set_terminal_focused(false, now);

        let loudest = attention_background(
            Theme::default().rail,
            now,
            now,
            true,
            &Theme::default(),
            RAIL_PULSE,
        );
        assert_eq!(
            attention_background(
                Theme::default().rail,
                now,
                now + Duration::from_millis(800),
                app.terminal_focused(),
                &Theme::default(),
                RAIL_PULSE,
            ),
            loudest,
            "an unwatched pulse holds at the loudest point of its breath"
        );
        assert!(attention_is_visible(&app, Rect::new(0, 0, 100, 30)));
    }

    #[test]
    fn rail_has_no_quit_control() {
        let app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for rail test");
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| {
                let _ = render(frame, &app, &AgentIcons::disabled(), Instant::now());
            })
            .unwrap();

        for y in 0..30 {
            for x in 95..100 {
                assert_ne!(rendered.buffer[(x, y)].symbol(), "×");
            }
        }
    }

    fn open_pane_picker(app: &mut App) {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let action = app.handle_shortcut_key(
            KeyEvent::new_with_kind(KeyCode::Char('p'), KeyModifiers::ALT, KeyEventKind::Press),
            Instant::now(),
        );
        assert_eq!(action, crate::app::ShortcutAction::Redraw);
        assert!(app.pane_picker().is_some());
    }

    fn type_into_picker(app: &mut App, text: &str) {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        for character in text.chars() {
            app.handle_shortcut_key(
                KeyEvent::new_with_kind(
                    KeyCode::Char(character),
                    KeyModifiers::NONE,
                    KeyEventKind::Press,
                ),
                Instant::now(),
            );
        }
    }

    fn row_text(buffer: &ratatui::buffer::Buffer, area: Rect) -> String {
        (area.x..area.right())
            .map(|x| buffer[(x, area.y)].symbol())
            .collect()
    }

    #[test]
    fn the_pane_picker_floats_over_the_panes_and_lists_every_tab() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn second tab");
        app.tabs[0].title = "editor".to_owned();
        app.tabs[1].title = "server".to_owned();
        open_pane_picker(&mut app);
        let mut targets = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        let rendered = terminal
            .draw(|frame| {
                targets = render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
            })
            .unwrap();

        let frame_area = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Picker { area } => Some(*area),
                _ => None,
            })
            .expect("the picker draws a frame");
        let screen: String = (frame_area.y..frame_area.bottom())
            .map(|y| {
                row_text(
                    rendered.buffer,
                    Rect::new(frame_area.x, y, frame_area.width, 1),
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(screen.contains("editor"), "{screen}");
        assert!(screen.contains("server"), "{screen}");
        // Two tab headers and a pane under each, every one a place a click can land.
        assert_eq!(
            targets
                .iter()
                .filter(|target| matches!(target, HitTarget::PickerRow { .. }))
                .count(),
            4
        );
    }

    // The query is typed into the picker, so the cursor belongs there rather than in a pane behind
    // it.
    #[test]
    fn the_picker_shows_the_query_and_takes_the_cursor() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        open_pane_picker(&mut app);
        type_into_picker(&mut app, "ed");
        let mut frame = None;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        let rendered = terminal
            .draw(|target| {
                frame = Some(render(
                    target,
                    &app,
                    &AgentIcons::disabled(),
                    Instant::now(),
                ))
            })
            .unwrap();
        let frame = frame.expect("a frame was rendered");

        let frame_area = frame
            .hit_targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Picker { area } => Some(*area),
                _ => None,
            })
            .expect("the picker draws a frame");
        let query_row = Rect::new(frame_area.x + 1, frame_area.y + 1, frame_area.width - 2, 1);
        assert!(row_text(rendered.buffer, query_row).contains("> ed"));
        let cursor = frame.cursor_position.expect("the query owns the cursor");
        assert_eq!(cursor.y, query_row.y);
        // The prompt is three columns, then the two characters typed.
        assert_eq!(cursor.x, query_row.x + 5);
    }

    // The tab the keyboard is on is set apart by colour, not by a glyph, so the headers keep the
    // column that indents the panes under them.
    #[test]
    fn the_current_tabs_header_is_brighter_than_the_rest() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn second tab");
        open_pane_picker(&mut app);
        let mut targets = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        let rendered = terminal
            .draw(|frame| {
                targets = render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
            })
            .unwrap();

        let row = |index: usize| {
            targets
                .iter()
                .find_map(|target| match target {
                    HitTarget::PickerRow {
                        index: row, area, ..
                    } if *row == index => Some(*area),
                    _ => None,
                })
                .expect("a picker row")
        };
        // Rows run header, pane, header, pane; the second tab is the active one.
        let first = row(0);
        let second = row(2);
        assert_eq!(
            rendered.buffer[(first.x + 1, first.y)].fg,
            Theme::default().muted
        );
        assert_eq!(
            rendered.buffer[(second.x + 1, second.y)].fg,
            Theme::default().text
        );
        // Both start their title in the same column, one in from the frame.
        assert_eq!(rendered.buffer[(first.x, first.y)].symbol(), " ");
        assert_eq!(rendered.buffer[(second.x, second.y)].symbol(), " ");
    }

    // A list longer than the frame scrolls only as far as it must, and brings the tab header the
    // selection sits under along with it.
    #[test]
    fn the_picker_scrolls_to_keep_the_selection_in_view() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        for _ in 0..5 {
            app.add_session(ViewportSize::new(29, 95))
                .expect("spawn shell");
        }
        app.add_tab(ViewportSize::new(29, 95))
            .expect("spawn second tab");
        app.tabs[1].title = "the last tab".to_owned();
        open_pane_picker(&mut app);
        // Past the bottom of a frame that can only hold the first tab.
        for _ in 0..6 {
            app.handle_shortcut_key(
                KeyEvent::new_with_kind(KeyCode::Down, KeyModifiers::NONE, KeyEventKind::Press),
                Instant::now(),
            );
        }
        let mut targets = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();

        let rendered = terminal
            .draw(|frame| {
                targets = render(frame, &app, &AgentIcons::disabled(), Instant::now()).hit_targets
            })
            .unwrap();

        let frame_area = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Picker { area } => Some(*area),
                _ => None,
            })
            .expect("the picker draws a frame");
        let screen: String = (frame_area.y..frame_area.bottom())
            .map(|y| {
                row_text(
                    rendered.buffer,
                    Rect::new(frame_area.x, y, frame_area.width, 1),
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            screen.contains("the last tab"),
            "the selection's tab must have scrolled into view, got:\n{screen}"
        );
        // The selected row is the one painted in the active colour, and it has to be on screen.
        let selected = (frame_area.y..frame_area.bottom())
            .find(|y| rendered.buffer[(frame_area.x + 2, *y)].bg == app.theme.active);
        assert!(selected.is_some(), "the selection must be drawn:\n{screen}");
    }

    /// The cells a pane title would occupy: the start of the pane's top row.
    fn pane_title(buffer: &ratatui::buffer::Buffer, pane: Rect, width: u16) -> (String, bool) {
        let end = pane.x.saturating_add(width).min(pane.right());
        let text = (pane.x..end)
            .map(|x| buffer[(x, pane.y)].symbol())
            .collect();
        let labelled = (pane.x..end).all(|x| buffer[(x, pane.y)].bg == Theme::default().active);
        (text, labelled)
    }

    /// A pane that has been scrolled has stopped following its shell. The marker is the only thing
    /// on screen that says so, and the cursor belongs to the rows that are no longer in view.
    #[test]
    fn a_pane_looking_back_says_how_far_and_gives_up_the_cursor() {
        crate::session::silence_spawned_shells();
        let app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for the scrollback marker test");
        let mut output = Vec::new();
        for line in 0..60 {
            output.extend_from_slice(format!("line {line}\r\n").as_bytes());
        }
        app.active_tab().sessions[0].parser.write().process(&output);
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        let mut targets = Vec::new();
        let mut draw = |app: &App, targets: &mut Vec<HitTarget>| {
            terminal
                .draw(|frame| {
                    *targets =
                        render(frame, app, &AgentIcons::disabled(), Instant::now()).hit_targets
                })
                .unwrap()
                .buffer
                .clone()
        };

        let buffer = draw(&app, &mut targets);
        let (main, _) = pane_areas(&targets);
        assert_eq!(marker(&buffer, main), "     ", "a live pane shows nothing");

        app.active_tab().sessions[0].scroll(5, true);
        let buffer = draw(&app, &mut targets);

        assert_eq!(marker(&buffer, main), " ▲ 5 ");
        assert!(
            !terminal.backend().cursor_visible(),
            "the cursor sits on rows that are not being looked at"
        );
    }

    /// The last few columns of a pane's first row, where the marker is drawn.
    fn marker(buffer: &ratatui::buffer::Buffer, pane: Rect) -> String {
        ((pane.right() - 5)..pane.right())
            .map(|x| buffer[(x, pane.y)].symbol())
            .collect()
    }

    fn pane_areas(targets: &[HitTarget]) -> (Rect, Option<Rect>) {
        let find = |wanted: fn(&HitTarget) -> Option<Rect>| targets.iter().find_map(wanted);
        (
            find(|target| match target {
                HitTarget::MainPane { area } => Some(*area),
                _ => None,
            })
            .expect("a main pane"),
            find(|target| match target {
                HitTarget::DrawerPane { area } => Some(*area),
                _ => None,
            }),
        )
    }

    // A name is worth showing on the pane it belongs to, but only while that pane has the keyboard,
    // and only when there is one. Everything else keeps its whole first row for the shell.
    #[test]
    fn only_the_focused_pane_shows_the_name_it_was_given() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        open_drawer(&mut app);
        let main = app.active_tab().main_session;
        let drawer = app.active_tab().drawer_session.expect("a drawer shell");
        app.tabs[0].sessions[main].set_name(Some("api server".to_owned()));
        // The drawer's pane is deliberately left unnamed.
        let mut targets = Vec::new();
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        let draw =
            |app: &App, terminal: &mut Terminal<TestBackend>, targets: &mut Vec<HitTarget>| {
                terminal
                    .draw(|frame| {
                        *targets =
                            render(frame, app, &AgentIcons::disabled(), Instant::now()).hit_targets
                    })
                    .unwrap()
                    .buffer
                    .clone()
            };

        // The drawer took the focus when it opened, so the named main pane shows nothing yet.
        let buffer = draw(&app, &mut terminal, &mut targets);
        let (main_area, drawer_area) = pane_areas(&targets);
        let drawer_area = drawer_area.expect("the drawer is open");
        assert_eq!(app.active_tab().focused_session_index(), drawer);
        assert!(!pane_title(&buffer, main_area, 12).1);
        // The focused pane has no name, so it shows nothing either.
        assert!(!pane_title(&buffer, drawer_area, 12).1);

        app.handle_shortcut_key(
            ratatui::crossterm::event::KeyEvent::new_with_kind(
                KeyCode::Char('h'),
                KeyModifiers::ALT,
                KeyEventKind::Press,
            ),
            Instant::now(),
        );
        let buffer = draw(&app, &mut terminal, &mut targets);

        let (text, labelled) = pane_title(&buffer, main_area, 12);
        assert_eq!(text, " api server ");
        assert!(
            labelled,
            "the name is drawn as a label, not as shell output"
        );
        // It sits on the pane's own first row; the shell underneath was never resized to fit it.
        assert_eq!(
            pane_sizes(Rect::new(0, 0, 100, 30), &app).main.rows,
            main_area.height
        );
    }

    // The rail is five columns wide and an agent icon fills a whole item, so a pane name is edited
    // in a frame floating over the screen rather than in place the way a tab's is.
    #[test]
    fn the_pane_rename_floats_and_shows_the_name_it_falls_back_to() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn first tab");
        app.handle_shortcut_key(
            KeyEvent::new_with_kind(KeyCode::Char('.'), KeyModifiers::ALT, KeyEventKind::Press),
            Instant::now(),
        );
        let (_, fallback) = app.renaming_pane().expect("the editor is open");
        let fallback = fallback.to_owned();
        let mut frame = None;
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

        let rendered = terminal
            .draw(|target| {
                frame = Some(render(
                    target,
                    &app,
                    &AgentIcons::disabled(),
                    Instant::now(),
                ));
            })
            .unwrap();
        let frame = frame.expect("a frame was rendered");

        let prompt = frame
            .hit_targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Prompt { area } => Some(*area),
                _ => None,
            })
            .expect("the rename draws a frame");
        let line = Rect::new(prompt.x + 1, prompt.y + 1, prompt.width - 2, 1);
        let text = row_text(rendered.buffer, line);
        // An empty editor shows the name the pane already answers to, so leaving it empty reads as
        // a choice rather than as a blank.
        assert!(text.contains(&fallback), "{text:?}");
        // The prompt is three columns, so the placeholder starts at the fourth, under the cursor.
        assert_eq!(
            rendered.buffer[(line.x + 3, line.y)].fg,
            Theme::default().muted,
            "the fallback is drawn as a placeholder, not as typed text"
        );
        assert_eq!(
            frame.cursor_position,
            Some(Position::new(line.x + 3, line.y)),
            "typing starts where the placeholder does"
        );
    }

    // A terminal too small for the frame keeps the picker open; there is simply nowhere to draw it,
    // and the pane behind it must not be left holding a cursor the picker has taken.
    #[test]
    fn a_terminal_too_small_for_the_picker_draws_no_frame() {
        let mut app = App::new(ViewportSize::new(5, 15), EventSender::disconnected())
            .expect("spawn first tab");
        open_pane_picker(&mut app);
        let mut frame = None;
        let mut terminal = Terminal::new(TestBackend::new(20, 6)).unwrap();

        terminal
            .draw(|target| {
                frame = Some(render(
                    target,
                    &app,
                    &AgentIcons::disabled(),
                    Instant::now(),
                ))
            })
            .unwrap();
        let frame = frame.expect("a frame was rendered");

        assert!(
            !frame
                .hit_targets
                .iter()
                .any(|target| matches!(target, HitTarget::Picker { .. }))
        );
        assert_eq!(frame.cursor_position, None);
        assert!(app.pane_picker().is_some());
    }

    fn show_shortcut_hints(app: &mut App) {
        use std::time::{Duration, Instant};

        use ratatui::crossterm::event::{
            KeyCode, KeyEvent, KeyEventKind, KeyModifiers, ModifierKeyCode,
        };

        let started = Instant::now();
        let action = app.handle_shortcut_key(
            KeyEvent::new_with_kind(
                KeyCode::Modifier(ModifierKeyCode::LeftAlt),
                KeyModifiers::ALT,
                KeyEventKind::Press,
            ),
            started,
        );
        assert_eq!(action, crate::app::ShortcutAction::Consumed);
        assert!(app.update_shortcut_hints(started + Duration::from_secs(1)));
    }
    fn open_drawer(app: &mut App) {
        app.add_session(ViewportSize::new(29, 95))
            .expect("spawn second shell");
        double_click_rail(app);
    }

    fn double_click_rail(app: &mut App) {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

        let main_size = ViewportSize::new(29, 95);
        let drawer_size = ViewportSize::new(29, 40);
        let targets = [HitTarget::SessionRail {
            area: Rect::new(95, 12, 5, 9),
        }];
        for _ in 0..2 {
            for kind in [
                MouseEventKind::Down(MouseButton::Left),
                MouseEventKind::Up(MouseButton::Left),
            ] {
                app.handle_mouse(
                    MouseEvent {
                        kind,
                        column: 97,
                        row: 13,
                        modifiers: KeyModifiers::NONE,
                    },
                    &targets,
                    main_size,
                    drawer_size,
                    100,
                )
                .unwrap();
            }
        }
    }

    fn rail_item_background(
        buffer: &ratatui::buffer::Buffer,
        targets: &[HitTarget],
        index: usize,
    ) -> Color {
        let area = rail_item_area(targets, index);
        buffer[(area.x + 2, area.y + 1)].bg
    }

    fn rail_item_left_border<'a>(
        buffer: &'a ratatui::buffer::Buffer,
        targets: &[HitTarget],
        index: usize,
    ) -> &'a ratatui::buffer::Cell {
        let area = rail_item_area(targets, index);
        &buffer[(area.x, area.y)]
    }

    fn rail_item_right_border<'a>(
        buffer: &'a ratatui::buffer::Buffer,
        targets: &[HitTarget],
        index: usize,
    ) -> &'a ratatui::buffer::Cell {
        let area = rail_item_area(targets, index);
        &buffer[(area.right() - 1, area.y)]
    }

    fn rail_item_area(targets: &[HitTarget], index: usize) -> Rect {
        targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Session {
                    index: target_index,
                    area,
                } if *target_index == index => Some(*area),
                _ => None,
            })
            .expect("rail item target")
    }
}
