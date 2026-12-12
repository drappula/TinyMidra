// NeoMidra - Steam game setup and manifest tool
// Copyright (c) 2025-2026 drappula (https://github.com/drappula)
//
// This file is part of NeoMidra.
//
// NeoMidra is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// NeoMidra is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with NeoMidra.  If not, see <https://www.gnu.org/licenses/>.

use iced::Color;

/// The Simple UI palette from `DESIGN.md` (`simple-*` color tokens).
/// Later screens style widgets from these values rather than the iced
/// theme's derived extended palette, so the Simple look stays exact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub surface_hover: Color,
    pub border: Color,
    pub fg: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub danger: Color,
}

/// The DESIGN.md Simple tokens, verbatim.
pub fn palette() -> Palette {
    Palette {
        bg: Color::from_rgb8(0x0e, 0x11, 0x13),
        surface: Color::from_rgb8(0x15, 0x19, 0x1c),
        surface_hover: Color::from_rgb8(0x1b, 0x20, 0x24),
        border: Color::from_rgb8(0x27, 0x2e, 0x33),
        fg: Color::from_rgb8(0xed, 0xf1, 0xf3),
        muted: Color::from_rgb8(0x98, 0xa4, 0xac),
        accent: Color::from_rgb8(0xd7, 0xb4, 0x6a),
        accent_soft: Color::from_rgba(
            0xd7 as f32 / 255.0,
            0xb4 as f32 / 255.0,
            0x6a as f32 / 255.0,
            0.12,
        ),
        danger: Color::from_rgb8(0xff, 0x4d, 0x4f),
    }
}

/// Builds the iced [`iced::Theme`] for the Simple UI. iced's palette has
/// only background/text/primary/success/warning/danger slots, so the gold
/// accent is primary (and warning), accent-light (`#e4c785` in DESIGN.md)
/// stands in for success, and danger maps to danger. Screens that need
/// surface/border/muted use [`palette()`] directly.
#[derive(Debug, Clone, Copy)]
pub struct SimpleTheme;

impl SimpleTheme {
    pub fn theme() -> iced::Theme {
        let p = palette();
        iced::Theme::custom(
            "Simple",
            iced::theme::Palette {
                background: p.bg,
                text: p.fg,
                primary: p.accent,
                success: Color::from_rgb8(0xe4, 0xc7, 0x85),
                warning: p.accent,
                danger: p.danger,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::Color;

    #[test]
    fn palette_matches_design_tokens() {
        let p = palette();
        assert_eq!(
            p.bg,
            Color::from_rgba(
                0x0e as f32 / 255.0,
                0x11 as f32 / 255.0,
                0x13 as f32 / 255.0,
                1.0
            )
        );
        assert_eq!(
            p.accent,
            Color::from_rgba(
                0xd7 as f32 / 255.0,
                0xb4 as f32 / 255.0,
                0x6a as f32 / 255.0,
                1.0
            )
        );
        // Remaining tokens from DESIGN.md `simple-*` colors.
        assert_eq!(p.surface, Color::from_rgb8(0x15, 0x19, 0x1c));
        assert_eq!(p.surface_hover, Color::from_rgb8(0x1b, 0x20, 0x24));
        assert_eq!(p.border, Color::from_rgb8(0x27, 0x2e, 0x33));
        assert_eq!(p.fg, Color::from_rgb8(0xed, 0xf1, 0xf3));
        assert_eq!(p.muted, Color::from_rgb8(0x98, 0xa4, 0xac));
        assert_eq!(
            p.accent_soft,
            Color::from_rgba(
                0xd7 as f32 / 255.0,
                0xb4 as f32 / 255.0,
                0x6a as f32 / 255.0,
                0.12
            )
        );
        assert_eq!(p.danger, Color::from_rgb8(0xff, 0x4d, 0x4f));
    }

    #[test]
    fn simple_theme_carries_design_palette() {
        let theme = SimpleTheme::theme();
        let p = theme.palette();
        let ours = palette();
        assert_eq!(p.background, ours.bg);
        assert_eq!(p.text, ours.fg);
        assert_eq!(p.primary, ours.accent);
        assert_eq!(p.danger, ours.danger);
    }
}
