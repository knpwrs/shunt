use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use tui_term::widget::PseudoTerminal;

use crate::{app::App, session::ViewportSize};

const TAB_BAR_HEIGHT: u16 = 1;
const RAIL_WIDTH: u16 = 5;
const RAIL_ITEM_HEIGHT: u16 = 3;
const ACTION_WIDTH: u16 = 3;

const CANVAS: Color = Color::Rgb(10, 12, 16);
const CHROME: Color = Color::Rgb(20, 24, 31);
const RAIL: Color = Color::Rgb(29, 35, 45);
const ACTIVE: Color = Color::Rgb(119, 158, 201);
const ACTIVE_SURFACE: Color = Color::Rgb(39, 50, 64);
const DRAG: Color = Color::Rgb(230, 183, 92);
const DRAG_SURFACE: Color = Color::Rgb(65, 55, 36);
const TEXT: Color = Color::Rgb(218, 224, 232);
const MUTED: Color = Color::Rgb(105, 116, 132);
const DANGER: Color = Color::Rgb(205, 112, 105);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HitTarget {
    Tab { index: usize, area: Rect },
    TabStrip { area: Rect },
    NewTab { area: Rect },
    Session { index: usize, area: Rect },
    NewSession { area: Rect },
    SessionRail { area: Rect },
    Quit { area: Rect },
}

impl HitTarget {
    pub(crate) const fn area(self) -> Rect {
        match self {
            Self::Tab { area, .. }
            | Self::TabStrip { area }
            | Self::NewTab { area }
            | Self::Session { area, .. }
            | Self::SessionRail { area }
            | Self::NewSession { area }
            | Self::Quit { area } => area,
        }
    }

    pub(crate) const fn action(&self) -> Self {
        *self
    }
}

pub(crate) fn render(frame: &mut Frame<'_>, app: &App) -> Vec<HitTarget> {
    let area = frame.area();
    let [content, tab_bar] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(TAB_BAR_HEIGHT)]).areas(area);
    let [terminal, upper_rail] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(RAIL_WIDTH)]).areas(content);
    let [bottom_bar, lower_rail] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(RAIL_WIDTH)]).areas(tab_bar);
    let rail = Rect::new(
        upper_rail.x,
        upper_rail.y,
        upper_rail.width,
        upper_rail.height.saturating_add(lower_rail.height),
    );

    frame.render_widget(Block::new().style(Style::new().bg(CANVAS)), terminal);
    if terminal.width > 0
        && terminal.height > 0
        && let Some(active_session) = app.active_tab().active_session
    {
        let parser = app.active_tab().sessions[active_session].parser.read();
        frame.render_widget(PseudoTerminal::new(parser.screen()), terminal);
    }

    let mut targets = render_tabs(frame, app, bottom_bar);
    targets.extend(render_rail(frame, app, rail));
    targets
}

pub(crate) fn viewport_size(area: Rect) -> ViewportSize {
    ViewportSize::new(
        area.height.saturating_sub(TAB_BAR_HEIGHT),
        area.width.saturating_sub(RAIL_WIDTH),
    )
}

pub(crate) const fn contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x
        && x < area.x.saturating_add(area.width)
        && y >= area.y
        && y < area.y.saturating_add(area.height)
}

fn render_tabs(frame: &mut Frame<'_>, app: &App, area: Rect) -> Vec<HitTarget> {
    frame.render_widget(Block::new().style(Style::new().bg(CHROME)), area);
    if area.width == 0 {
        return Vec::new();
    }

    let available_for_tabs = area.width.saturating_sub(ACTION_WIDTH);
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
        let style = if dragging {
            Style::new()
                .fg(CANVAS)
                .bg(DRAG)
                .add_modifier(Modifier::BOLD)
        } else if selected {
            Style::new()
                .fg(CHROME)
                .bg(ACTIVE)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(MUTED).bg(CHROME)
        };
        frame.render_widget(
            Paragraph::new(Line::from(format!(" {} ", tab.title))).style(style),
            tab_area,
        );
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
                    .fg(TEXT)
                    .bg(CHROME)
                    .add_modifier(Modifier::BOLD),
            ),
            plus_area,
        );
        targets.push(HitTarget::NewTab { area: plus_area });
    }
    targets.push(HitTarget::TabStrip { area });

    targets
}

fn render_rail(frame: &mut Frame<'_>, app: &App, area: Rect) -> Vec<HitTarget> {
    frame.render_widget(Block::new().style(Style::new().bg(RAIL)), area);
    if area.width == 0 || area.height == 0 {
        return Vec::new();
    }

    let tab = app.active_tab();
    let reserved = RAIL_ITEM_HEIGHT.saturating_mul(2);
    let visible_slots = area.height.saturating_sub(reserved) / RAIL_ITEM_HEIGHT;
    let visible_slots = visible_slots as usize;
    let first_visible = tab
        .active_session
        .unwrap_or_default()
        .saturating_add(1)
        .saturating_sub(visible_slots);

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
        let active = tab.active_session == Some(index);
        let dragging = app.dragged_session_index() == Some(index);
        let icon = session.icon();
        let foreground = if session.is_finished() {
            MUTED
        } else {
            icon.color
        };
        render_rail_item(frame, item_area, icon.glyph, foreground, active, dragging);
        targets.push(HitTarget::Session {
            index,
            area: item_area,
        });
        y = y.saturating_add(RAIL_ITEM_HEIGHT);
    }

    if y.saturating_add(RAIL_ITEM_HEIGHT) <= area.bottom().saturating_sub(RAIL_ITEM_HEIGHT) {
        let plus_area = Rect::new(area.x, y, area.width, RAIL_ITEM_HEIGHT);
        render_rail_item(frame, plus_area, "+", ACTIVE, false, false);
        targets.push(HitTarget::NewSession { area: plus_area });
    }

    if area.height >= RAIL_ITEM_HEIGHT {
        let quit_area = Rect::new(
            area.x,
            area.bottom().saturating_sub(RAIL_ITEM_HEIGHT),
            area.width,
            RAIL_ITEM_HEIGHT,
        );
        render_rail_item(frame, quit_area, "×", DANGER, false, false);
        targets.push(HitTarget::Quit { area: quit_area });
    }
    targets.push(HitTarget::SessionRail { area });

    targets
}

fn render_rail_item(
    frame: &mut Frame<'_>,
    area: Rect,
    glyph: &'static str,
    foreground: Color,
    active: bool,
    dragging: bool,
) {
    let background = if dragging {
        DRAG_SURFACE
    } else if active {
        ACTIVE_SURFACE
    } else {
        RAIL
    };
    frame.render_widget(Block::new().style(Style::new().bg(background)), area);

    if (active || dragging) && area.width > 0 {
        let marker = Rect::new(area.x, area.y, 1, area.height);
        let marker_color = if dragging { DRAG } else { ACTIVE };
        frame.render_widget(
            Paragraph::new(Span::styled(
                "▌",
                Style::new().fg(marker_color).bg(background),
            )),
            marker,
        );
    }

    let glyph_area = Rect::new(
        area.x,
        area.y.saturating_add(area.height.saturating_sub(1) / 2),
        area.width,
        1.min(area.height),
    );
    frame.render_widget(
        Paragraph::new(glyph)
            .alignment(Alignment::Center)
            .style(Style::new().fg(foreground).bg(background)),
        glyph_area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn viewport_reserves_bottom_bar_and_right_rail() {
        assert_eq!(
            viewport_size(Rect::new(0, 0, 100, 30)),
            ViewportSize::new(29, 95)
        );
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
    fn rail_item_renders_the_process_color() {
        let color = Color::Rgb(255, 212, 59);
        let backend = TestBackend::new(5, 3);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| render_rail_item(frame, frame.area(), "P", color, false, false))
            .unwrap();
        let glyph = &rendered.buffer[(2, 1)];

        assert_eq!(glyph.symbol(), "P");
        assert_eq!(glyph.fg, color);
        assert_eq!(glyph.bg, RAIL);
    }

    #[test]
    fn dragged_rail_item_uses_grabbed_surface() {
        let backend = TestBackend::new(5, 3);
        let mut terminal = Terminal::new(backend).unwrap();

        let rendered = terminal
            .draw(|frame| render_rail_item(frame, frame.area(), "P", TEXT, true, true))
            .unwrap();
        let marker = &rendered.buffer[(0, 0)];
        let glyph = &rendered.buffer[(2, 1)];

        assert_eq!(marker.symbol(), "▌");
        assert_eq!(marker.fg, DRAG);
        assert_eq!(marker.bg, DRAG_SURFACE);
        assert_eq!(glyph.bg, DRAG_SURFACE);
    }
}
