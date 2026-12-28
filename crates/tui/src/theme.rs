//! Colors, for terminals with and without 24-bit color.

use std::env;

use ratatui::style::{Color, Modifier, Style};

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub accent: Style,
    pub dim: Style,
    pub border: Style,
    pub group: Style,
    pub error: Style,
}

pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

impl Theme {
    pub fn detect() -> Self {
        let full = env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit")
            // Windows Terminal has it but does not say so.
            || env::var_os("WT_SESSION").is_some();
        Self::new(full)
    }

    pub fn new(full_color: bool) -> Self {
        let pick = |rgb, indexed| {
            let color = if full_color {
                Color::from_u32(rgb)
            } else {
                Color::Indexed(indexed)
            };
            Style::new().fg(color)
        };
        Self {
            accent: pick(0x4f_d1_c5, 79),
            dim: pick(0xa3_a6_ad, 248),
            border: pick(0x5a_5d_66, 240),
            group: pick(0x9d_b8_ff, 111),
            error: pick(0xff_8f_8f, 210),
        }
    }
}
