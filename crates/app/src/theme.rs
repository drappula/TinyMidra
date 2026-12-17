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

/// The flat window backdrop (`palette().bg`): translucent surfaces
/// that sit directly on the window composite over this.
pub fn window_bg() -> Color {
    Color::from_rgb8(0x0b, 0x0e, 0x10)
}

/// The flat glass-card fill (`glass_fill()`): translucent surfaces
/// inside cards/dropdowns/lists composite over this.
pub fn card_bg() -> Color {
    Color::from_rgb8(0x1c, 0x1f, 0x21)
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Retune `fg`'s alpha so compositing it (in wgpu's linear space)
/// over `backdrop` reproduces the color that compositing the
/// *original* `fg` over the same backdrop in sRGB space (tiny-skia /
/// browser semantics, which the CSS tokens were authored against)
/// would have produced. RGB is unchanged; per-channel alphas are
/// averaged (they agree closely for this palette's near-neutral
/// backdrops). Light-over-dark alphas shrink several-fold; dark
/// fills over lighter backdrops grow slightly.
pub fn blend_over(fg: Color, backdrop: Color) -> Color {
    let mut sum = 0.0f32;
    let mut count = 0u32;
    for (f, b) in [(fg.r, backdrop.r), (fg.g, backdrop.g), (fg.b, backdrop.b)] {
        let denom = srgb_to_linear(f) - srgb_to_linear(b);
        if denom.abs() < 1e-6 {
            continue;
        }
        // The sRGB-space composite the CSS alpha was authored for,
        // expressed in linear space (what wgpu blending must hit).
        let target_lin = srgb_to_linear(fg.a * f + (1.0 - fg.a) * b);
        sum += (target_lin - srgb_to_linear(b)) / denom;
        count += 1;
    }
    let alpha = if count == 0 {
        fg.a
    } else {
        (sum / count as f32).clamp(0.0, 1.0)
    };
    Color::from_rgba(fg.r, fg.g, fg.b, alpha)
}

/// `blend_over` for a white overlay at `alpha` (hover washes, hairline
/// borders, switch tracks): the common ad-hoc shape in the screens.
pub fn white_blend_over(alpha: f32, backdrop: Color) -> Color {
    blend_over(Color::from_rgba(1.0, 1.0, 1.0, alpha), backdrop)
}

/// `blend_over` averaged over the window and card backdrops, for
/// tokens that sit on both (text inputs, selections, hairlines).
fn blend_over_both(fg: Color) -> Color {
    let a = blend_over(fg, window_bg());
    let b = blend_over(fg, card_bg());
    Color::from_rgba(fg.r, fg.g, fg.b, (a.a + b.a) / 2.0)
}

/// The `simple.css` `:root` tokens: RGB verbatim; translucent alphas
/// retuned via [`blend_over`] for wgpu's linear compositing (see its
/// docs). Each token is compensated over its dominant backdrop
/// (window, card, or the average of both).
pub fn palette() -> Palette {
    let rgb = Color::from_rgb8;
    let rgba = |r: u8, g: u8, b: u8, a: f32| {
        Color::from_rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a)
    };
    Palette {
        bg: rgb(0x0b, 0x0e, 0x10),
        surface: blend_over(rgba(24, 29, 33, 0.30), window_bg()),
        surface_hover: blend_over(rgba(46, 55, 62, 0.58), card_bg()),
        surface_solid: blend_over_both(rgba(8, 11, 13, 0.55)),
        surface_solid_hover: blend_over_both(rgba(10, 14, 16, 0.68)),
        surface_float: blend_over(rgba(20, 24, 28, 0.50), card_bg()),
        border: blend_over_both(rgba(150, 168, 180, 0.16)),
        glass_edge: blend_over(rgba(255, 255, 255, 0.18), window_bg()),
        fg: rgb(0xed, 0xf1, 0xf3),
        muted: rgb(0x98, 0xa4, 0xac),
        placeholder: blend_over_both(rgba(154, 166, 174, 0.92)),
        accent: rgb(0xf2, 0xc8, 0x8a),
        accent_soft: blend_over_both(rgba(242, 200, 138, 0.14)),
        on_accent: rgb(0x1b, 0x16, 0x08),
        success: rgb(0x5f, 0xd0, 0x8a),
        success_soft: blend_over(rgba(95, 208, 138, 0.12), card_bg()),
        danger: rgb(0xff, 0x4d, 0x4f),
        danger_soft: blend_over(rgba(255, 77, 79, 0.12), card_bg()),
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

/// The glass fill (`--simple-glass-fill`) as a flat color: the CSS
/// gradient's dominant mid stop, pre-composited over the backdrop
/// base. Flat fills are deliberate — gradient paint on every widget
/// every frame is a large share of tiny-skia repaint cost while
/// scrolling (the CSS sheen is near-invisible on the dark panel).
pub fn glass_fill() -> iced::Background {
    iced::Background::Color(Color::from_rgb8(0x1c, 0x1f, 0x21))
}

/// The home backdrop (`.simple-ui::before`) as a flat color: the
/// gradient's mid stop. Flat (not a full-window gradient) for the
/// same tiny-skia repaint reason as [`glass_fill`].
pub fn backdrop() -> iced::Background {
    iced::Background::Color(Color::from_rgb8(0x0d, 0x10, 0x13))
}

/// `.simple-primary`'s fill as a flat color (the ramp's base stop;
/// hover keeps the `brightness(1.08)` lift). Flat for the same
/// tiny-skia repaint reason as [`glass_fill`].
pub fn primary_fill(hovered: bool) -> iced::Background {
    iced::Background::Color(if hovered {
        Color::from_rgb8(255, 216, 149)
    } else {
        Color::from_rgb8(242, 200, 138)
    })
}

/// The shared card recipe (`.simple-dropdown`, settings lists,
/// steps, choices, FAQ, fixes list): flat fill, hairline edge.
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
        // RGB transcribed from `simple.css` `:root` (DESIGN.md's
        // token list predates the glass system and is stale here).
        // Translucent alphas are the wgpu-linear-compensated values
        // (see `blend_over`): RGB must match the CSS literals exactly,
        // alpha must land on the compensated target for the token's
        // backdrop (window/card/average, per `palette()`).
        let p = palette();
        let rgba = |r: u8, g: u8, b: u8, a: f32| {
            Color::from_rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, a)
        };
        let approx = |c: Color, r: u8, g: u8, b: u8, a: f32| {
            assert_eq!(c, rgba(r, g, b, c.a), "rgb must stay verbatim");
            assert!((c.a - a).abs() < 0.002, "alpha {a} expected, got {}", c.a);
        };
        assert_eq!(p.bg, Color::from_rgb8(0x0b, 0x0e, 0x10));
        approx(p.surface, 24, 29, 33, 0.2385);
        approx(p.surface_hover, 46, 55, 62, 0.5093);
        approx(p.surface_solid, 8, 11, 13, 0.6060);
        approx(p.surface_solid_hover, 10, 14, 16, 0.7201);
        approx(p.surface_float, 20, 24, 28, 0.5286);
        approx(p.border, 150, 168, 180, 0.0490);
        approx(p.glass_edge, 255, 255, 255, 0.0370);
        assert_eq!(p.fg, Color::from_rgb8(0xed, 0xf1, 0xf3));
        assert_eq!(p.muted, Color::from_rgb8(0x98, 0xa4, 0xac));
        approx(p.placeholder, 154, 166, 174, 0.8502);
        assert_eq!(p.accent, Color::from_rgb8(0xf2, 0xc8, 0x8a));
        approx(p.accent_soft, 242, 200, 138, 0.0384);
        assert_eq!(p.on_accent, Color::from_rgb8(0x1b, 0x16, 0x08));
        assert_eq!(p.success, Color::from_rgb8(0x5f, 0xd0, 0x8a));
        approx(p.success_soft, 95, 208, 138, 0.0473);
        assert_eq!(p.danger, Color::from_rgb8(0xff, 0x4d, 0x4f));
        approx(p.danger_soft, 255, 77, 79, 0.0578);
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
