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

//! Get-key wizard: transliteration of the key-guide section of
//! `simple.js` (`KEY_GUIDES`, `openKeyGuide`, `renderKeyGuideSteps`,
//! `updateKeyGuideView`, `onKeyCheck`) into a stepped panel. The
//! guide is per-provider end to end: every entry point (settings
//! rows, provider-flow choices) opens it via `OpenKeyGuide(kind)`
//! and `Panel::KeyGuide(kind)` carries the kind into the view.
//!
//! Deviations from the JS carousel, deliberate:
//! - The viewport renders prev/active/next cards in a 360 px
//!   clipped window with the active card centered and neighbours
//!   dimmed toward the panel (iced has no widget opacity or
//!   measuring track, so the column is centered instead of
//!   translated by measured offsets). Next/Back walk the same
//!   steps, Next hides on the last step, and Back at the first
//!   step closes the panel (brief Step 3).
//! - Step copy is stored with its `<strong>` markup verbatim and
//!   rendered as runs (accent semibold inside `<strong>`, plain
//!   elsewhere), since iced text has no inline-span styling.
//! - Editing the pasted key after verification does not clear the
//!   verified snapshot: Done saves the key that was checked
//!   (`_keyGuide.key` in the JS), exactly as Python behaves.

use crate::screens::home;
use crate::screens::settings_screen::{self, KeyCheckOrigin, PendingKeyCheck};
use crate::state::{App, FocusTarget, Message, Panel};
use crate::theme;
use iced::widget::{
    Space, button, column, container, mouse_area, row, scrollable, stack, text, text_input,
};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_providers::ProviderKind;

/// Guide status after an `Ok` verdict (`onKeyCheck` verbatim).
pub const VERIFIED_STATUS: &str = "Key verified. Click Done to save it.";
/// Guide status after a `Rejected` verdict (verbatim).
pub const REJECTED_STATUS: &str = "That key was not accepted. Check it and try again.";
/// Guide status after an `Unknown` verdict. New copy: Task 15's
/// verdict collapses Python's server/network reasons, and an
/// unverifiable key must not be reported as rejected.
pub const UNKNOWN_STATUS: &str = "Could not verify the key. Try again.";

/// One guide step (`KEY_GUIDES` rows in `simple.js`). `text_html`
/// keeps the JS `<strong>` markup verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuideStep {
    pub text_html: String,
    pub url: Option<&'static str>,
    pub has_input: bool,
    pub show_auth_key_mock: bool,
}

/// `(title, steps)` for a provider, from `simple.js` `KEY_GUIDES`
/// verbatim. Only Hubcap/Ryuu have guides; other providers return
/// the generic title with no steps (no entry point opens them).
pub fn key_guide(provider: ProviderKind) -> (String, Vec<GuideStep>) {
    fn step(
        text: &str,
        url: Option<&'static str>,
        has_input: bool,
        show_auth_key_mock: bool,
    ) -> GuideStep {
        GuideStep {
            text_html: text.to_string(),
            url,
            has_input,
            show_auth_key_mock,
        }
    }
    match provider {
        ProviderKind::Hubcap => (
            "Get a Hubcap key".to_string(),
            vec![
                step(
                    "Join the <strong>Hubcap Manifests</strong> Discord server.",
                    Some("https://discord.gg/hubcapsmanifest"),
                    false,
                    false,
                ),
                step(
                    "Login to the <strong>Hubcap Manifests</strong> website.",
                    Some("https://hubcapmanifest.com/auth/discord"),
                    false,
                    false,
                ),
                step(
                    "Open the <strong>API Keys</strong> page.",
                    Some("https://hubcapmanifest.com/api-keys/stats"),
                    false,
                    false,
                ),
                step(
                    "Click <strong>Generate Key</strong>, then click <strong>Generate</strong> when prompted.",
                    None,
                    false,
                    false,
                ),
                step(
                    "Click <strong>Copy</strong> and paste the key below.",
                    None,
                    true,
                    false,
                ),
            ],
        ),
        ProviderKind::Ryuu => (
            "Get a Ryuu key".to_string(),
            vec![
                step(
                    "Join <strong>Ryuu's Manifests</strong> Discord server.",
                    Some("https://discord.gg/manifests"),
                    false,
                    false,
                ),
                step(
                    "Login to <strong>Ryuu's Manifests</strong> website.",
                    Some("https://generator.ryuu.lol/"),
                    false,
                    false,
                ),
                step(
                    "Open the <strong>API</strong> page.",
                    Some("https://generator.ryuu.lol/api"),
                    false,
                    false,
                ),
                step(
                    "Copy the <strong>auth_key</strong> shown in the site and paste it.",
                    None,
                    true,
                    true,
                ),
            ],
        ),
        _ => ("Get a key".to_string(), Vec::new()),
    }
}

/// Open wizard state (`_keyGuide` in `simple.js`): the provider, the
/// current step index, the pasted draft, the verified snapshot, the
/// status line, and whether a check is in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuideState {
    pub kind: ProviderKind,
    pub index: usize,
    pub draft: String,
    pub verified_key: Option<String>,
    pub status: Option<String>,
    pub checking: bool,
}

impl GuideState {
    pub fn new(kind: ProviderKind) -> Self {
        Self {
            kind,
            index: 0,
            draft: String::new(),
            verified_key: None,
            status: None,
            checking: false,
        }
    }
}

fn reset_input_focus(app: &mut App) {
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    app.guide_key_focused = false;
}

/// `openKeyGuide(provider)`: fresh wizard state, guide panel open,
/// focus ring reset for the new panel.
pub(crate) fn open_guide(app: &mut App, kind: ProviderKind) -> Task<Message> {
    if !matches!(kind, ProviderKind::Hubcap | ProviderKind::Ryuu) {
        return Task::none();
    }
    app.panel = Panel::KeyGuide(kind);
    app.key_guide_state = Some(GuideState::new(kind));
    // A fresh guide abandons whatever check was in flight; its late
    // verdict is dropped by the generation guard at the stream level.
    settings_screen::clear_pending_check(app);
    app.focus_target = None;
    reset_input_focus(app);
    Task::none()
}

/// Close the guide panel and drop its state (the JS `closePanel`
/// hides the section; reopening always re-inits via `openKeyGuide`).
fn close_guide(app: &mut App) {
    app.panel = Panel::None;
    app.key_guide_state = None;
    app.guide_key_focused = false;
    // Closing abandons an in-flight check: its verdict must not
    // persist whatever key a later surface check registers.
    settings_screen::clear_pending_check(app);
}

/// The nav Next button: advance one step, stopping at the last
/// (`updateKeyGuideView` hides Next there; the handler guards too).
pub(crate) fn guide_next(app: &mut App) -> Task<Message> {
    if let Some(guide) = &mut app.key_guide_state {
        let last = key_guide(guide.kind).1.len().saturating_sub(1);
        if guide.index < last {
            guide.index += 1;
        }
    }
    Task::none()
}

/// The head Back button and Esc: walk one step back, or close the
/// panel from the first step (`simple-key-guide-back` handler).
pub(crate) fn guide_back(app: &mut App) -> Task<Message> {
    match app.key_guide_state.as_mut() {
        Some(guide) if guide.index > 0 => {
            guide.index -= 1;
            Task::none()
        }
        Some(_) => {
            close_guide(app);
            Task::none()
        }
        None => Task::none(),
    }
}

/// The final-step key input's text changed.
pub(crate) fn guide_input_changed(app: &mut App, value: String) -> Task<Message> {
    if let Some(guide) = &mut app.key_guide_state {
        guide.draft = value;
    }
    app.guide_key_focused = true;
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    Task::none()
}

/// The guide input gained/lost focus (mouse press in the view; 0.14
/// text inputs expose no focus callbacks).
pub(crate) fn guide_input_focus_changed(app: &mut App, focused: bool) -> Task<Message> {
    app.guide_key_focused = focused;
    if focused {
        app.search_input_focused = false;
        app.provider_key_focused = false;
        app.settings_key_focused = None;
    }
    Task::none()
}

/// The guide input's widget id (mirrors `simple-key-guide-input`).
pub(crate) fn guide_input_id() -> iced::widget::Id {
    iced::widget::Id::new("simple-key-guide-input")
}

/// The final step's Check/Done button (one button in the JS):
/// verified → persist the checked key, sync credentials, and close;
/// otherwise trim the draft (empty refocuses the input) and spawn
/// the `check_key` task. The button reads "Checking…" meanwhile.
pub(crate) fn guide_check_pressed(app: &mut App) -> Task<Message> {
    let Some(guide) = &app.key_guide_state else {
        return Task::none();
    };
    let kind = guide.kind;
    if let Some(verified) = guide.verified_key.clone() {
        // Stay open on a failed save (persist_key toasts it) so the
        // verified key can be retried; close only on success.
        if settings_screen::persist_key(app, kind, &verified) {
            close_guide(app);
        }
        return Task::none();
    }
    if guide.checking {
        tracing::debug!("key guide: check already running for {kind:?}; ignoring");
        return Task::none();
    }
    // One check in flight at a time across both surfaces (see
    // `settings_key_saved`): refuse rather than overwrite the slot.
    if let Some(pending) = &app.pending_key_check {
        tracing::debug!(
            "key guide: check for {:?} already in flight; ignoring {kind:?} request",
            pending.kind
        );
        return Task::none();
    }
    let value = guide.draft.trim().to_string();
    if value.is_empty() {
        app.guide_key_focused = true;
        app.search_input_focused = false;
        app.provider_key_focused = false;
        app.settings_key_focused = None;
        return iced::advanced::widget::operate(
            iced::advanced::widget::operation::focusable::focus::<()>(guide_input_id()),
        )
        .map(|_| Message::FocusOperationDone);
    }
    let captured = settings_screen::register_pending_check(
        app,
        PendingKeyCheck {
            kind,
            key: value.clone(),
            origin: KeyCheckOrigin::Guide,
        },
    );
    if let Some(guide) = &mut app.key_guide_state {
        guide.checking = true;
    }
    settings_screen::key_check_task(app, kind, value, captured)
}

/// Tab order on the guide (DOM order): head Back, the active step's
/// controls (Open, then input + Check/Done on the final step), then
/// nav Next (hidden on the last step) and Cancel.
pub(crate) fn focus_targets(app: &App) -> Vec<FocusTarget> {
    let Some(guide) = &app.key_guide_state else {
        return Vec::new();
    };
    let (_, steps) = key_guide(guide.kind);
    let mut targets = vec![FocusTarget::GuideHeaderBack];
    if let Some(step) = steps.get(guide.index) {
        if let Some(url) = step.url {
            targets.push(FocusTarget::GuideOpen(url));
        }
        if step.has_input {
            targets.push(FocusTarget::GuideKeyInput);
            targets.push(FocusTarget::GuideCheckBtn);
        }
        if guide.index + 1 < steps.len() {
            targets.push(FocusTarget::GuideNextBtn);
        }
    }
    targets.push(FocusTarget::GuideCancelBtn);
    targets
}

// ── Views ───────────────────────────────────────────────────────────

/// `.simple-primary`: the accent-filled button (mirrors the
/// provider-flow primary; kept local so the label can switch between
/// Check / Checking… / Done).
fn primary_button(label: String, message: Message, focused: bool) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label).size(14))
        .on_press(message)
        .padding(Padding {
            top: 6.0,
            right: 20.0,
            bottom: 6.0,
            left: 20.0,
        })
        .height(44.0)
        .style(
            move |_theme: &iced::Theme, status: button::Status| button::Style {
                background: Some(theme::primary_fill(home::is_hovered(status))),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: Color::from_rgba(1.0, 1.0, 1.0, 0.18),
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: p.on_accent,
                ..button::Style::default()
            },
        )
        .into()
}

/// `.simple-text-button`: the quiet Cancel in the nav row.
fn text_button(label: &str, message: Message, focused: bool) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label.to_string()).size(13))
        .on_press(message)
        .padding(Padding {
            top: 8.0,
            right: 12.0,
            bottom: 8.0,
            left: 12.0,
        })
        .style(move |_theme: &iced::Theme, status: button::Status| {
            let hovered = home::is_hovered(status);
            button::Style {
                background: Some(iced::Background::Color(Color::TRANSPARENT)),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: Color::TRANSPARENT,
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: if hovered { p.accent } else { p.muted },
                ..button::Style::default()
            }
        })
        .into()
}

/// Render a step's `text_html` as runs: `<strong>` segments in
/// accent semibold, the rest in plain fg (`.simple-key-guide-text`).
/// `base`/`strong_color` let inactive cards render pre-dimmed.
fn rich_text(html: &str, base: Color, strong_color: Color) -> Element<'static, Message> {
    let mut runs = row![].spacing(0).align_y(Alignment::Center);
    let mut rest = html;
    let mut strong = false;
    while !rest.is_empty() {
        if let Some(stripped) = rest.strip_prefix("<strong>") {
            strong = true;
            rest = stripped;
        } else if let Some(stripped) = rest.strip_prefix("</strong>") {
            strong = false;
            rest = stripped;
        } else {
            let end = rest
                .find('<')
                .filter(|&index| {
                    rest[index..].starts_with("<strong>") || rest[index..].starts_with("</strong>")
                })
                .unwrap_or(rest.len());
            let (segment, tail) = rest.split_at(end);
            if !segment.is_empty() {
                let run = text(segment.to_string()).size(14).line_height(1.6);
                runs = runs.push(if strong {
                    run.font(home::semibold()).color(strong_color)
                } else {
                    run.color(base)
                });
            }
            rest = tail;
        }
    }
    runs.into()
}

/// The Ryuu `auth_key (keep private)` mock block
/// (`.simple-key-guide-shot`): label, dashed-value pill (solid here;
/// iced borders have no dash), and the Reset pill at the right.
fn auth_key_mock() -> Element<'static, Message> {
    let p = theme::palette();
    let pill = |label: &'static str, muted: bool| {
        container(
            text(label)
                .size(13)
                .color(if muted { p.muted } else { p.fg }),
        )
        .padding(Padding {
            top: 4.0,
            right: 10.0,
            bottom: 4.0,
            left: 10.0,
        })
        .style(move |_theme: &iced::Theme| container::Style {
            border: iced::Border {
                color: p.border,
                width: 1.0,
                radius: 999.0.into(),
            },
            ..container::Style::default()
        })
    };
    container(
        row![
            text("auth_key (keep private)").size(13).color(p.muted),
            pill("your_key_here", false),
            Space::new().width(Length::Fill),
            pill("Reset", true),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .padding(14.0)
    .style(move |_theme: &iced::Theme| container::Style {
        background: Some(iced::Background::Color(p.bg)),
        border: iced::Border {
            color: p.border,
            width: 1.0,
            radius: 10.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

pub fn view(app: &App, kind: ProviderKind) -> Element<'_, Message> {
    let Some(guide) = &app.key_guide_state else {
        return container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    };
    let (title, steps) = key_guide(kind);
    let focused = |target: FocusTarget| app.focus_target.as_ref() == Some(&target);
    let head = settings_screen::panel_head(
        &title,
        Message::GuideBack,
        guide.index == 0,
        focused(FocusTarget::GuideHeaderBack),
    );

    // The step viewport (`.simple-key-guide-viewport`): prev /
    // active / next cards in a 360 px clipped window, the active
    // card centered, neighbours dimmed (see `guide_step_card`),
    // with 64 px gradient masks fading the track edges.
    let mut track = column![].spacing(10).width(Length::Fill);
    for offset in [-1isize, 0, 1] {
        let Some(index) = guide.index.checked_add_signed(offset) else {
            continue;
        };
        let Some(step) = steps.get(index) else {
            continue;
        };
        track = track.push(guide_step_card(app, guide, step, index, offset == 0));
    }
    let track_centered = container(track)
        .width(Length::Fill)
        .height(360.0)
        .align_y(Alignment::Center);
    let viewport = container(stack![
        track_centered,
        container(fade_mask(true))
            .height(360.0)
            .align_y(Alignment::Start),
        container(fade_mask(false))
            .height(360.0)
            .align_y(Alignment::End),
    ])
    .width(Length::Fill)
    .height(360.0)
    .clip(true);
    let mut nav = row![].spacing(10).align_y(Alignment::Center);
    if guide.index + 1 < steps.len() {
        nav = nav.push(primary_button(
            "Next".to_string(),
            Message::GuideNext,
            focused(FocusTarget::GuideNextBtn),
        ));
    }
    nav = nav.push(text_button(
        "Cancel",
        Message::ClosePanel,
        focused(FocusTarget::GuideCancelBtn),
    ));

    let shell = column![
        head,
        viewport,
        container(nav).padding(Padding {
            top: 14.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
    ]
    .spacing(0)
    .width(home::shell_width(app))
    .align_x(Alignment::Start);
    let centered = container(shell)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: home::shell_top_padding(app),
            right: home::shell_side_padding(app),
            bottom: home::shell_top_padding(app),
            left: home::shell_side_padding(app),
        });
    mouse_area(
        scrollable(centered)
            .id("guide-scroll")
            .on_scroll(|vp| home::scroll_view_message("guide-scroll", vp))
            .direction(home::slim_scrollbars())
            .style(home::slim_scrollbar_style)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_scroll(|delta| home::smooth_wheel_message("guide-scroll", delta))
    .into()
}

/// One `.simple-key-guide-step` card. Inactive neighbours render
/// dimmed and inert (no buttons, disabled input) — the CSS
/// `opacity: .4` + `pointer-events: none` treatment approximated
/// by mixing colors toward the panel background.
fn guide_step_card(
    app: &App,
    guide: &GuideState,
    step: &GuideStep,
    index: usize,
    active: bool,
) -> Element<'static, Message> {
    let p = theme::palette();
    let focused = |target: FocusTarget| app.focus_target.as_ref() == Some(&target);
    let dim = |c: Color| if active { c } else { theme::mix(c, p.bg, 0.6) };
    let number = container(
        text((index + 1).to_string())
            .size(12)
            .font(home::semibold())
            .color(dim(p.accent)),
    )
    .width(22.0)
    .height(22.0)
    .center_x(Length::Fixed(22.0))
    .center_y(Length::Fixed(22.0))
    .style(move |_theme: &iced::Theme| container::Style {
        border: iced::Border {
            color: p.border,
            width: 1.0,
            radius: 11.0.into(),
        },
        ..container::Style::default()
    });
    let mut card = column![].spacing(0).width(Length::Fill);
    card = card.push(
        row![number, rich_text(&step.text_html, dim(p.fg), dim(p.accent))]
            .spacing(12)
            .align_y(Alignment::Center)
            .width(Length::Fill),
    );
    if active && step.show_auth_key_mock {
        card = card.push(container(auth_key_mock()).padding(Padding {
            top: 8.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }));
    }
    if step.has_input {
        if active {
            let input = text_input("Paste your key here", &guide.draft)
                .id(guide_input_id())
                .secure(true)
                .on_input(Message::GuideInputChanged)
                .width(Length::Fill)
                .padding(Padding {
                    top: 14.0,
                    right: 16.0,
                    bottom: 14.0,
                    left: 16.0,
                })
                .style(move |_theme, status| settings_screen::api_key_input_style(status));
            // 0.14 text inputs have no focus callbacks; a press on
            // the field records that it owns the keyboard.
            let field = mouse_area(input).on_press(Message::GuideInputFocusChanged(true));
            card = card.push(container(field).padding(Padding {
                top: 8.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }));
            if let Some(status) = &guide.status {
                card = card.push(
                    container(text(status.clone()).size(13).color(p.muted)).padding(Padding {
                        top: 10.0,
                        right: 0.0,
                        bottom: 0.0,
                        left: 0.0,
                    }),
                );
            }
        } else {
            let input = text_input("Paste your key here", "")
                .secure(true)
                .width(Length::Fill)
                .padding(Padding {
                    top: 14.0,
                    right: 16.0,
                    bottom: 14.0,
                    left: 16.0,
                })
                .style(move |_theme, status| settings_screen::api_key_input_style(status));
            card = card.push(container(input).padding(Padding {
                top: 8.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }));
        }
    }
    if active {
        let mut actions = row![].spacing(8).align_y(Alignment::Center);
        let mut has_actions = false;
        if let Some(url) = step.url {
            has_actions = true;
            actions = actions.push(home::secondary_button(
                "Open",
                Message::OpenUrl(url.to_string()),
                focused(FocusTarget::GuideOpen(url)),
            ));
        }
        if step.has_input {
            let label = if guide.checking {
                "Checking…"
            } else if guide.verified_key.is_some() {
                "Done"
            } else {
                "Check"
            };
            has_actions = true;
            actions = actions.push(primary_button(
                label.to_string(),
                Message::GuideCheckPressed,
                focused(FocusTarget::GuideCheckBtn),
            ));
        }
        if has_actions {
            card = card.push(pad_top(actions.into(), 14.0));
        }
    }
    container(card.padding(16.0))
        .width(Length::Fill)
        .style(move |_theme: &iced::Theme| container::Style {
            border: iced::Border {
                color: p.border,
                width: 1.0,
                radius: 12.0.into(),
            },
            ..container::Style::default()
        })
        .into()
}

/// The viewport's 64 px edge fade (`.simple-key-guide-viewport`
/// `::before`/`::after`): the panel color dissolving into the
/// track. `top` fades downward from solid; `false` upward.
fn fade_mask(top: bool) -> Element<'static, Message> {
    let p = theme::palette();
    let solid = Color::from_rgba(p.bg.r, p.bg.g, p.bg.b, 1.0);
    let clear = Color::from_rgba(p.bg.r, p.bg.g, p.bg.b, 0.0);
    let (from, to) = if top { (solid, clear) } else { (clear, solid) };
    let linear = iced::gradient::Linear::new(core::f32::consts::PI)
        .add_stop(0.0, from)
        .add_stop(1.0, to);
    let style = container::Style {
        background: Some(iced::Background::from(iced::Gradient::Linear(linear))),
        ..container::Style::default()
    };
    container(Space::new())
        .width(Length::Fill)
        .height(64.0)
        .style(move |_theme: &iced::Theme| style)
        .into()
}

/// A 14 px top gap above a step's action row (`.simple-key-guide-actions`).
fn pad_top(element: Element<'static, Message>, top: f32) -> Element<'static, Message> {
    container(element)
        .padding(Padding {
            top,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .into()
}
