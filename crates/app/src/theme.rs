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

/// The Simple UI palette, transcribed from `simple.css` `:root`
/// (the CSS is the authority; DESIGN.md's token list predates the
/// glass system). Surface/border tokens keep their CSS alpha —
/// iced composites them over whatever is beneath, matching the
/// browser's rendering over the backdrop gradient.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub bg: Color,
    pub surface: Color,
    pub surface_hover: Color,
    pub surface_solid: Color,
    pub surface_solid_hover: Color,
    pub surface_float: Color,
    pub border: Color,
    pub glass_edge: Color,
    pub fg: Color,
    pub muted: Color,
    pub placeholder: Color,
    pub accent: Color,
    pub accent_soft: Color,
    pub on_accent: Color,
    pub success: Color,
    pub success_soft: Color,
    pub danger: Color,
    pub danger_soft: Color,
}

/// The `simple.css` `:root` tokens, verbatim (alpha included).
pub fn palette() -> Palette {
    let rgb = Color::from_rgb8;
    let rgba = |r: u8, g: u8, b: u8, a: f32| {
        Color::from_rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a)
    };
    Palette {
        bg: rgb(0x0b, 0x0e, 0x10),
        surface: rgba(24, 29, 33, 0.30),
        surface_hover: rgba(46, 55, 62, 0.58),
        surface_solid: rgba(8, 11, 13, 0.55),
        surface_solid_hover: rgba(10, 14, 16, 0.68),
        surface_float: rgba(20, 24, 28, 0.50),
        border: rgba(150, 168, 180, 0.16),
        glass_edge: rgba(255, 255, 255, 0.18),
        fg: rgb(0xed, 0xf1, 0xf3),
        muted: rgb(0x98, 0xa4, 0xac),
        placeholder: rgba(154, 166, 174, 0.92),
        accent: rgb(0xf2, 0xc8, 0x8a),
        accent_soft: rgba(242, 200, 138, 0.14),
        on_accent: rgb(0x1b, 0x16, 0x08),
        success: rgb(0x5f, 0xd0, 0x8a),
        success_soft: rgba(95, 208, 138, 0.12),
        danger: rgb(0xff, 0x4d, 0x4f),
        danger_soft: rgba(255, 77, 79, 0.12),
    }
}

/// The CSS easings' shared shape (`cubic-bezier(0.2, 0.7, 0.2, 1)`
/// et al. read as ease-out at these durations).
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Eased animation progress for a transition that started at
/// `start`: 0 at the start, 1 once `duration_ms` elapsed (and
/// when no transition is running).
pub fn anim_progress(start: Option<std::time::Instant>, duration_ms: u64) -> f32 {
    match start {
        None => 1.0,
        Some(t0) => ease_out_cubic(t0.elapsed().as_millis() as f32 / duration_ms as f32),
    }
}

/// Blend `a` toward `b` by `t` (0 = `a`, 1 = `b`) in sRGB space.
/// Used to fake the CSS `opacity` dimming (iced has no widget
/// opacity): the disabled/ghosted treatments mix colors toward the
/// backdrop the element sits on.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::from_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        a.a + (b.a - a.a) * t,
    )
}

/// The glassmorphism fill (`--simple-glass-fill`, 155deg) as opaque
/// gradient stops: the CSS gradient is white-alpha highlights over
/// the translucent surface; pre-compositing those stops over the
/// backdrop base yields the same ramp as one iced background.
pub fn glass_fill() -> iced::Background {
    use iced::gradient::Linear;
    // Iced measures the gradient angle 90° off CSS's (0deg = to
    // the right here), so CSS 155deg is written as 155deg measured
    // the other way: 2.705 rad puts the bright stop top-left.
    let linear = Linear::new(2.705)
        .add_stop(0.0, Color::from_rgb8(0x36, 0x38, 0x3a))
        .add_stop(0.40, Color::from_rgb8(0x1c, 0x1f, 0x21))
        .add_stop(0.66, Color::from_rgb8(0x13, 0x16, 0x19))
        .add_stop(1.0, Color::from_rgb8(0x23, 0x25, 0x28));
    iced::Background::from(iced::Gradient::Linear(linear))
}

/// The home backdrop (`.simple-ui::before`): a gently lifted top
/// over a deeper floor. The CSS radial top glow has no linear
/// equivalent; the top stop takes its average lift instead.
pub fn backdrop() -> iced::Background {
    use iced::gradient::Linear;
    // CSS 180deg (to the bottom) is PI in iced's angle measure.
    let linear = Linear::new(core::f32::consts::PI)
        .add_stop(0.0, Color::from_rgb8(0x10, 0x13, 0x15))
        .add_stop(0.55, Color::from_rgb8(0x0d, 0x10, 0x13))
        .add_stop(1.0, Color::from_rgb8(0x09, 0x0b, 0x0d));
    iced::Background::from(iced::Gradient::Linear(linear))
}

/// `.simple-primary`'s fill: a white sheen over the accent, fading
/// by 62%; hover is the same ramp at `brightness(1.08)`.
pub fn primary_fill(hovered: bool) -> iced::Background {
    use iced::gradient::Linear;
    let (top, base) = if hovered {
        (
            Color::from_rgb8(255, 226, 170),
            Color::from_rgb8(255, 216, 149),
        )
    } else {
        (
            Color::from_rgb8(244, 209, 157),
            Color::from_rgb8(242, 200, 138),
        )
    };
    let linear = Linear::new(core::f32::consts::PI)
        .add_stop(0.0, top)
        .add_stop(0.62, base)
        .add_stop(1.0, base);
    iced::Background::from(iced::Gradient::Linear(linear))
}

/// `--simple-glass-shadow`'s outer two-step seat (the inset sheen
/// has no iced equivalent and is dropped).
pub fn glass_shadow() -> iced::Shadow {
    iced::Shadow {
        color: Color::from_rgba(0.0, 0.0, 0.0, 0.44),
        offset: iced::Vector::new(0.0, 22.0),
        // CSS blur radii feather ~2x their sigma in iced's shadow.
        blur_radius: 25.0,
    }
}

/// The floating-layer shadow (`.simple-dropdown`): `0 16px 40px
/// rgba(0,0,0,0.5)`.
pub fn float_shadow() -> iced::Shadow {
    iced::Shadow {
        color: Color::from_rgba(0.0, 0.0, 0.0, 0.50),
        offset: iced::Vector::new(0.0, 16.0),
        blur_radius: 20.0,
    }
}

/// `.simple-primary`'s warm glow: `0 12px 28px rgba(242,200,138,0.24)`.
pub fn primary_shadow() -> iced::Shadow {
    iced::Shadow {
        color: Color::from_rgba(242.0 / 255.0, 200.0 / 255.0, 138.0 / 255.0, 0.24),
        offset: iced::Vector::new(0.0, 12.0),
        blur_radius: 14.0,
    }
}

/// The shared glass card recipe (`.simple-dropdown`, settings
/// lists, steps, choices, FAQ, fixes list): glass fill, hairline
/// edge, soft seat shadow.
pub fn card_style(radius: f32) -> iced::widget::container::Style {
    iced::widget::container::Style {
        background: Some(glass_fill()),
        border: iced::Border {
            color: palette().glass_edge,
            width: 1.0,
            radius: radius.into(),
        },
        // No shadow: tiny-skia composites container shadows over
        // clipped scrollable content (rows dim progressively),
        // and the CSS glass seat shadow is near-invisible on the
        // dark panel anyway.
        shadow: iced::Shadow::default(),
        ..iced::widget::container::Style::default()
    }
}

/// Builds the iced [`iced::Theme`] for the Simple UI. iced's palette
/// has only background/text/primary/success/warning/danger slots:
/// the champagne accent is primary (and warning), `--simple-success`
/// green is success, and danger maps to danger. Screens that need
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
                success: Color::from_rgb8(0x5f, 0xd0, 0x8a),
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
        // Values transcribed from `simple.css` `:root` (DESIGN.md's
        // token list predates the glass system and is stale here).
        let p = palette();
        let rgba = |r: u8, g: u8, b: u8, a: f32| {
            Color::from_rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a)
        };
        assert_eq!(p.bg, Color::from_rgb8(0x0b, 0x0e, 0x10));
        assert_eq!(p.surface, rgba(24, 29, 33, 0.30));
        assert_eq!(p.surface_hover, rgba(46, 55, 62, 0.58));
        assert_eq!(p.surface_solid, rgba(8, 11, 13, 0.55));
        assert_eq!(p.surface_solid_hover, rgba(10, 14, 16, 0.68));
        assert_eq!(p.surface_float, rgba(20, 24, 28, 0.50));
        assert_eq!(p.border, rgba(150, 168, 180, 0.16));
        assert_eq!(p.glass_edge, rgba(255, 255, 255, 0.18));
        assert_eq!(p.fg, Color::from_rgb8(0xed, 0xf1, 0xf3));
        assert_eq!(p.muted, Color::from_rgb8(0x98, 0xa4, 0xac));
        assert_eq!(p.placeholder, rgba(154, 166, 174, 0.92));
        assert_eq!(p.accent, Color::from_rgb8(0xf2, 0xc8, 0x8a));
        assert_eq!(p.accent_soft, rgba(242, 200, 138, 0.14));
        assert_eq!(p.on_accent, Color::from_rgb8(0x1b, 0x16, 0x08));
        assert_eq!(p.success, Color::from_rgb8(0x5f, 0xd0, 0x8a));
        assert_eq!(p.success_soft, rgba(95, 208, 138, 0.12));
        assert_eq!(p.danger, Color::from_rgb8(0xff, 0x4d, 0x4f));
        assert_eq!(p.danger_soft, rgba(255, 77, 79, 0.12));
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
