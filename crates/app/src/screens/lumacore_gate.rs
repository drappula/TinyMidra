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

//! The LumaCore setup gate: the `#simple-panel-lumacore` panel plus
//! the home-screen visibility rule from `refreshLumacoreStatus` in
//! `simple.js`. The build is Windows-only (v1), so the gate applies
//! unconditionally — Python's `platform === 'win32'` check has no
//! other branch to mirror.
//!
//! Behaviour mirrors the JS handlers: the Install button disables
//! ("Installing…") and the status line reads "Installing LumaCore…"
//! until the install task reports; progress lines overwrite the
//! status text while the panel is open; on success the panel closes
//! and a forced re-check refreshes the gate (`onLcTask`); on failure
//! the status shows the failure message and Install re-enables. The
//! FAQ accordion keeps at most one item open (`simple-faq-item`).
//!
//! The provider-key probe outcomes become one notice toast per dead
//! provider (the brief's ruling: Python's per-provider modal dialogs
//! become toasts here — no modal state).

use crate::screens::home;
use crate::screens::settings_screen;
use crate::startup::{UpdateNotice, lc_check_task};
use crate::state::{App, FocusTarget, Message, Panel, Toast};
use crate::theme;
use iced::widget::{button, column, container, mouse_area, row, scrollable, text};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_core::lumacore::{LcStatus, LcVariant, install};
use neomidra_core::settings::{Settings, data_dir, keys};
use neomidra_providers::ProviderKind;
use neomidra_providers::probe::ProbeOutcome;
use std::sync::{Arc, Mutex};

/// The three FAQ entries, copy verbatim from `#simple-panel-lumacore`
/// in `index.html`.
pub const FAQ: [(&str, &str); 3] = [
    (
        "Will I get banned from Steam?",
        "Not likely. There have been no reported incidents of users being banned due to Steam client modifications. Some Steam users have had modifications for more than a decade with no repercussions.",
    ),
    (
        "Am I safe if I use an alt account?",
        "Only if you login to Steam using ONLY that alt account. The modification lives on your PC, so it doesn't matter which account you log into Steam with, the modification will still be there, and if Steam wanted to, they could easily flag any account you logged into Steam with on that PC with LumaCore installed.",
    ),
    (
        "Can I share this account with my friends so they can play these games?",
        "No. This modification stays entirely on your PC. It modifies your Steam app, not your Steam account.",
    ),
];

/// The intro paragraph under the panel heading, verbatim.
const INTRO: &str = "LumaCore is a Steam modification software. It allows NeoMidra to register unowned games in your Steam client.";

/// Gate/install state for the LumaCore panel and the home screen.
#[derive(Clone, Debug, Default)]
pub struct LumacoreGateState {
    /// Latest version-check answer; `None` until the first check
    /// lands (Python hides both home elements in that window).
    pub status: Option<LcStatus>,
    /// The panel status line (`#simple-lc-status`).
    pub status_text: String,
    /// An install task is running (Install button disabled).
    pub installing: bool,
    /// The open FAQ item index (at most one open at a time).
    pub open_faq: Option<usize>,
    /// A newer NeoMidra release from the startup self-update check.
    pub update_notice: Option<UpdateNotice>,
}

impl LumacoreGateState {
    /// The search field shows once a check confirms LumaCore is
    /// installed (`refreshLumacoreStatus`'s else branch).
    pub fn search_visible(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.installed.is_some())
    }

    /// The "Install LumaCore" setup action shows when a check has
    /// landed and LumaCore is not installed.
    pub fn setup_visible(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.installed.is_none())
    }
}

// ── Message handling ────────────────────────────────────────────────

/// `lc_version_checked` (`refreshLumacoreStatus`): remember the
/// answer; the home view derives which element shows from it.
pub(crate) fn status_checked(app: &mut App, status: LcStatus) -> Task<Message> {
    tracing::debug!(
        "lumacore gate: status checked (installed={:?}, search_visible={}, setup_visible={})",
        status.installed,
        status.installed.is_some(),
        status.installed.is_none()
    );
    app.lumacore.status = Some(status);
    Task::none()
}

/// The Install button (`#simple-lc-install` click): disable it,
/// announce, and spawn the install on a worker thread (core's
/// install has blocking phases — Steam close, extraction — so it
/// never runs on the UI runtime; the provider-flow precedent). The
/// worker loads settings fresh, mirroring the bridge's per-call
/// reads; the resolved Steam path is written in because install
/// reads it for the credential sync. Variant is always `release`
/// from the simple UI, like the JS click handler.
pub(crate) fn install_clicked(app: &mut App) -> Task<Message> {
    if app.lumacore.installing {
        tracing::debug!("lumacore install requested while one is already running; ignoring");
        return Task::none();
    }
    let Some(steam_root) = app.steam_path.clone() else {
        tracing::warn!("lumacore install requested but no Steam path is resolved");
        app.lumacore.status_text = "Steam path not found.".to_string();
        return Task::none();
    };
    tracing::debug!(
        "lumacore install starting (steam_root={})",
        steam_root.display()
    );
    app.lumacore.installing = true;
    app.lumacore.status_text = "Installing LumaCore…".to_string();

    use iced::futures::StreamExt as _;
    use iced::futures::channel::mpsc;
    // Unbounded on purpose: the finish message must never drop
    // behind a burst of progress lines (a lost finish wedges
    // `installing=true` forever). Progress volume is one line per
    // install phase, so unbounded buffering while the UI drains is
    // not a memory concern.
    let (sender, receiver) = mpsc::unbounded::<Message>();
    let mut receiver = Some(receiver);
    let stream =
        iced::futures::stream::once(iced::futures::future::ready(())).flat_map(move |()| {
            let receiver = receiver.take().expect("spawn stream polled once");
            spawn_install_thread(sender.clone(), steam_root.clone());
            receiver
        });
    Task::stream(stream)
}

fn spawn_install_thread(
    sender: iced::futures::channel::mpsc::UnboundedSender<Message>,
    steam_root: std::path::PathBuf,
) {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                tracing::warn!("lumacore install worker runtime failed to build: {err}");
                if let Err(send_err) = sender.unbounded_send(Message::LcInstallFinished(Err(
                    format!("task runtime: {err}"),
                ))) {
                    // Disconnected: the UI is gone (app closing).
                    tracing::debug!("lumacore install failure notice dropped: {send_err}");
                }
                return;
            }
        };
        runtime.block_on(async move {
            let mut settings = Settings::load(&data_dir());
            settings.set_string(keys::STEAM_PATH, &steam_root.to_string_lossy());
            // The progress callback is sync `Fn` called from many
            // install phases; the sender rides behind a mutex so the
            // closure (Fn + Sync) can report from anywhere. Sends
            // are unbounded: failure means disconnected (UI gone).
            let progress_sender = Arc::new(Mutex::new(sender));
            let progress = {
                let progress_sender = progress_sender.clone();
                move |msg: String| match progress_sender.lock() {
                    Ok(tx) => {
                        if let Err(send_err) = tx.unbounded_send(Message::LcProgress(msg)) {
                            tracing::debug!("lumacore install progress dropped: {send_err}");
                        }
                    }
                    Err(poisoned) => {
                        tracing::debug!("lumacore install progress lock poisoned: {poisoned}");
                    }
                }
            };
            let result = install(&steam_root, &mut settings, LcVariant::Release, &progress).await;
            match progress_sender.lock() {
                Ok(tx) => {
                    if let Err(send_err) = tx.unbounded_send(Message::LcInstallFinished(
                        result.map_err(|e| e.to_string()),
                    )) {
                        tracing::debug!("lumacore install finish notice dropped: {send_err}");
                    }
                }
                Err(poisoned) => {
                    tracing::warn!("lumacore install finish lock poisoned: {poisoned}");
                }
            }
        });
    });
}

/// `lc_progress` (`onLcProgress`): overwrite the status line while
/// the panel is open; a hidden panel drops the update, like the JS.
pub(crate) fn progress(app: &mut App, msg: String) -> Task<Message> {
    if app.panel == Panel::Lumacore {
        app.lumacore.status_text = msg;
    } else {
        tracing::debug!("lumacore install progress dropped (panel hidden): {msg}");
    }
    Task::none()
}

/// `task_finished{auto_lc_setup}` (`onLcTask`): re-enable Install,
/// show the outcome message (or Python's fallbacks), and on success
/// close the panel and force a re-check so the gate refreshes.
pub(crate) fn install_finished(app: &mut App, result: Result<(), String>) -> Task<Message> {
    app.lumacore.installing = false;
    match result {
        Ok(()) => {
            app.lumacore.status_text = "LumaCore installed.".to_string();
            app.panel = Panel::None;
            lc_check_task(app, true)
        }
        Err(message) => {
            tracing::warn!("lumacore install failed: {message}");
            app.lumacore.status_text = if message.is_empty() {
                "Installation failed.".to_string()
            } else {
                message
            };
            Task::none()
        }
    }
}

/// A FAQ question click: close every item, then open the clicked
/// one unless it was already open (the `simple.js` handler).
pub(crate) fn faq_toggled(app: &mut App, index: usize) -> Task<Message> {
    app.lumacore.open_faq = if app.lumacore.open_faq == Some(index) {
        None
    } else {
        Some(index)
    };
    Task::none()
}

/// The startup probe landed (`_warn_provider_key_dead`): one notice
/// toast per definitely-dead provider, named as in Python's dialog.
pub(crate) fn probe_finished(app: &mut App, outcomes: Vec<ProbeOutcome>) -> Task<Message> {
    tracing::debug!(
        "startup probe gate: {} definite verdict(s), {} dead",
        outcomes.len(),
        outcomes.iter().filter(|o| o.dead).count()
    );
    for outcome in outcomes {
        if outcome.dead {
            tracing::warn!(
                "startup probe: {} key rejected; showing notice toast",
                provider_display_name(outcome.provider)
            );
            app.toasts.push(Toast {
                text: format!(
                    "{} key was rejected — open Settings to fix it.",
                    provider_display_name(outcome.provider)
                ),
                shown_at: std::time::Instant::now(),
            });
        }
    }
    Task::none()
}

/// Provider display names as in the bridge's probe job list.
fn provider_display_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Hubcap => "Hubcap",
        ProviderKind::Ryuu => "Ryuu",
        ProviderKind::DepotBox => "DepotBox",
        // The probe never yields Free; the label mirrors simple.js's
        // PROVIDER_LABELS for completeness.
        ProviderKind::Free => "Free Providers",
    }
}

/// The self-update check landed: show the notice when newer.
pub(crate) fn update_notice_checked(app: &mut App, notice: Option<UpdateNotice>) -> Task<Message> {
    if notice.is_some() {
        app.lumacore.update_notice = notice;
    }
    Task::none()
}

/// The notice's Dismiss button (no persistence, per the brief).
pub(crate) fn notice_dismissed(app: &mut App) -> Task<Message> {
    app.lumacore.update_notice = None;
    Task::none()
}

/// Tab order on the gate panel (DOM order): head Back, the three
/// FAQ questions, Install, Cancel.
pub(crate) fn focus_targets(app: &App) -> Vec<FocusTarget> {
    let _ = app;
    vec![
        FocusTarget::PanelClose,
        FocusTarget::LumacoreFaq(0),
        FocusTarget::LumacoreFaq(1),
        FocusTarget::LumacoreFaq(2),
        FocusTarget::LumacoreInstall,
        FocusTarget::LumacoreCancel,
    ]
}

// ── Views ───────────────────────────────────────────────────────────

/// The self-update notice bar above the body: tag line, Open (the
/// release page), Dismiss. No persistence — it returns next launch.
/// The FAQ chevron (`index.html`): down-pointing, rotating 180°
/// when open — two static paths stand in for the CSS rotation.
const CHEVRON_DOWN_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M6 9l6 6 6-6'/></svg>";
const CHEVRON_UP_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M6 15l6-6 6 6'/></svg>";

fn faq_chevron(open: bool) -> Element<'static, Message> {
    static DOWN: std::sync::OnceLock<iced::widget::svg::Handle> = std::sync::OnceLock::new();
    static UP: std::sync::OnceLock<iced::widget::svg::Handle> = std::sync::OnceLock::new();
    if open {
        home::icon(CHEVRON_UP_SVG, &UP, 18.0).into()
    } else {
        home::icon(CHEVRON_DOWN_SVG, &DOWN, 18.0).into()
    }
}

/// `.simple-notice-close`'s × (`index.html`, stroke-width 1.8).
const NOTICE_CLOSE_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.8' stroke-linecap='round' stroke-linejoin='round'><path d='M6 6l12 12M18 6L6 18'/></svg>";

/// The self-update notice (`.simple-notice`): the available-version
/// text with a × close, top-center. The text itself is the open
/// action (the CSS notice has no separate button); the × dismisses.
pub(crate) fn update_notice_view(app: &App) -> Option<Element<'_, Message>> {
    let notice = app.lumacore.update_notice.as_ref()?;
    let p = theme::palette();
    let focused_open = app.focus_target == Some(FocusTarget::UpdateNoticeOpen);
    let focused_dismiss = app.focus_target == Some(FocusTarget::UpdateNoticeDismiss);
    static CLOSE_HANDLE: std::sync::OnceLock<iced::widget::svg::Handle> =
        std::sync::OnceLock::new();
    let width = app
        .window_size
        .map(|size| (size.width - 36.0).clamp(0.0, 520.0))
        .unwrap_or(520.0);
    Some(
        container(
            row![
                button(
                    text(format!("NeoMidra {} is available.", notice.tag))
                        .size(13)
                        .line_height(1.5)
                        .color(p.fg)
                )
                .on_press(Message::OpenUrl(notice.url.clone()))
                .padding(0)
                .width(Length::Fill)
                .style(move |_theme: &iced::Theme, _status: button::Status| {
                    button::Style {
                        background: Some(iced::Background::Color(Color::TRANSPARENT)),
                        border: home::focus_ring(focused_open, iced::Border::default()),
                        shadow: iced::Shadow::default(),
                        text_color: p.fg,
                        ..button::Style::default()
                    }
                }),
                button(home::icon(NOTICE_CLOSE_SVG, &CLOSE_HANDLE, 14.0))
                    .on_press(Message::NoticeDismissed)
                    .width(24.0)
                    .height(24.0)
                    .padding(0)
                    .style(move |_theme: &iced::Theme, _status: button::Status| {
                        button::Style {
                            background: Some(iced::Background::Color(Color::TRANSPARENT)),
                            border: home::focus_ring(
                                focused_dismiss,
                                iced::Border {
                                    color: Color::TRANSPARENT,
                                    width: 1.0,
                                    radius: 8.0.into(),
                                },
                            ),
                            shadow: iced::Shadow::default(),
                            text_color: p.muted,
                            ..button::Style::default()
                        }
                    }),
            ]
            .spacing(14)
            .align_y(Alignment::Center),
        )
        .padding(Padding {
            top: 14.0,
            right: 16.0,
            bottom: 14.0,
            left: 16.0,
        })
        .width(Length::Fixed(width))
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(theme::glass_fill()),
            border: iced::Border {
                color: p.accent,
                width: 1.0,
                radius: 12.0.into(),
            },
            shadow: iced::Shadow::default(),
            ..container::Style::default()
        })
        .into(),
    )
}

pub fn view(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let head = settings_screen::panel_head(
        "Install LumaCore",
        Message::ClosePanel,
        false,
        app.focus_target == Some(FocusTarget::PanelClose),
    );

    let mut faq_items = column![].spacing(0);
    for (index, (question, answer)) in FAQ.iter().enumerate() {
        if index > 0 {
            faq_items = faq_items.push(home::separator());
        }
        let open = app.lumacore.open_faq == Some(index);
        let focused = app.focus_target == Some(FocusTarget::LumacoreFaq(index));
        let mut item = column![
            button(
                row![
                    text(*question)
                        .size(13)
                        .font(home::semibold())
                        .color(p.fg)
                        .width(Length::Fill),
                    faq_chevron(open),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .on_press(Message::LcFaqToggled(index))
            .width(Length::Fill)
            .height(48.0)
            .padding(Padding {
                top: 10.0,
                right: 16.0,
                bottom: 10.0,
                left: 16.0,
            })
            .style(move |_theme: &iced::Theme, status: button::Status| {
                button::Style {
                    background: home::is_hovered(status)
                        .then_some(iced::Background::Color(p.surface_hover)),
                    border: home::focus_ring(focused, iced::Border::default()),
                    shadow: iced::Shadow::default(),
                    text_color: p.fg,
                    ..button::Style::default()
                }
            }),
        ]
        .spacing(0);
        if open {
            item = item.push(
                container(text(*answer).size(13).line_height(1.6).color(p.muted))
                    .width(Length::Fill)
                    .padding(Padding {
                        top: 0.0,
                        right: 16.0,
                        bottom: 14.0,
                        left: 16.0,
                    }),
            );
        }
        faq_items = faq_items.push(item);
    }
    let faq_card = container(faq_items)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0));

    let installing = app.lumacore.installing;
    let install_focused = app.focus_target == Some(FocusTarget::LumacoreInstall);
    let cancel_focused = app.focus_target == Some(FocusTarget::LumacoreCancel);
    let mut install_button = button(
        text(if installing {
            "Installing…"
        } else {
            "Install"
        })
        .size(14)
        .font(home::semibold()),
    )
    .padding(Padding {
        top: 6.0,
        right: 20.0,
        bottom: 6.0,
        left: 20.0,
    })
    .height(44.0)
    .style(
        move |_theme: &iced::Theme, status: button::Status| button::Style {
            background: Some(if installing {
                iced::Background::Color(p.surface_hover)
            } else {
                theme::primary_fill(home::is_hovered(status))
            }),
            border: home::focus_ring(
                install_focused,
                iced::Border {
                    color: if installing {
                        p.border
                    } else {
                        Color::from_rgba(1.0, 1.0, 1.0, 0.18)
                    },
                    width: 1.0,
                    radius: 10.0.into(),
                },
            ),
            shadow: iced::Shadow::default(),
            text_color: if installing { p.muted } else { p.on_accent },
            ..button::Style::default()
        },
    );
    if !installing {
        install_button = install_button.on_press(Message::LcInstallClicked);
    }
    let actions = row![
        install_button,
        home::secondary_button("Cancel", Message::ClosePanel, cancel_focused),
    ]
    .spacing(10)
    .align_y(Alignment::Center);

    let shell = column![
        head,
        // `.simple-provider-message`: 14px, lh 1.6, muted.
        text(INTRO).size(14).line_height(1.6).color(p.muted),
        container(faq_card).padding(Padding {
            top: 20.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        container(
            text(app.lumacore.status_text.clone())
                .size(13)
                .color(p.muted)
        )
        .padding(Padding {
            top: 14.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        container(actions).padding(Padding {
            top: 24.0,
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
            .id("lumacore-scroll")
            .on_scroll(|vp| home::scroll_view_message("lumacore-scroll", vp))
            .direction(home::slim_scrollbars())
            .style(home::slim_scrollbar_style)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_scroll(|delta| home::smooth_wheel_message("lumacore-scroll", delta))
    .into()
}

#[cfg(test)]
mod tests {
    use crate::startup::is_newer_tag;
    use crate::state::{App, Message, Panel};
    use neomidra_core::lumacore::{CheckSource, LcStatus};
    use neomidra_core::settings::Settings;
    use neomidra_providers::ProviderKind;
    use neomidra_providers::probe::ProbeOutcome;
    use std::path::{Path, PathBuf};
    use std::sync::Once;

    static MOCK_KEYRING: Once = Once::new();

    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        });
    }

    fn test_settings(dir: &Path) -> Settings {
        force_mock_keyring();
        Settings::load(dir)
    }

    fn valid_steam_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("steamapps")).unwrap();
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    fn home_app(steam_path: PathBuf) -> App {
        let data_dir = tempfile::tempdir().unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        App::with_settings_for_test(settings, Some(steam_path))
    }

    fn lc_status(installed: Option<&str>) -> LcStatus {
        LcStatus {
            installed: installed.map(str::to_string),
            latest: Some("V38".to_string()),
            update_available: false,
            checked_at: 0.0,
            source: CheckSource::Cache,
        }
    }

    #[test]
    fn gate_hides_search_until_installed() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);

        // Before the first check lands, Python hides both the search
        // field (win32 init) and the setup action (starts hidden).
        assert!(!app.lumacore.search_visible());
        assert!(!app.lumacore.setup_visible());

        // Not installed: setup row replaces the search field
        // (`refreshLumacoreStatus` in simple.js).
        let _task = app.update(Message::LcStatusChecked(lc_status(None)));
        assert!(app.lumacore.setup_visible());
        assert!(!app.lumacore.search_visible());

        // Installed: search field back, setup row gone.
        let _task = app.update(Message::LcStatusChecked(lc_status(Some("V37"))));
        assert!(app.lumacore.search_visible());
        assert!(!app.lumacore.setup_visible());
    }

    #[test]
    fn probe_dead_keys_become_notice_not_dialog() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);

        // One definite rejection (Hubcap) among non-dead verdicts:
        // exactly one notice toast naming the provider, no modal/panel.
        let _task = app.update(Message::ProbeFinished(vec![
            ProbeOutcome {
                provider: ProviderKind::Hubcap,
                dead: true,
            },
            ProbeOutcome {
                provider: ProviderKind::Ryuu,
                dead: false,
            },
        ]));
        assert_eq!(app.toasts.len(), 1);
        assert!(
            app.toasts[0].text.contains("Hubcap"),
            "toast names the dead provider: {}",
            app.toasts[0].text
        );
        assert_eq!(app.panel, Panel::None);

        // All-clear verdicts stay silent.
        let _task = app.update(Message::ProbeFinished(vec![ProbeOutcome {
            provider: ProviderKind::DepotBox,
            dead: false,
        }]));
        assert_eq!(app.toasts.len(), 1);
    }

    #[test]
    fn update_notice_only_when_newer() {
        assert!(is_newer_tag("v9.9.9", "0.1.0"));
        assert!(!is_newer_tag("v0.1.0", "0.1.0"));
        assert!(!is_newer_tag("0.0.9", "0.1.0"));
        assert!(!is_newer_tag("0.1", "0.1.0"));
        assert!(is_newer_tag("1.0", "0.1.0"));
        // Python's _parse_version stops at the first non-numeric part.
        assert!(!is_newer_tag("v1.0.0-beta", "1.0.0"));
        assert!(!is_newer_tag("", "0.1.0"));
    }

    #[test]
    fn faq_keeps_one_item_open() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);

        let _task = app.update(Message::LcFaqToggled(0));
        assert_eq!(app.lumacore.open_faq, Some(0));
        let _task = app.update(Message::LcFaqToggled(2));
        assert_eq!(app.lumacore.open_faq, Some(2));
        // Clicking the open question closes it.
        let _task = app.update(Message::LcFaqToggled(2));
        assert_eq!(app.lumacore.open_faq, None);
    }

    #[test]
    fn install_finished_success_closes_panel_failure_stays() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        app.panel = Panel::Lumacore;
        app.lumacore.installing = true;

        // Failure: panel stays, Install re-enables, status shows why.
        let _task = app.update(Message::LcInstallFinished(Err(
            "Could not reach GitHub releases.".to_string(),
        )));
        assert!(!app.lumacore.installing);
        assert_eq!(app.panel, Panel::Lumacore);
        assert_eq!(app.lumacore.status_text, "Could not reach GitHub releases.");

        // Success: panel closes (the forced re-check task is dropped
        // unexecuted here, like the other spawn tests).
        app.lumacore.installing = true;
        let _task = app.update(Message::LcInstallFinished(Ok(())));
        assert!(!app.lumacore.installing);
        assert_eq!(app.panel, Panel::None);
        assert_eq!(app.lumacore.status_text, "LumaCore installed.");
    }

    #[test]
    fn install_guards_and_hidden_panel_progress() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        app.panel = Panel::Lumacore;
        app.lumacore.installing = true;
        app.lumacore.status_text = "Installing LumaCore…".to_string();

        // A second Install click while one runs is a no-op (and
        // debug-logged per the fix-round logging ruling).
        let _task = app.update(Message::LcInstallClicked);
        assert!(app.lumacore.installing);
        assert_eq!(app.lumacore.status_text, "Installing LumaCore…");

        // Progress while the panel is hidden drops (Python parity):
        // the status line is untouched.
        app.panel = Panel::None;
        let _task = app.update(Message::LcProgress("Extracting DLLs...".to_string()));
        assert_eq!(app.lumacore.status_text, "Installing LumaCore…");
    }

    #[test]
    fn gate_panel_view_renders() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        app.panel = Panel::Lumacore;
        drop(app.view());
        let _task = app.update(Message::LcFaqToggled(1));
        drop(app.view());
    }
}
