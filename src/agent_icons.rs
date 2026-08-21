use std::env;

use crate::protocol::ClientCapabilities;
use image::{DynamicImage, ImageFormat, imageops};
use ratatui::{
    Frame,
    layout::{Rect, Size},
};
use ratatui_image::{
    FontSize, Image as TerminalImage, Resize,
    picker::{Picker, ProtocolType},
    protocol::Protocol,
};

pub(crate) const WIDTH: u16 = 4;
pub(crate) const BORDERED_WIDTH: u16 = 3;
pub(crate) const HEIGHT: u16 = 3;
const SIZE: Size = Size::new(WIDTH, HEIGHT);
const BORDERED_SIZE: Size = Size::new(BORDERED_WIDTH, HEIGHT);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub(crate) enum AgentIcon {
    Aider,
    Amp,
    Claude,
    Codex,
    Copilot,
    Crush,
    Cursor,
    Droid,
    Gemini,
    Goose,
    Kiro,
    Omp,
    OpenCode,
}

impl AgentIcon {
    const ALL: [Self; 13] = [
        Self::Aider,
        Self::Amp,
        Self::Claude,
        Self::Codex,
        Self::Copilot,
        Self::Crush,
        Self::Cursor,
        Self::Droid,
        Self::Gemini,
        Self::Goose,
        Self::Kiro,
        Self::Omp,
        Self::OpenCode,
    ];

    const fn bytes(self) -> &'static [u8] {
        match self {
            // https://aider.chat/assets/icons/brain.svg
            Self::Aider => include_bytes!("../assets/agent-icons/aider.png"),
            // https://ampcode.com/app-icon.svg
            Self::Amp => include_bytes!("../assets/agent-icons/amp.png"),
            // https://cdn.simpleicons.org/claude
            Self::Claude => include_bytes!("../assets/agent-icons/claude.png"),
            // https://github.com/aaif-goose/goose/blob/main/ui/desktop/src/components/settings/providers/modal/subcomponents/icons/openai.svg
            Self::Codex => include_bytes!("../assets/agent-icons/codex.png"),
            // https://cdn.simpleicons.org/githubcopilot
            Self::Copilot => include_bytes!("../assets/agent-icons/copilot.png"),
            // https://github.com/charmbracelet/crush/blob/main/internal/ui/notification/crush-icon-solo.png
            Self::Crush => include_bytes!("../assets/agent-icons/crush.png"),
            // https://cursor.com/marketing-static/favicon.svg
            Self::Cursor => include_bytes!("../assets/agent-icons/cursor.png"),
            // https://www.factory.ai/favicon.svg
            Self::Droid => include_bytes!("../assets/agent-icons/droid.png"),
            // https://cdn.simpleicons.org/googlegemini
            Self::Gemini => include_bytes!("../assets/agent-icons/gemini.png"),
            // https://github.com/aaif-goose/goose/blob/main/ui/desktop/src/images/icon.svg
            Self::Goose => include_bytes!("../assets/agent-icons/goose.png"),
            // https://kiro.dev/favicon.ico
            Self::Kiro => include_bytes!("../assets/agent-icons/kiro.png"),
            // https://github.com/can1357/oh-my-pi/blob/main/assets/icon.svg
            Self::Omp => include_bytes!("../assets/agent-icons/omp.png"),
            // https://github.com/anomalyco/opencode/blob/dev/packages/desktop/icons/prod/128x128.png
            Self::OpenCode => include_bytes!("../assets/agent-icons/opencode.png"),
        }
    }
}

struct AgentIconProtocols {
    wide: Protocol,
    bordered: Protocol,
}

pub(crate) struct AgentIcons {
    protocols: Option<Vec<AgentIconProtocols>>,
}

/// Asks the terminal on stdio what it can do. Only a client has a terminal to ask, so the answer
/// travels to the server in the attach message.
pub(crate) fn detect_capabilities() -> ClientCapabilities {
    let unsupported = ClientCapabilities {
        kitty_graphics: false,
        font_width: 0,
        font_height: 0,
    };
    if inside_tmux() {
        return unsupported;
    }
    let Ok(picker) = Picker::from_query_stdio() else {
        return unsupported;
    };
    if picker.protocol_type() != ProtocolType::Kitty {
        return unsupported;
    }
    let font_size = picker.font_size();
    ClientCapabilities {
        kitty_graphics: true,
        font_width: font_size.width,
        font_height: font_size.height,
    }
}

impl AgentIcons {
    /// Rebuilds the encoded icons for a newly attached client. This runs per attach rather than
    /// once per server: the Kitty protocol addresses images by an id held by the terminal, and a
    /// detach leaves those ids behind.
    pub(crate) fn for_client(capabilities: ClientCapabilities) -> Self {
        // A server started inside tmux would encode tmux passthrough into every image, which the
        // client's terminal would then have to be inside tmux to read. Trusting the client's report
        // over the server's stale environment is not possible here, so refuse instead.
        // A zero cell size would divide by zero while padding icons to the cell aspect ratio.
        if !capabilities.kitty_graphics
            || capabilities.font_width == 0
            || capabilities.font_height == 0
            || inside_tmux()
        {
            return Self::disabled();
        }

        // `from_fontsize` is deprecated in favour of querying stdio, which a server cannot do. The
        // client already did the querying, and this is the only way to accept its answer.
        #[allow(deprecated)]
        let mut picker = Picker::from_fontsize(FontSize::new(
            capabilities.font_width,
            capabilities.font_height,
        ));
        picker.set_protocol_type(ProtocolType::Kitty);

        let protocols = AgentIcon::ALL
            .into_iter()
            .map(|icon| protocols_for_icon(&picker, icon))
            .collect::<Option<Vec<_>>>();

        Self { protocols }
    }

    pub(crate) const fn disabled() -> Self {
        Self { protocols: None }
    }

    pub(crate) const fn is_enabled(&self) -> bool {
        self.protocols.is_some()
    }

    pub(crate) fn render(&self, frame: &mut Frame<'_>, icon: AgentIcon, area: Rect) -> bool {
        let Some(protocols) = self
            .protocols
            .as_ref()
            .and_then(|protocols| protocols.get(icon as usize))
        else {
            return false;
        };
        let protocol = if area.width >= WIDTH {
            &protocols.wide
        } else {
            &protocols.bordered
        };
        frame.render_widget(TerminalImage::new(protocol), area);
        true
    }
}
fn protocols_for_icon(picker: &Picker, icon: AgentIcon) -> Option<AgentIconProtocols> {
    let image = image::load_from_memory_with_format(icon.bytes(), ImageFormat::Png).ok()?;
    let wide = picker
        .new_protocol(
            pad_to_cell_aspect(&image, picker, SIZE),
            SIZE,
            Resize::Fit(None),
        )
        .ok()?;
    let bordered = picker
        .new_protocol(
            pad_to_cell_aspect(&image, picker, BORDERED_SIZE),
            BORDERED_SIZE,
            Resize::Fit(None),
        )
        .ok()?;
    Some(AgentIconProtocols { wide, bordered })
}

fn pad_to_cell_aspect(image: &DynamicImage, picker: &Picker, size: Size) -> DynamicImage {
    let font_size = picker.font_size();
    let target_width = u32::from(size.width) * u32::from(font_size.width);
    let target_height = u32::from(size.height) * u32::from(font_size.height);
    let image_width = image.width();
    let image_height = image.height();

    let (canvas_width, canvas_height) = if u64::from(image_width) * u64::from(target_height)
        > u64::from(image_height) * u64::from(target_width)
    {
        (
            image_width,
            image_width
                .saturating_mul(target_height)
                .div_ceil(target_width),
        )
    } else {
        (
            image_height
                .saturating_mul(target_width)
                .div_ceil(target_height),
            image_height,
        )
    };

    let mut canvas = DynamicImage::new_rgba8(canvas_width, canvas_height);
    imageops::overlay(
        &mut canvas,
        image,
        i64::from((canvas_width - image_width) / 2),
        i64::from((canvas_height - image_height) / 2),
    );
    canvas
}

fn inside_tmux() -> bool {
    env::var_os("TMUX").is_some()
        || env::var("TERM").is_ok_and(|term| term.starts_with("tmux"))
        || env::var("TERM_PROGRAM").is_ok_and(|program| program == "tmux")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;

    #[test]
    fn every_embedded_icon_is_a_centered_normalized_png() {
        for icon in AgentIcon::ALL {
            let image = image::load_from_memory_with_format(icon.bytes(), ImageFormat::Png)
                .expect("embedded icon must decode");
            assert_eq!(image.dimensions(), (96, 96));

            let pixels = image.to_rgba8();
            let mut left = pixels.width();
            let mut top = pixels.height();
            let mut right = 0;
            let mut bottom = 0;
            let mut visible = false;
            for (x, y, pixel) in pixels.enumerate_pixels() {
                if pixel[3] == 0 {
                    continue;
                }
                visible = true;
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }

            assert!(visible, "{icon:?} must contain visible pixels");
            let width = right - left;
            let height = bottom - top;
            assert_eq!(width.max(height), 48, "{icon:?} visible size");
            assert!(
                left.abs_diff(pixels.width() - right) <= 1,
                "{icon:?} horizontal alignment"
            );
            assert!(
                top.abs_diff(pixels.height() - bottom) <= 1,
                "{icon:?} vertical alignment"
            );
        }
    }
    #[test]
    fn encoded_protocols_fill_the_rail_height() {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Kitty);
        let protocols = protocols_for_icon(&picker, AgentIcon::Claude).unwrap();

        assert_eq!(protocols.wide.size(), SIZE);
        assert_eq!(protocols.bordered.size(), BORDERED_SIZE);
    }

    #[test]
    fn disabled_renderer_uses_the_cell_fallback() {
        let renderer = AgentIcons::disabled();
        let backend = ratatui::backend::TestBackend::new(WIDTH, HEIGHT);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let rendered = terminal
            .draw(|frame| {
                assert!(!renderer.render(frame, AgentIcon::Claude, frame.area()));
            })
            .unwrap();
        assert!(
            rendered
                .buffer
                .content()
                .iter()
                .all(|cell| cell.symbol() == " ")
        );
    }
}
