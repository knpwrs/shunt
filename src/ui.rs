use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use tui_term::widget::{Cursor, PseudoTerminal, Screen as TerminalScreen};

use crate::{
    agent_icons::{self, AgentIcons},
    app::{App, RAIL_WIDTH},
    config::Theme,
    session::ViewportSize,
};

const TAB_BAR_HEIGHT: u16 = 1;
const RAIL_ITEM_HEIGHT: u16 = 3;
const ACTION_WIDTH: u16 = 3;
const ROLE_BORDER_GLYPH: &str = "┃";
const IDLE_BORDER_GLYPH: &str = "│";
const TAB_HINTS: [&str; 9] = ["1", "2", "3", "4", "5", "6", "7", "8", "9"];
const RENAME_CARET_GLYPH: &str = "▏";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RailRole {
    Idle,
    Main,
    Drawer,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HitTarget {
    MainPane { area: Rect },
    DrawerPane { area: Rect },
    Tab { index: usize, area: Rect },
    TabStrip { area: Rect },
    NewTab { area: Rect },
    Session { index: usize, area: Rect },
    NewSession { area: Rect },
    SessionRail { area: Rect },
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
            let parser = app.active_tab().sessions[index].parser.read();
            render_terminal(frame, parser.screen(), drawer);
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
    let cursor_position = focused_cursor_position(area, app);
    if let Some(position) = cursor_position {
        frame.set_cursor_position(position);
    }
    RenderedFrame {
        hit_targets: targets,
        cursor_position,
    }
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
    if TerminalScreen::hide_cursor(screen) {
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

fn attention_background(
    base: Color,
    since: Instant,
    now: Instant,
    animated: bool,
    theme: &Theme,
) -> Color {
    const PERIOD: Duration = Duration::from_millis(1_600);
    let wave = if animated {
        let phase = now.saturating_duration_since(since).as_secs_f64() / PERIOD.as_secs_f64();
        0.5 + 0.5 * (phase * std::f64::consts::TAU).cos()
    } else {
        1.0
    };
    blend_rgb(base, theme.attention, 0.45 + 0.55 * wave)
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
        } else if selected {
            Style::new()
                .fg(app.theme.chrome)
                .bg(attention.unwrap_or(app.theme.active))
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new()
                .fg(app.theme.muted)
                .bg(attention.unwrap_or(app.theme.chrome))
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
        } else if app.shortcut_hints_visible() && index < TAB_HINTS.len() {
            let label = tab
                .title
                .split_once(' ')
                .map_or(tab.title.as_str(), |(_, label)| label);
            Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    TAB_HINTS[index],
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
            && let Some(letter) = app.rail_letter(index)
        {
            render_rail_hint(frame, item_area, letter, &app.theme);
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

        for (index, expected) in TAB_HINTS.iter().take(2).enumerate() {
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
            assert_eq!(hint.symbol(), *expected);
            assert_eq!(hint.fg, Theme::default().drag);
        }

        for index in 0..2 {
            let expected = app.rail_letter(index).expect("a rail letter").to_string();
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

        for reserved in ['b', 'f', 'h', 'j', 'k', 'l', 'n', 't'] {
            assert_eq!(app.rail_letter(usize::MAX), None, "the alphabet is finite");
            assert!(
                (0..26).all(|index| app.rail_letter(index) != Some(reserved)),
                "{reserved} is bound and must not be a rail letter"
            );
        }
        assert_eq!(app.rail_letter(6), Some('m'));
        assert_eq!(app.rail_letter(7), Some('o'));
        assert_eq!(app.rail_letter(12), Some('u'));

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
        assert_eq!(
            rail_item_background(bright.buffer, &targets, 0),
            Theme::default().attention
        );
        let tab = targets
            .iter()
            .find_map(|target| match target {
                HitTarget::Tab { index: 0, area } => Some(*area),
                _ => None,
            })
            .expect("first tab target");
        assert_eq!(bright.buffer[(tab.x, tab.y)].bg, Theme::default().attention);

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
            blend_rgb(Theme::default().rail, Theme::default().attention, 0.45)
        );
        assert_ne!(
            rail_item_background(dim.buffer, &targets, 0),
            Theme::default().attention
        );
    }

    #[test]
    fn focus_loss_uses_static_maximum_attention() {
        let mut app = App::new(ViewportSize::new(29, 95), EventSender::disconnected())
            .expect("spawn shell for attention test");
        let now = Instant::now();
        app.active_tab().sessions[0].mark_attention(now);
        app.set_terminal_focused(false, now);

        assert_eq!(
            attention_background(
                Theme::default().rail,
                now,
                now + Duration::from_millis(800),
                app.terminal_focused(),
                &Theme::default(),
            ),
            Theme::default().attention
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
