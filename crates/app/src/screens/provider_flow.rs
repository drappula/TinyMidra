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

//! Add-game provider cascade: transliteration of the provider-flow
//! section of `simple.js` (`beginProviderFlow`, `runNextProvider`,
//! `showSearching`, `showProviderChoices`, `onProviderTask`,
//! `continueAfterFailure`, `showKeyPrompt`, `showDrmWarning`,
//! `showNotFound`, `showUnavailable`, `showReadyToDownload`, and the
//! `setScreen`/`goBackScreen`/`closeProviderFlow` screen-stack
//! semantics).
//!
//! Deviations from the JS, deliberate:
//! - The JS "switching" label swap (`showSearching(source, true)`)
//!   only rewrites the status text in place — and when the previous
//!   screen is the key prompt there is no status element, so the
//!   swap silently does nothing and the prompt stays up while the
//!   next provider downloads. Here a switching advance moves
//!   straight to `Searching(next)` (the intended visible label),
//!   keeping the back stack and step row untouched like the JS.
//! - Link text inside paragraphs renders as inline rows of text +
//!   link buttons instead of one flowing paragraph (iced has no
//!   clickable inline spans); the words and targets are verbatim.
//! - Choice letter icons (H/R) render as text glyphs in the icon
//!   tile rather than SVG `<text>`; visually equivalent, and the
//!   colour tracks the row state. Disabled choices dim their text
//!   instead of the CSS strikethrough + opacity (iced text has no
//!   decoration).
//! - `showNotFound` has no caller in current `simple.js` (the
//!   failure path auto-advances); the screen, copy, and Try/Cancel
//!   wiring are transliterated anyway so the state machine stays
//!   complete.
//! - The hubcap dead-key reload (`loadProviderSettings` in
//!   `onProviderTask`) re-reads `Settings` from the app settings
//!   file at failure time and adopts the fresh instance: the
//!   startup probe writes its dead flag through its own instance,
//!   so the app's live copy can be stale (fix round 1). The flag
//!   itself is written by the startup key probe, exactly as in
//!   Python (the download bridge never writes it).

use crate::cover;
use crate::screens::home::{self, SHELL_WIDTH};
use crate::state::{App, FocusTarget, Message, Panel, Screen};
use crate::theme;
use iced::futures::StreamExt;
use iced::widget::{Space, button, column, container, mouse_area, row, svg, text, text_input};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_core::library::installed_games_for;
use neomidra_core::settings::{Settings, data_dir, keys};
use neomidra_core::steam_path;
use neomidra_providers::add_game::{AddGameCtx, add_game};
use neomidra_providers::datasets::Metadata;
use neomidra_providers::hubcap::HubcapClient;
use neomidra_providers::install::InstallStep;
use neomidra_providers::ryuu::RyuuClient;
use neomidra_providers::steam_search::SearchResult;
use neomidra_providers::{Availability, ProviderError, ProviderKind};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Discord invite linked from the DRM warning (Python's
/// `simple-discord` target).
const DISCORD_URL: &str = "https://discord.gg/steamidra";

/// The freelua choice icon (`simple.js` `icons.freelua`): a download
/// arrow, stroked danger because the `free` choice class is always
/// in the danger tint group. Letter icons are text glyphs (see the
/// module docs).
const DOWNLOAD_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#ff4d4f' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M12 3v12m0 0l-4-4m4 4l4-4M5 19h14'/></svg>";

/// `--simple-on-accent` (`#1b1608`): text on the accent fill. The
/// palette has no on-accent token.
fn on_accent() -> Color {
    Color::from_rgb8(0x1b, 0x16, 0x08)
}

/// `--simple-success` (`#5fd08a`): the available badge/row tint. The
/// palette has no success token (the iced theme maps accent-light
/// there, but choices style from the CSS tokens directly).
pub(crate) fn success_color() -> Color {
    Color::from_rgb8(0x5f, 0xd0, 0x8a)
}

fn success_soft() -> Color {
    Color::from_rgba(95.0 / 255.0, 208.0 / 255.0, 138.0 / 255.0, 0.12)
}

fn danger_soft() -> Color {
    let p = theme::palette();
    Color::from_rgba(p.danger.r, p.danger.g, p.danger.b, 0.12)
}

/// One page of the provider flow, mirroring the `simple.js` render
/// functions. `RemoveGame` completes the brief's enum; the
/// remove-from-search pages themselves live in `home.rs` (Task 22).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderScreen {
    DrmWarning,
    Searching(ProviderKind),
    KeyPrompt(ProviderKind),
    ProviderChoices,
    NotFound(ProviderKind),
    Unavailable,
    ReadyToDownload,
    RemoveGame,
}

/// The cascade state (`_provider` in `simple.js`). `step` is the
/// visible install step: 1 Download manifests, 2 Register on Steam,
/// 3 Download, 4 once Steam has been opened (`setStep(4)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderFlowState {
    pub app_id: String,
    pub name: String,
    pub drm: bool,
    pub chain: Vec<ProviderKind>,
    pub index: usize,
    pub attempted: HashSet<ProviderKind>,
    pub step: u8,
    pub ryuu_status: Availability,
    pub hubcap_status: Availability,
    pub back_stack: Vec<ProviderScreen>,
    /// The currently rendered page (`_currentRender`).
    pub screen: ProviderScreen,
    /// False until the first page lands, so the first `setScreen`
    /// pushes nothing (JS `_currentRender` starts null).
    pub screen_set: bool,
    /// The key prompt's input contents; cleared whenever a page
    /// (re-)renders, like the fresh `<input>` in the JS markup.
    pub key_draft: String,
    /// Open Steam was clicked on the ready screen.
    pub steam_opened: bool,
    pub ryuu_check_sent: bool,
    pub hubcap_check_sent: bool,
    /// Set by `advanceProvider`/`continueAfterFailure` so the next
    /// `runNextProvider` swaps the label in place instead of pushing
    /// a new screen (`_switchingProvider`).
    pub switching: bool,
}

/// `PROVIDER_LABELS` in `simple.js`.
pub fn provider_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Free => "Free Providers",
        ProviderKind::Hubcap => "Hubcap",
        ProviderKind::Ryuu => "Ryuu",
        ProviderKind::DepotBox => "DepotBox",
    }
}

/// `PROVIDER_DISCORD` in `simple.js` (Steamidra invite as fallback).
fn discord_url(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Hubcap => "https://discord.gg/hubcapsmanifest",
        ProviderKind::Ryuu => "https://discord.gg/manifests",
        _ => DISCORD_URL,
    }
}

fn secret_present(value: Option<String>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty())
}

fn has_hubcap_key(settings: &Settings) -> bool {
    secret_present(settings.get_secret(keys::MORRENUS_KEY))
}

fn has_ryuu_key(settings: &Settings) -> bool {
    secret_present(settings.ryuu_key())
}

fn has_depotbox_key(settings: &Settings) -> bool {
    secret_present(settings.get_secret(keys::DEPOTBOX_KEY))
}

fn has_key(settings: &Settings, kind: ProviderKind) -> bool {
    match kind {
        ProviderKind::Hubcap => has_hubcap_key(settings),
        ProviderKind::Ryuu => has_ryuu_key(settings),
        ProviderKind::DepotBox => has_depotbox_key(settings),
        ProviderKind::Free => true,
    }
}

/// Rank the choices exactly like `showProviderChoices`: initial
/// order [Ryuu, Hubcap, Free]; freelua ranks 3, a missing or
/// attempted provider ranks 2, current/outdated ranks 0, anything
/// else 1; ascending rank, ties keep the initial index.
pub fn rank_choices(
    attempted: &HashSet<ProviderKind>,
    ryuu: Availability,
    hubcap: Availability,
) -> Vec<ProviderKind> {
    fn rank(source: ProviderKind, status: Availability, attempted: &HashSet<ProviderKind>) -> u8 {
        if source == ProviderKind::Free {
            3
        } else if status == Availability::Missing || attempted.contains(&source) {
            2
        } else if matches!(status, Availability::Current | Availability::Outdated) {
            0
        } else {
            1
        }
    }
    let specs = [
        (ProviderKind::Ryuu, ryuu),
        (ProviderKind::Hubcap, hubcap),
        (ProviderKind::Free, Availability::Unknown),
    ];
    let mut ranked: Vec<(u8, usize, ProviderKind)> = specs
        .iter()
        .enumerate()
        .map(|(i, (kind, status))| (rank(*kind, *status, attempted), i, *kind))
        .collect();
    ranked.sort_by_key(|(rank, index, _)| (*rank, *index));
    ranked.into_iter().map(|(_, _, kind)| kind).collect()
}

fn default_chain() -> Vec<ProviderKind> {
    vec![ProviderKind::Free, ProviderKind::Hubcap, ProviderKind::Ryuu]
}

/// The initial chain/index from `beginProviderFlow`: keyed-and-alive
/// Hubcap starts at 1, else Ryuu at 2, else a live DepotBox key
/// swaps in the DepotBox-first chain; otherwise Free first.
fn initial_chain(settings: &Settings) -> (Vec<ProviderKind>, usize) {
    let hub = has_hubcap_key(settings) && !settings.is_key_dead(keys::HUBCAP_KEY_DEAD);
    let ryu = has_ryuu_key(settings) && !settings.is_key_dead(keys::RYUU_KEY_DEAD);
    let depot = has_depotbox_key(settings) && !settings.is_key_dead(keys::DEPOTBOX_KEY_DEAD);
    if hub {
        (default_chain(), 1)
    } else if ryu {
        (default_chain(), 2)
    } else if depot {
        (vec![ProviderKind::DepotBox, ProviderKind::Ryuu], 0)
    } else {
        (default_chain(), 0)
    }
}

fn reset_focus(app: &mut App) {
    app.focus_target = None;
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    app.guide_key_focused = false;
}

/// Bump the flow generation token: any spawn stream captured under
/// the previous value drops its messages from now on.
fn bump_generation(app: &App) {
    app.provider_generation.fetch_add(1, Ordering::SeqCst);
}

/// `setScreen`: push the current renderer, then show the next one.
/// A not-found page with no next provider in the chain lands on
/// Unavailable instead (`showNotFound`'s entry check,
/// `simple.js:722-723`).
fn set_screen(app: &mut App, next: ProviderScreen) {
    let next = match next {
        screen @ ProviderScreen::NotFound(_) => {
            let has_next = app
                .provider
                .as_ref()
                .is_some_and(|flow| flow.index + 1 < flow.chain.len());
            if has_next {
                screen
            } else {
                ProviderScreen::Unavailable
            }
        }
        other => other,
    };
    if let Some(flow) = &mut app.provider {
        if flow.screen_set {
            flow.back_stack.push(flow.screen);
        }
        flow.screen = next;
        flow.screen_set = true;
        flow.key_draft.clear();
    }
    reset_focus(app);
}

/// `beginProviderFlow` (settings are the app's live ones here).
pub(crate) fn started(app: &mut App, result: SearchResult) -> Task<Message> {
    bump_generation(app);
    app.home.pending_search_result = None;
    app.home.clicked_app_id = None;
    app.home.remove = None;
    app.panel = Panel::None;
    reset_focus(app);
    let (chain, index) = initial_chain(&app.settings);
    let first = chain.get(index).copied().unwrap_or(ProviderKind::Free);
    tracing::debug!(
        "provider-flow: started for app {} ({}) drm={} first={first:?}",
        result.app_id,
        result.name,
        result.drm
    );
    app.provider = Some(ProviderFlowState {
        app_id: result.app_id.clone(),
        name: result.name.clone(),
        drm: result.drm,
        chain,
        index,
        attempted: HashSet::new(),
        step: 1,
        ryuu_status: Availability::Unknown,
        hubcap_status: Availability::Unknown,
        back_stack: Vec::new(),
        screen: ProviderScreen::Searching(first),
        screen_set: false,
        key_draft: String::new(),
        steam_opened: false,
        ryuu_check_sent: false,
        hubcap_check_sent: false,
        switching: false,
    });
    app.screen = Screen::ProviderFlow;
    if result.drm {
        if let Some(flow) = &mut app.provider {
            flow.screen = ProviderScreen::DrmWarning;
            flow.screen_set = true;
        }
        Task::none()
    } else {
        run_next(app)
    }
}

/// `runNextProvider`: walk to the current chain provider, prompting
/// for a key when Hubcap/Ryuu is keyless, otherwise show Searching
/// and spawn the download.
pub(crate) fn run_next(app: &mut App) -> Task<Message> {
    let (switching, mut index, chain, attempted) = match &app.provider {
        Some(f) => (f.switching, f.index, f.chain.clone(), f.attempted.clone()),
        None => {
            tracing::debug!("provider-flow: run_next with no active flow; ignoring");
            return Task::none();
        }
    };
    if let Some(flow) = &mut app.provider {
        flow.switching = false;
    }
    if index >= chain.len() {
        tracing::debug!(
            "provider-flow: chain exhausted (index {index} of {}); showing Unavailable",
            chain.len()
        );
        set_screen(app, ProviderScreen::Unavailable);
        return Task::none();
    }
    let mut source = chain[index];
    if attempted.contains(&source) {
        // Wrap to the next unattempted provider in the chain.
        let mut found = None;
        for i in 1..chain.len() {
            let candidate = chain[(index + i) % chain.len()];
            if !attempted.contains(&candidate) {
                found = Some(candidate);
                break;
            }
        }
        match found {
            Some(candidate) => {
                source = candidate;
                index = chain.iter().position(|k| *k == candidate).unwrap_or(index);
                if let Some(flow) = &mut app.provider {
                    flow.index = index;
                }
            }
            None => {
                tracing::debug!(
                    "provider-flow: no unattempted provider left in chain; showing Unavailable"
                );
                set_screen(app, ProviderScreen::Unavailable);
                return Task::none();
            }
        }
    }
    if (source == ProviderKind::Hubcap && !has_hubcap_key(&app.settings))
        || (source == ProviderKind::Ryuu && !has_ryuu_key(&app.settings))
    {
        set_screen(app, ProviderScreen::KeyPrompt(source));
        return Task::none();
    }
    if switching {
        // Label-only swap: no stack push, step row untouched.
        if let Some(flow) = &mut app.provider {
            flow.screen = ProviderScreen::Searching(source);
            flow.key_draft.clear();
        }
    } else {
        set_screen(app, ProviderScreen::Searching(source));
        if let Some(flow) = &mut app.provider {
            flow.step = 1;
        }
    }
    spawn_add_game_task(app, source)
}

/// `advanceProvider`: step to the next chain entry and run it.
pub(crate) fn advance_provider(app: &mut App) -> Task<Message> {
    if app.provider.is_none() {
        return Task::none();
    }
    if let Some(flow) = &mut app.provider {
        flow.index = flow.index.saturating_add(1);
        flow.switching = true;
    }
    run_next(app)
}

/// The DRM warning's Continue: `runNextProvider` without advancing.
pub(crate) fn provider_continue(app: &mut App) -> Task<Message> {
    run_next(app)
}

/// A provider choice row selected (`showProviderChoices` select):
/// rebuild the chain around the pick (missing providers excluded)
/// and run from it.
pub(crate) fn provider_chosen(app: &mut App, kind: ProviderKind) -> Task<Message> {
    let (attempted, ryuu_status, hubcap_status) = match &app.provider {
        Some(f) => (f.attempted.clone(), f.ryuu_status, f.hubcap_status),
        None => return Task::none(),
    };
    if attempted.contains(&kind) {
        tracing::debug!("provider-flow: choice {kind:?} already attempted; ignoring");
        return Task::none();
    }
    if kind == ProviderKind::Ryuu && ryuu_status == Availability::Missing {
        tracing::debug!("provider-flow: choice Ryuu unavailable (missing); ignoring");
        return Task::none();
    }
    if kind == ProviderKind::Hubcap && hubcap_status == Availability::Missing {
        tracing::debug!("provider-flow: choice Hubcap unavailable (missing); ignoring");
        return Task::none();
    }
    let mut chain = vec![ProviderKind::Free];
    if hubcap_status != Availability::Missing {
        chain.push(ProviderKind::Hubcap);
    }
    if ryuu_status != Availability::Missing {
        chain.push(ProviderKind::Ryuu);
    }
    let Some(index) = chain.iter().position(|k| *k == kind) else {
        tracing::debug!("provider-flow: choice {kind:?} not in rebuilt chain; ignoring");
        return Task::none();
    };
    if let Some(flow) = &mut app.provider {
        flow.chain = chain;
        flow.index = index;
        flow.switching = false;
    }
    run_next(app)
}

/// `continueAfterFailure`: next keyed-and-unattempted Hubcap/Ryuu,
/// else Free if unattempted and the failure was not Free's, else
/// the choices screen.
fn continue_after_failure(app: &mut App, source: ProviderKind) -> Task<Message> {
    let attempted = match &app.provider {
        Some(f) => f.attempted.clone(),
        None => return Task::none(),
    };
    let mut next = None;
    for candidate in [ProviderKind::Hubcap, ProviderKind::Ryuu] {
        if !attempted.contains(&candidate) && has_key(&app.settings, candidate) {
            next = Some(candidate);
            break;
        }
    }
    if let Some(next) = next {
        if let Some(flow) = &mut app.provider {
            flow.chain = default_chain();
            flow.index = flow.chain.iter().position(|k| *k == next).unwrap_or(0);
            flow.switching = true;
        }
        return run_next(app);
    }
    if !attempted.contains(&ProviderKind::Free) && source != ProviderKind::Free {
        if let Some(flow) = &mut app.provider {
            flow.chain = default_chain();
            flow.index = 0;
            flow.switching = true;
        }
        return run_next(app);
    }
    enter_choices(app)
}

/// `showProviderChoices` entry: render the choices and kick the
/// one-shot availability checks (`simple_check_ryuu` always unless
/// Ryuu was attempted; `simple_check_hubcap` only with a saved key).
fn enter_choices(app: &mut App) -> Task<Message> {
    set_screen(app, ProviderScreen::ProviderChoices);
    kick_availability(app)
}

/// The one-shot availability kicks of `showProviderChoices`
/// (`simple.js:583-590`), sent-guarded so re-renders (a choices
/// round-trip through Back, `goBackScreen`) only fire checks that
/// have not been sent yet.
fn kick_availability(app: &mut App) -> Task<Message> {
    let (app_id, ryuu_needed, hubcap_needed, hubcap_key) = match &app.provider {
        Some(f) => (
            f.app_id.clone(),
            !f.ryuu_check_sent && !f.attempted.contains(&ProviderKind::Ryuu),
            !f.hubcap_check_sent && has_hubcap_key(&app.settings),
            app.settings
                .get_secret(keys::MORRENUS_KEY)
                .map(|k| k.trim().to_string())
                .filter(|k| !k.is_empty()),
        ),
        None => return Task::none(),
    };
    if let Some(flow) = &mut app.provider {
        if ryuu_needed {
            flow.ryuu_check_sent = true;
        }
        if hubcap_needed {
            flow.hubcap_check_sent = true;
        }
    }
    let mut tasks = Vec::new();
    if ryuu_needed {
        tasks.push(availability_task(
            ProviderKind::Ryuu,
            app_id.clone(),
            String::new(),
        ));
    }
    if hubcap_needed {
        tasks.push(availability_task(
            ProviderKind::Hubcap,
            app_id,
            hubcap_key.unwrap_or_default(),
        ));
    }
    Task::batch(tasks)
}

fn availability_task(kind: ProviderKind, app_id: String, key: String) -> Task<Message> {
    let http = cover::shared_client();
    Task::perform(
        async move {
            let status = match kind {
                ProviderKind::Ryuu => RyuuClient { http: &http }.availability("", &app_id).await,
                ProviderKind::Hubcap => {
                    HubcapClient { http: &http }
                        .availability(&key, &app_id)
                        .await
                }
                _ => Availability::Unknown,
            };
            (kind, app_id, status)
        },
        |(kind, app_id, status)| Message::AvailabilityReady(kind, app_id, status),
    )
}

/// `onProviderTask`: success lands on the terminal ready screen;
/// failure marks the attempt (and a source-empty Hubcap/Ryuu as
/// missing), runs the Hubcap dead-key reload branch, then
/// `continueAfterFailure`.
pub(crate) fn add_game_finished(
    app: &mut App,
    kind: ProviderKind,
    result: Result<(), ProviderError>,
) -> Task<Message> {
    let (app_id, matches_current) = match &app.provider {
        Some(f) => (
            f.app_id.clone(),
            f.chain.get(f.index) == Some(&kind) || f.screen == ProviderScreen::Searching(kind),
        ),
        None => {
            tracing::debug!("provider-flow: completion for {kind:?} dropped (no active flow)");
            return Task::none();
        }
    };
    if !matches_current {
        tracing::debug!(
            "provider-flow: completion for {kind:?} app {app_id} dropped (flow moved on)"
        );
        return Task::none();
    }
    match result {
        Ok(()) => {
            // `refreshInstalledGames([appId])`, then the ready
            // screen; the stack is cleared so Back leaves the flow.
            let refresh = installed_refresh_task(app, &app_id);
            set_screen(app, ProviderScreen::ReadyToDownload);
            if let Some(flow) = &mut app.provider {
                flow.back_stack.clear();
                flow.step = 3;
            }
            refresh
        }
        Err(err) => {
            let source_empty = matches!(err, ProviderError::SourceEmpty);
            if let Some(flow) = &mut app.provider {
                flow.attempted.insert(kind);
                if source_empty {
                    match kind {
                        ProviderKind::Ryuu => flow.ryuu_status = Availability::Missing,
                        ProviderKind::Hubcap => flow.hubcap_status = Availability::Missing,
                        _ => {}
                    }
                }
            }
            if kind == ProviderKind::Hubcap {
                // `loadProviderSettings` reload: the startup probe
                // persists the dead flag through its own Settings
                // instance, so the live copy here can be stale.
                // Adopt a fresh instance from the settings file
                // before the dead check, like the JS callback does.
                if let Some(dir) = app.settings.file_path().parent() {
                    app.settings = Settings::load(dir);
                }
            }
            if kind == ProviderKind::Hubcap && app.settings.is_key_dead(keys::HUBCAP_KEY_DEAD) {
                // `simple_remove_provider_key('hubcap')` + re-prompt.
                app.settings.clear(keys::MORRENUS_KEY);
                app.settings.clear(keys::HUBCAP_KEY_DEAD);
                if let Err(err) = app.settings.save() {
                    tracing::warn!("failed to save settings after clearing dead Hubcap key: {err}");
                }
                if let Some(flow) = &mut app.provider {
                    flow.attempted.remove(&ProviderKind::Hubcap);
                    flow.chain = default_chain();
                    flow.index = 1;
                }
                set_screen(app, ProviderScreen::KeyPrompt(ProviderKind::Hubcap));
                return Task::none();
            }
            continue_after_failure(app, kind)
        }
    }
}

fn installed_refresh_task(app: &App, app_id: &str) -> Task<Message> {
    let Some(root) = app.steam_path.clone() else {
        return Task::none();
    };
    let id = app_id.to_string();
    Task::perform(
        async move {
            let paths = steam_path::libraries(&root);
            installed_games_for(&paths, &[id])
        },
        Message::InstalledLoaded,
    )
}

/// `onRyuuAvailability` / `onHubcapAvailability`: verdicts for this
/// flow's game update the choice badges in place (state-driven
/// re-render); anything else is dropped.
pub(crate) fn availability_ready(
    app: &mut App,
    kind: ProviderKind,
    app_id: String,
    availability: Availability,
) -> Task<Message> {
    if let Some(flow) = &mut app.provider {
        if flow.app_id != app_id {
            tracing::debug!(
                "provider-flow: {kind:?} availability for app {app_id} dropped (flow is for app {})",
                flow.app_id
            );
            return Task::none();
        }
        match kind {
            ProviderKind::Ryuu => flow.ryuu_status = availability,
            ProviderKind::Hubcap => flow.hubcap_status = availability,
            _ => {}
        }
    }
    Task::none()
}

/// `onDownloadProgress` with typed steps instead of the JS regex:
/// Lua/Manifests → step 1, Registering → step 2 (the ready screen
/// shows step 3). Progress only lands on the searching screen,
/// like the JS step-row lookups.
pub(crate) fn install_progress(app: &mut App, step: InstallStep) -> Task<Message> {
    if let Some(flow) = &mut app.provider
        && matches!(flow.screen, ProviderScreen::Searching(_))
    {
        flow.step = match step {
            InstallStep::Lua | InstallStep::Manifests => 1,
            InstallStep::Registering => 2,
        };
    }
    Task::none()
}

pub(crate) fn key_input_changed(app: &mut App, value: String) -> Task<Message> {
    if let Some(flow) = &mut app.provider {
        flow.key_draft = value;
    }
    Task::none()
}

/// The key prompt input's widget id (shared by the view and the
/// focus operations in `home.rs`).
pub(crate) fn key_input_id() -> iced::widget::Id {
    iced::widget::Id::new("simple-provider-key")
}

/// `showKeyPrompt`'s Save & search: persist the key (clearing the
/// dead/disabled flags, as the bridge saves do), then run the
/// current provider. An empty value just refocuses the input.
pub(crate) fn key_saved(app: &mut App, value: String) -> Task<Message> {
    let kind = match app.provider.as_ref().map(|f| f.screen) {
        Some(ProviderScreen::KeyPrompt(kind)) => kind,
        _ => return Task::none(),
    };
    let value = value.trim().to_string();
    if value.is_empty() {
        app.provider_key_focused = true;
        return iced::advanced::widget::operate(
            iced::advanced::widget::operation::focusable::focus::<()>(key_input_id()),
        )
        .map(|_| Message::FocusOperationDone);
    }
    match kind {
        ProviderKind::Hubcap => {
            app.settings.set_secret(keys::MORRENUS_KEY, &value);
            app.settings.clear(keys::HUBCAP_KEY_DEAD);
            app.settings.clear(keys::HUBCAP_DISABLED);
        }
        ProviderKind::Ryuu => {
            app.settings.set_secret(keys::RYUU_API_KEY, &value);
            app.settings.clear(keys::RYUU_KEY);
            app.settings.clear(keys::RYUU_KEY_DEAD);
        }
        _ => {}
    }
    if let Err(err) = app.settings.save() {
        tracing::warn!("failed to save provider key: {err}");
    }
    run_next(app)
}

/// `goBackScreen`: pop to the previous page (re-rendered fresh,
/// like the JS renderer closures), or close the flow when the
/// stack is empty. Popped-to Searching pages restart their step
/// row at 1 (the fresh `stepsMarkup(1)` render) but never restart
/// the download.
pub(crate) fn provider_back(app: &mut App) -> Task<Message> {
    let popped = app.provider.as_mut().and_then(|flow| flow.back_stack.pop());
    match popped {
        Some(screen) => {
            if let Some(flow) = &mut app.provider {
                flow.screen = screen;
                flow.key_draft.clear();
                if matches!(screen, ProviderScreen::Searching(_)) {
                    flow.step = 1;
                }
            }
            reset_focus(app);
            // Re-rendering the choices re-kicks any unsent
            // availability checks (`showProviderChoices` entry,
            // reached via `goBackScreen` in the JS).
            if screen == ProviderScreen::ProviderChoices {
                kick_availability(app)
            } else {
                Task::none()
            }
        }
        None => close_flow(app),
    }
}

/// `closeProviderFlow`: drop the cascade and return Home. The
/// generation bump orphans any still-running spawn stream from
/// this flow, so its late completion cannot land on a later flow.
pub(crate) fn close_flow(app: &mut App) -> Task<Message> {
    bump_generation(app);
    app.provider = None;
    app.home.pending_search_result = None;
    app.home.clicked_app_id = None;
    reset_focus(app);
    app.screen = Screen::Home;
    Task::none()
}

/// The ready screen's Open Steam button (`open_steam_install`):
/// open `steam://install/{app_id}` and stay, with the follow-up
/// copy state (`setStep(4)` + relabelled button in the JS).
pub(crate) fn open_steam_install(app: &mut App) -> Task<Message> {
    let (app_id, ready) = match &app.provider {
        Some(f) => (
            f.app_id.clone(),
            f.screen == ProviderScreen::ReadyToDownload,
        ),
        None => return Task::none(),
    };
    if !ready {
        return Task::none();
    }
    let opener = app.url_opener.clone();
    opener(&format!("steam://install/{app_id}"));
    if let Some(flow) = &mut app.provider {
        flow.steam_opened = true;
        flow.step = 4;
    }
    Task::none()
}

/// Spawn the `add_game` run that feeds `InstallProgress` then
/// `AddGameFinished` messages back. The worker thread spawns lazily
/// on the stream's first poll, so dropping the returned task (as
/// the state-machine tests do) never touches the network. The
/// thread loads settings fresh from the data dir — the keys the
/// key prompt just saved are on disk by then — mirroring the
/// bridge reading settings per download.
fn spawn_add_game_task(app: &App, kind: ProviderKind) -> Task<Message> {
    let Some(steam_path) = app.steam_path.clone() else {
        tracing::debug!("provider-flow: {kind:?} spawn aborted: no Steam path resolved");
        return Task::perform(
            async move {
                (
                    kind,
                    Err(ProviderError::Transport(
                        "no Steam path resolved".to_string(),
                    )),
                )
            },
            |(kind, result)| Message::AddGameFinished(kind, result),
        );
    };
    let Some(app_id) = app.provider.as_ref().map(|f| f.app_id.clone()) else {
        tracing::debug!("provider-flow: {kind:?} spawn aborted: no active flow");
        return Task::none();
    };
    let metadata = app.metadata.clone();
    use iced::futures::channel::mpsc;
    let (sender, receiver) = mpsc::channel::<Message>(16);
    let mut receiver = Some(receiver);
    let stream =
        iced::futures::stream::once(iced::futures::future::ready(())).flat_map(move |()| {
            let receiver = receiver.take().expect("spawn stream polled once");
            spawn_add_game_thread(
                sender.clone(),
                steam_path.clone(),
                app_id.clone(),
                kind,
                metadata.clone(),
            );
            receiver
        });
    // Capture the flow generation at spawn: if the flow is closed
    // and a new one started (same provider kind included) before
    // the worker finishes, its late progress/completion is stale
    // and dropped here instead of landing on the new flow.
    let generation = app.provider_generation.clone();
    let captured = generation.load(Ordering::SeqCst);
    Task::stream(generation_guard(stream, generation, captured))
}

/// Drop every item produced under a superseded flow generation.
/// The token bumps on flow start and on close, so completions
/// from a closed flow can never be forwarded into `App::update`
/// (where the generation is no longer visible — the messages
/// carry no app id by design).
pub(crate) fn generation_guard(
    stream: impl iced::futures::Stream<Item = Message> + Send + 'static,
    generation: Arc<AtomicU64>,
    captured: u64,
) -> impl iced::futures::Stream<Item = Message> + Send + 'static {
    let mut stream = Box::pin(stream);
    iced::futures::stream::poll_fn(move |cx| {
        loop {
            match stream.as_mut().poll_next(cx) {
                std::task::Poll::Ready(Some(message)) => {
                    let current = generation.load(Ordering::SeqCst);
                    if current == captured {
                        return std::task::Poll::Ready(Some(message));
                    }
                    // Stale: drop and poll again for the next item. Only
                    // the generation pair is logged — message payloads
                    // can carry keystrokes and must never reach the log.
                    tracing::debug!(
                        "generation guard: dropping stale message (captured={captured}, current={current})"
                    );
                }
                other => return other,
            }
        }
    })
}

fn spawn_add_game_thread(
    sender: iced::futures::channel::mpsc::Sender<Message>,
    steam_path: PathBuf,
    app_id: String,
    kind: ProviderKind,
    metadata: Arc<Metadata>,
) {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let mut tx = sender;
                if let Err(send_err) = tx.try_send(Message::AddGameFinished(
                    kind,
                    Err(ProviderError::Transport(format!("task runtime: {err}"))),
                )) {
                    tracing::debug!(
                        "provider-flow: runtime-failure notice for {kind:?} dropped: {send_err}"
                    );
                }
                return;
            }
        };
        runtime.block_on(async move {
            let settings = Settings::load(&data_dir());
            let http = cover::shared_client();
            let staging_dir = neomidra_core::preserver::staging_dir(&data_dir());
            let ctx = AddGameCtx {
                steam_path: &steam_path,
                settings: &settings,
                staging_dir: &staging_dir,
            };
            let progress_sender = sender.clone();
            let progress = move |step: InstallStep| {
                let mut tx = progress_sender.clone();
                if let Err(send_err) = tx.try_send(Message::InstallProgress(step)) {
                    tracing::debug!("provider-flow: install progress dropped: {send_err}");
                }
            };
            let result = add_game(&ctx, &http, &metadata, &app_id, kind, &progress).await;
            let mut tx = sender;
            if let Err(send_err) = tx.try_send(Message::AddGameFinished(kind, result)) {
                tracing::debug!(
                    "provider-flow: completion notice for {kind:?} dropped: {send_err}"
                );
            }
        });
    });
}

fn choice_get_key(settings: &Settings, kind: ProviderKind) -> bool {
    match kind {
        ProviderKind::Hubcap => !has_hubcap_key(settings),
        ProviderKind::Ryuu => !has_ryuu_key(settings),
        _ => false,
    }
}

/// Tab order for the flow screens (DOM order): Back first, then the
/// page controls, then the action row.
pub(crate) fn focus_targets(app: &App) -> Vec<FocusTarget> {
    let Some(flow) = &app.provider else {
        return Vec::new();
    };
    let mut targets = vec![FocusTarget::ProviderBack];
    match flow.screen {
        ProviderScreen::DrmWarning => {
            targets.push(FocusTarget::DrmContinue);
            targets.push(FocusTarget::ProviderCancel);
        }
        ProviderScreen::Searching(_) | ProviderScreen::RemoveGame => {}
        ProviderScreen::KeyPrompt(_) => {
            targets.push(FocusTarget::ProviderKeyInput);
            targets.push(FocusTarget::ProviderKeySave);
            targets.push(FocusTarget::ProviderKeySkip);
            targets.push(FocusTarget::ProviderCancel);
        }
        ProviderScreen::ProviderChoices => {
            for kind in rank_choices(&flow.attempted, flow.ryuu_status, flow.hubcap_status) {
                // Disabled (aria-disabled) rows stay in the tab
                // order in the JS (`tabindex=0`); activation is
                // inert via `provider_chosen`'s guards.
                targets.push(FocusTarget::ProviderChoice(kind));
                if choice_get_key(&app.settings, kind) {
                    targets.push(FocusTarget::ProviderGetKey(kind));
                }
            }
            targets.push(FocusTarget::ProviderCancel);
        }
        ProviderScreen::NotFound(_) => {
            targets.push(FocusTarget::NotFoundTry);
            targets.push(FocusTarget::ProviderCancel);
        }
        ProviderScreen::Unavailable => {
            targets.push(FocusTarget::ProviderCancel);
        }
        ProviderScreen::ReadyToDownload => {
            targets.push(FocusTarget::ReadyOpenSteam);
            targets.push(FocusTarget::ProviderCancel);
        }
    }
    targets
}

// ── Views ───────────────────────────────────────────────────────────

pub fn view(app: &App) -> Element<'_, Message> {
    let Some(flow) = &app.provider else {
        return container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .into();
    };
    let (title, body): (String, Element<'_, Message>) = match flow.screen {
        ProviderScreen::DrmWarning => ("DRM detected".to_string(), drm_body(app, flow)),
        ProviderScreen::Searching(kind) => ("Adding game".to_string(), searching_body(flow, kind)),
        ProviderScreen::KeyPrompt(kind) => (
            format!("{} key", provider_label(kind)),
            key_prompt_body(app, flow, kind),
        ),
        ProviderScreen::ProviderChoices => {
            ("Choose a provider".to_string(), choices_body(app, flow))
        }
        ProviderScreen::NotFound(kind) => {
            ("Not found".to_string(), not_found_body(app, flow, kind))
        }
        ProviderScreen::Unavailable => ("Not available".to_string(), unavailable_body(app)),
        ProviderScreen::ReadyToDownload => ("Ready to download".to_string(), ready_body(app, flow)),
        ProviderScreen::RemoveGame => {
            // Unreachable: remove pages render from `home.rs`.
            ("Remove game".to_string(), container(Space::new()).into())
        }
    };
    let shell = column![head(app, &title), body]
        .spacing(0)
        .width(SHELL_WIDTH)
        .align_x(Alignment::Start);
    container(shell)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: 140.0,
            right: 24.0,
            bottom: 88.0,
            left: 24.0,
        })
        .into()
}

/// `providerHead(title)`: Back button + title.
fn head(app: &App, title: &str) -> Element<'static, Message> {
    let p = theme::palette();
    let back_focused = app.focus_target == Some(FocusTarget::ProviderBack);
    let back = button(
        row![home::back_icon(14.0), text("Back").size(13)]
            .spacing(6)
            .align_y(Alignment::Center),
    )
    .on_press(Message::ProviderBack)
    .padding(Padding {
        top: 8.0,
        right: 10.0,
        bottom: 8.0,
        left: 10.0,
    })
    .style(move |_theme: &iced::Theme, status: button::Status| {
        let hovered = home::is_hovered(status);
        button::Style {
            background: Some(iced::Background::Color(p.surface)),
            border: home::focus_ring(
                back_focused,
                iced::Border {
                    color: if hovered {
                        Color::from_rgba(1.0, 1.0, 1.0, 0.18)
                    } else {
                        p.border
                    },
                    width: 1.0,
                    radius: 8.0.into(),
                },
            ),
            shadow: iced::Shadow::default(),
            text_color: if hovered { p.fg } else { p.muted },
            ..button::Style::default()
        }
    });
    container(
        row![
            back,
            text(title.to_string())
                .size(22)
                .font(home::semibold())
                .color(p.fg)
        ]
        .spacing(18)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 24.0,
            left: 0.0,
        }),
    )
    .width(Length::Fill)
    .into()
}

/// `.simple-primary`: the accent-filled button.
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
        .style(move |_theme: &iced::Theme, status: button::Status| {
            // `.simple-primary:hover` is brightness(1.08) over the
            // accent; approximated by the lifted accent rgb.
            button::Style {
                background: Some(iced::Background::Color(if home::is_hovered(status) {
                    Color::from_rgb8(0xe8, 0xc2, 0x72)
                } else {
                    p.accent
                })),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: p.accent,
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: on_accent(),
                ..button::Style::default()
            }
        })
        .into()
}

/// An inline paragraph link (`.simple-provider-message a`).
fn link_button(label: &str, url: &str) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label.to_string()).size(14).color(p.accent))
        .on_press(Message::OpenUrl(url.to_string()))
        .padding(Padding {
            top: 2.0,
            right: 0.0,
            bottom: 2.0,
            left: 0.0,
        })
        .style(
            move |_theme: &iced::Theme, status: button::Status| button::Style {
                background: Some(iced::Background::Color(if home::is_hovered(status) {
                    p.accent_soft
                } else {
                    Color::TRANSPARENT
                })),
                border: iced::Border::default(),
                shadow: iced::Shadow::default(),
                text_color: p.accent,
                ..button::Style::default()
            },
        )
        .into()
}

/// The game name in bold fg, as in the JS `<strong>` runs.
fn name_run(name: &str) -> text::Text<'static> {
    let p = theme::palette();
    text(name.to_string())
        .size(14)
        .font(home::semibold())
        .color(p.fg)
}

fn muted_run(text_content: &str) -> text::Text<'static> {
    let p = theme::palette();
    text(text_content.to_string()).size(14).color(p.muted)
}

/// `showDrmWarning`.
fn drm_body<'a>(app: &'a App, flow: &'a ProviderFlowState) -> Element<'a, Message> {
    column![
        container(row![
            name_run(&flow.name),
            muted_run(" uses DRM software. It may need additional tinkering to start working."),
        ])
        .width(Length::Fill),
        container(row![
            muted_run("If you need help, join the "),
            link_button("NeoMidra Discord", DISCORD_URL),
            muted_run("."),
        ])
        .padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill),
        home::remove_actions(vec![
            primary_button(
                "Continue".to_string(),
                Message::ProviderContinue,
                app.focus_target == Some(FocusTarget::DrmContinue),
            ),
            home::secondary_button(
                "Cancel",
                Message::ProviderCancel,
                app.focus_target == Some(FocusTarget::ProviderCancel),
            ),
        ]),
    ]
    .width(Length::Fill)
    .into()
}

/// `showSearching`: game line, spinner + label, and the step card
/// (rebuilt fresh at step 1 unless this is a switching swap — the
/// step value itself carries that, since swaps keep `flow.step`).
fn searching_body(flow: &ProviderFlowState, kind: ProviderKind) -> Element<'_, Message> {
    let p = theme::palette();
    let status = container(
        row![
            // Static "…": iced has no rotating spinner widget.
            text("…").color(p.accent).size(16),
            text(format!("Searching {}…", provider_label(kind)))
                .size(14)
                .color(p.fg),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .height(44.0)
    .width(Length::Fill)
    .center_y(Length::Fixed(44.0));
    column![
        container(row![
            muted_run("Looking for manifests for "),
            name_run(&flow.name),
        ])
        .padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: 28.0,
            left: 0.0,
        })
        .width(Length::Fill),
        status,
        container(steps_card(
            flow.step,
            ["Download manifests", "Register on Steam", "Download"],
        ))
        .padding(Padding {
            top: 22.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
    ]
    .width(Length::Fill)
    .into()
}

/// `stepsMarkup(active)` + `setStep`: the three-row card. `active`
/// past 3 (the ready screen's `setStep(4)`) marks every row done.
/// Shared with the fixes flow (fix round 1), which passes its own
/// labels over the identical row chrome.
pub(crate) fn steps_card(active: u8, labels: [&'static str; 3]) -> Element<'static, Message> {
    let p = theme::palette();
    let mut rows = column![].spacing(0);
    for (index, label) in labels.iter().enumerate() {
        let number = (index + 1) as u8;
        if number > 1 {
            rows = rows.push(home::separator());
        }
        rows = rows.push(step_row(number, label, active));
    }
    container(rows)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(p.surface)),
            border: iced::Border {
                color: p.border,
                width: 1.0,
                radius: 12.0.into(),
            },
            ..container::Style::default()
        })
        .into()
}

fn step_row(number: u8, label: &str, active: u8) -> Element<'static, Message> {
    let p = theme::palette();
    let is_active = active == number;
    let is_done = active > number;
    let state = if is_done {
        "Done"
    } else if is_active {
        "In progress"
    } else {
        ""
    };
    let num_color = if is_active || is_done {
        p.accent
    } else {
        p.muted
    };
    let circle = container(
        text(number.to_string())
            .size(12)
            .font(home::semibold())
            .color(num_color),
    )
    .width(22.0)
    .height(22.0)
    .center_x(Length::Fixed(22.0))
    .center_y(Length::Fixed(22.0))
    .style(move |_theme: &iced::Theme| container::Style {
        background: is_done.then_some(iced::Background::Color(p.accent_soft)),
        border: iced::Border {
            color: if is_active || is_done {
                p.accent
            } else {
                p.border
            },
            width: 1.0,
            radius: 11.0.into(),
        },
        ..container::Style::default()
    });
    container(
        row![
            circle,
            text(label.to_string())
                .size(14)
                .width(Length::Fill)
                .color(if is_active { p.fg } else { p.muted }),
            text(state.to_string()).size(12).color(p.muted),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding(Padding {
        top: 13.0,
        right: 14.0,
        bottom: 13.0,
        left: 14.0,
    })
    .style(move |_theme: &iced::Theme| container::Style {
        background: is_active.then_some(iced::Background::Color(p.accent_soft)),
        ..container::Style::default()
    })
    .into()
}

/// `showKeyPrompt`.
fn key_prompt_body<'a>(
    app: &'a App,
    flow: &'a ProviderFlowState,
    kind: ProviderKind,
) -> Element<'a, Message> {
    let p = theme::palette();
    let label = provider_label(kind);
    let input = text_input("Paste your key here", &flow.key_draft)
        .id(key_input_id())
        .secure(true)
        .on_input(Message::ProviderKeyInputChanged)
        .width(Length::Fill)
        .padding(Padding {
            top: 14.0,
            right: 16.0,
            bottom: 14.0,
            left: 16.0,
        })
        .style(move |_theme: &iced::Theme, status: text_input::Status| {
            let p = theme::palette();
            let border_color = match status {
                text_input::Status::Focused { .. } => p.accent,
                _ => p.border,
            };
            text_input::Style {
                background: iced::Background::Color(p.surface_hover),
                border: iced::Border {
                    color: border_color,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                icon: Color::TRANSPARENT,
                placeholder: p.muted,
                value: p.fg,
                selection: p.accent_soft,
            }
        });
    // 0.14 text inputs have no focus callbacks; a press anywhere on
    // the field records that the box owns the keyboard (as the
    // search field does in home.rs).
    let field = mouse_area(input).on_press(Message::ProviderKeyInputFocusChanged(true));
    column![
        container(row![
            muted_run(&format!("{label} needs an API key. Get one from the ")),
            link_button(&format!("{label} Discord"), discord_url(kind)),
            muted_run(", then paste it below."),
        ])
        .width(Length::Fill),
        container(muted_run(&format!(
            "NeoMidra saves this {label} key for future use, so you won't need to enter it again."
        )))
        .padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill),
        container(
            column![
                text(format!("{label} API key")).size(12).color(p.muted),
                field,
            ]
            .spacing(8)
            .width(Length::Fill),
        )
        .padding(Padding {
            top: 20.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill),
        home::remove_actions(vec![
            primary_button(
                "Save & search".to_string(),
                Message::ProviderKeySaved(flow.key_draft.clone()),
                app.focus_target == Some(FocusTarget::ProviderKeySave),
            ),
            home::secondary_button(
                "Skip",
                Message::ProviderNext,
                app.focus_target == Some(FocusTarget::ProviderKeySkip),
            ),
            home::secondary_button(
                "Cancel",
                Message::ProviderCancel,
                app.focus_target == Some(FocusTarget::ProviderCancel),
            ),
        ]),
    ]
    .width(Length::Fill)
    .into()
}

/// `showProviderChoices`.
fn choices_body<'a>(app: &'a App, flow: &'a ProviderFlowState) -> Element<'a, Message> {
    let all_tried = [ProviderKind::Free, ProviderKind::Hubcap, ProviderKind::Ryuu]
        .iter()
        .all(|kind| flow.attempted.contains(kind));
    let message: Element<'a, Message> = if all_tried {
        column![
            muted_run(
                "No providers have this game. You can request for this game to be added through the",
            )
            .width(Length::Fill),
            row![
                link_button("HubCap Manifests", discord_url(ProviderKind::Hubcap)),
                muted_run(" or "),
                link_button("Ryuu Manifests", discord_url(ProviderKind::Ryuu)),
                muted_run(" Discord servers."),
            ],
        ]
        .width(Length::Fill)
        .into()
    } else {
        muted_run("No available provider has found this game yet. Pick where to look next.")
            .width(Length::Fill)
            .into()
    };
    let mut card = column![].spacing(0);
    for (i, kind) in rank_choices(&flow.attempted, flow.ryuu_status, flow.hubcap_status)
        .into_iter()
        .enumerate()
    {
        if i > 0 {
            card = card.push(home::separator());
        }
        card = card.push(choice_row(app, flow, kind));
    }
    let p = theme::palette();
    let boxed =
        container(card)
            .width(Length::Fill)
            .clip(true)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(p.surface)),
                border: iced::Border {
                    color: p.border,
                    width: 1.0,
                    radius: 12.0.into(),
                },
                ..container::Style::default()
            });
    column![
        message,
        container(boxed).padding(Padding {
            top: 8.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        home::remove_actions(vec![home::secondary_button(
            "Cancel",
            Message::ProviderCancel,
            app.focus_target == Some(FocusTarget::ProviderCancel),
        )]),
    ]
    .width(Length::Fill)
    .into()
}

/// One ranked choice row (`choiceRow` + the badge/get-key extras of
/// `showProviderChoices`). The Get key button sits beside the row
/// instead of nested under the description (iced buttons cannot
/// nest); it never triggers the row select, like the JS
/// `stopPropagation`.
fn choice_row(
    app: &App,
    flow: &ProviderFlowState,
    kind: ProviderKind,
) -> Element<'static, Message> {
    let p = theme::palette();
    let (title, desc) = match kind {
        ProviderKind::Ryuu => ("Ryuu", "Supports a moderate amount of games, free"),
        ProviderKind::Hubcap => ("Hubcap", "Largest library of games, free"),
        ProviderKind::Free => ("Free Providers", "Public manifests, no key needed"),
        ProviderKind::DepotBox => ("DepotBox", ""),
    };
    let exhausted = flow.attempted.contains(&kind);
    let status = match kind {
        ProviderKind::Ryuu => flow.ryuu_status,
        ProviderKind::Hubcap => flow.hubcap_status,
        _ => Availability::Unknown,
    };
    // (badge text, tint class) — classes drive both row and badge
    // colours in the CSS; `free` (badge-less) is always danger-tinted.
    #[derive(Clone, Copy, PartialEq)]
    enum Tint {
        Available,
        Danger,
        Plain,
    }
    let (badge, tint, disabled): (Option<String>, Tint, bool) = if exhausted {
        (Some(format!("Not on {title}")), Tint::Danger, true)
    } else {
        match kind {
            ProviderKind::Free => (None, Tint::Danger, false),
            _ => match status {
                Availability::Current => (
                    Some(format!("Available on {title}")),
                    Tint::Available,
                    false,
                ),
                Availability::Outdated => (
                    Some(format!("Game will be outdated on {title}")),
                    Tint::Danger,
                    false,
                ),
                Availability::Missing => (Some(format!("Not on {title}")), Tint::Danger, true),
                Availability::Unknown => (None, Tint::Plain, false),
            },
        }
    };
    let row_bg = match tint {
        Tint::Available => success_soft(),
        Tint::Danger => danger_soft(),
        Tint::Plain => Color::TRANSPARENT,
    };
    let icon_fg = match tint {
        Tint::Available => success_color(),
        Tint::Danger => p.danger,
        Tint::Plain => p.accent,
    };
    let icon_bg = match tint {
        Tint::Available => success_soft(),
        Tint::Danger => danger_soft(),
        Tint::Plain => p.accent_soft,
    };
    let icon_el: Element<'static, Message> = match kind {
        ProviderKind::Hubcap => text("H")
            .size(16)
            .font(home::semibold())
            .color(icon_fg)
            .into(),
        ProviderKind::Ryuu => text("R")
            .size(16)
            .font(home::semibold())
            .color(icon_fg)
            .into(),
        ProviderKind::Free => download_icon(22.0).into(),
        ProviderKind::DepotBox => text("D")
            .size(16)
            .font(home::semibold())
            .color(icon_fg)
            .into(),
    };
    let icon_box = container(icon_el)
        .width(42.0)
        .height(42.0)
        .center_x(Length::Fixed(42.0))
        .center_y(Length::Fixed(42.0))
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(icon_bg)),
            border: iced::Border {
                radius: 10.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        });
    let title_color = if disabled { p.muted } else { p.fg };
    let mut body_col = column![
        text(title.to_string())
            .size(16)
            .font(home::semibold())
            .color(title_color),
        text(desc.to_string()).size(13).color(p.muted),
    ]
    .spacing(4)
    .width(Length::Fill);
    if let Some(badge) = badge {
        body_col = body_col.push(
            container(text(badge).size(12).color(icon_fg)).padding(Padding {
                top: 3.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
        );
    }
    let main = button(
        row![icon_box, body_col, home::chevron_icon(18.0)]
            .spacing(18)
            .align_y(Alignment::Center)
            .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding(Padding {
        top: 16.0,
        right: 20.0,
        bottom: 16.0,
        left: 20.0,
    })
    .style(
        move |_theme: &iced::Theme, _status: button::Status| button::Style {
            background: Some(iced::Background::Color(row_bg)),
            border: iced::Border::default(),
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        },
    );
    let main = if disabled {
        main
    } else {
        main.on_press(Message::ProviderChosen(kind))
    };
    let mut row_content = row![main].width(Length::Fill);
    if choice_get_key(&app.settings, kind) {
        row_content = row_content.push(get_key_button(
            kind,
            app.focus_target == Some(FocusTarget::ProviderGetKey(kind)),
        ));
    }
    let choice_focused = app.focus_target == Some(FocusTarget::ProviderChoice(kind));
    container(row_content)
        .width(Length::Fill)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(row_bg)),
            border: home::focus_ring(choice_focused, iced::Border::default()),
            ..container::Style::default()
        })
        .into()
}

/// `.simple-get-key`: opens that provider's key guide
/// (`openKeyGuide(provider)` in `simple.js`). Shared with the
/// settings panel's key rows (Task 24).
pub(crate) fn get_key_button(kind: ProviderKind, focused: bool) -> Element<'static, Message> {
    let p = theme::palette();
    button(text("Get key").size(12).font(home::semibold()))
        .on_press(Message::OpenKeyGuide(kind))
        .padding(Padding {
            top: 6.0,
            right: 10.0,
            bottom: 6.0,
            left: 10.0,
        })
        .style(move |_theme: &iced::Theme, status: button::Status| {
            let hovered = home::is_hovered(status);
            button::Style {
                background: Some(iced::Background::Color(if hovered {
                    p.accent
                } else {
                    p.accent_soft
                })),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: p.accent,
                        width: 1.0,
                        radius: 8.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: if hovered { on_accent() } else { p.accent },
                ..button::Style::default()
            }
        })
        .into()
}

fn download_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(DOWNLOAD_SVG, &HANDLE, size)
}

/// `showNotFound`.
fn not_found_body<'a>(
    app: &'a App,
    flow: &'a ProviderFlowState,
    kind: ProviderKind,
) -> Element<'a, Message> {
    let mut actions = Vec::new();
    if let Some(next) = flow.chain.get(flow.index + 1).copied() {
        actions.push(primary_button(
            format!("Try {}", provider_label(next)),
            Message::ProviderNext,
            app.focus_target == Some(FocusTarget::NotFoundTry),
        ));
    }
    actions.push(home::secondary_button(
        "Cancel",
        Message::ProviderCancel,
        app.focus_target == Some(FocusTarget::ProviderCancel),
    ));
    column![
        muted_run(&format!("{} doesn't have this game.", provider_label(kind))).width(Length::Fill),
        home::remove_actions(actions),
    ]
    .width(Length::Fill)
    .into()
}

/// `showUnavailable`.
fn unavailable_body(app: &App) -> Element<'_, Message> {
    column![
        muted_run("The game you're searching for is not available.").width(Length::Fill),
        home::remove_actions(vec![primary_button(
            "Close".to_string(),
            Message::ProviderCancel,
            app.focus_target == Some(FocusTarget::ProviderCancel),
        )]),
    ]
    .width(Length::Fill)
    .into()
}

/// `showReadyToDownload` (before/after the Open Steam click).
fn ready_body<'a>(app: &'a App, flow: &'a ProviderFlowState) -> Element<'a, Message> {
    let message: Element<'a, Message> = if flow.steam_opened {
        muted_run("Steam is open. Start the download there and start playing through steam.")
            .width(Length::Fill)
            .into()
    } else {
        row![
            name_run(&flow.name),
            muted_run(" is registered with Steam. Open Steam to start the download."),
        ]
        .width(Length::Fill)
        .into()
    };
    column![
        message,
        container(steps_card(
            if flow.steam_opened { 4 } else { 3 },
            ["Download manifests", "Register on Steam", "Download"],
        ))
        .padding(Padding {
            top: 22.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        home::remove_actions(vec![
            primary_button(
                if flow.steam_opened {
                    "Open Steam again".to_string()
                } else {
                    "Open Steam".to_string()
                },
                Message::OpenSteamInstall,
                app.focus_target == Some(FocusTarget::ReadyOpenSteam),
            ),
            home::secondary_button(
                "Close",
                Message::ProviderCancel,
                app.focus_target == Some(FocusTarget::ProviderCancel),
            ),
        ]),
    ]
    .width(Length::Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{App, Message, Screen};
    use neomidra_core::settings::{Settings, keys};
    use neomidra_providers::ProviderKind::{DepotBox, Free, Hubcap, Ryuu};
    use neomidra_providers::steam_search::SearchResult;
    use neomidra_providers::{Availability, ProviderError};
    use std::collections::HashSet;
    use std::path::Path;
    use std::sync::{Arc, Mutex, Once};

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

    fn result(app_id: &str, name: &str, drm: bool) -> SearchResult {
        SearchResult {
            app_id: app_id.to_string(),
            name: name.to_string(),
            drm,
        }
    }

    /// An app on Home with the given settings configured, after
    /// `ProviderStarted` for Portal (400). The returned add-game task
    /// is dropped unexecuted here, so no thread/network ever starts.
    fn started_app(drm: bool, configure: impl FnOnce(&mut Settings)) -> App {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(dir.path());
        configure(&mut settings);
        std::mem::forget(dir);
        let steam_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(steam_dir.path().join("steamapps")).unwrap();
        let root = steam_dir.path().to_path_buf();
        std::mem::forget(steam_dir);
        let mut app = App::with_settings_for_test(settings, Some(root));
        let _task = app.update(Message::ProviderStarted(result("400", "Portal", drm)));
        app
    }

    fn flow(app: &App) -> &ProviderFlowState {
        app.provider.as_ref().expect("provider flow open")
    }

    #[test]
    fn rank_choices_matches_simple_js() {
        // `showProviderChoices` in simple.js: initial order
        // [Ryuu, Hubcap, Free]; rank freelua=3, missing-or-attempted=2,
        // current/outdated=0, otherwise 1; ascending rank, ties keep the
        // initial index. Free therefore sorts last in every case.
        let none: HashSet<ProviderKind> = HashSet::new();
        assert_eq!(
            rank_choices(&none, Availability::Current, Availability::Unknown),
            vec![Ryuu, Hubcap, Free]
        );
        // Both missing: ranks (2, 2, 3) ascending → Ryuu, Hubcap, Free
        // (stable among the 2s). The brief sketch's "[Free, Ryuu, Hubcap]"
        // contradicts the JS ascending sort; the JS wins.
        assert_eq!(
            rank_choices(&none, Availability::Missing, Availability::Missing),
            vec![Ryuu, Hubcap, Free]
        );
        assert_eq!(
            rank_choices(&none, Availability::Unknown, Availability::Current),
            vec![Hubcap, Ryuu, Free]
        );
        assert_eq!(
            rank_choices(&none, Availability::Outdated, Availability::Unknown),
            vec![Ryuu, Hubcap, Free]
        );
        let ryuu_tried: HashSet<ProviderKind> = [Ryuu].into_iter().collect();
        assert_eq!(
            rank_choices(&ryuu_tried, Availability::Unknown, Availability::Unknown),
            vec![Hubcap, Ryuu, Free]
        );
        let both_tried: HashSet<ProviderKind> = [Ryuu, Hubcap].into_iter().collect();
        assert_eq!(
            rank_choices(&both_tried, Availability::Current, Availability::Current),
            vec![Ryuu, Hubcap, Free]
        );
    }

    #[test]
    fn chain_starts_at_first_keyed_provider() {
        // Hubcap key only: default chain, index 1.
        let app = started_app(false, |s| {
            s.set_secret(keys::MORRENUS_KEY, "hub-key");
        });
        assert_eq!(flow(&app).chain, vec![Free, Hubcap, Ryuu]);
        assert_eq!(flow(&app).index, 1);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Hubcap));

        // Ryuu key only: default chain, index 2.
        let app = started_app(false, |s| {
            s.set_secret(keys::RYUU_API_KEY, "ryuu-key");
        });
        assert_eq!(flow(&app).chain, vec![Free, Hubcap, Ryuu]);
        assert_eq!(flow(&app).index, 2);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Ryuu));

        // DepotBox key only: DepotBox-first chain, index 0.
        let app = started_app(false, |s| {
            s.set_secret(keys::DEPOTBOX_KEY, "depotbox-key-1234567890");
        });
        assert_eq!(flow(&app).chain, vec![DepotBox, Ryuu]);
        assert_eq!(flow(&app).index, 0);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(DepotBox));

        // No keys: Free first, index 0.
        let app = started_app(false, |_| {});
        assert_eq!(flow(&app).chain, vec![Free, Hubcap, Ryuu]);
        assert_eq!(flow(&app).index, 0);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));

        // A dead-flagged Hubcap key does not count as keyed.
        let app = started_app(false, |s| {
            s.set_secret(keys::MORRENUS_KEY, "hub-key");
            s.set_bool(keys::HUBCAP_KEY_DEAD, true);
        });
        assert_eq!(flow(&app).index, 0);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));

        // DRM games stop on the warning screen before searching.
        let app = started_app(true, |s| {
            s.set_secret(keys::MORRENUS_KEY, "hub-key");
        });
        assert_eq!(flow(&app).screen, ProviderScreen::DrmWarning);
        assert_eq!(flow(&app).index, 1);
    }

    #[test]
    fn dead_hubcap_key_reprompts() {
        // Built on a kept-alive data dir so a SECOND Settings
        // instance (the startup probe, `probe.rs`) can persist the
        // dead flag to the same file the app instance loaded from.
        let dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, "hub-key");
        settings.save().unwrap();
        let steam_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(steam_dir.path().join("steamapps")).unwrap();
        let mut app = App::with_settings_for_test(settings, Some(steam_dir.path().to_path_buf()));
        let _task = app.update(Message::ProviderStarted(result("400", "Portal", false)));
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Hubcap));

        // The probe's instance writes the flag + saves; the app's
        // live copy stays stale (the reload must pick it up, like
        // `loadProviderSettings` in simple.js `onProviderTask`).
        let mut probe = test_settings(dir.path());
        probe.set_bool(keys::HUBCAP_KEY_DEAD, true);
        probe.save().unwrap();
        assert!(!app.settings.is_key_dead(keys::HUBCAP_KEY_DEAD));

        let _task = app.update(Message::AddGameFinished(
            Hubcap,
            Err(ProviderError::KeyRejected),
        ));

        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert!(!app.settings.is_key_dead(keys::HUBCAP_KEY_DEAD));
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
        assert!(!flow(&app).attempted.contains(&Hubcap));
        assert_eq!(flow(&app).chain, vec![Free, Hubcap, Ryuu]);
        assert_eq!(flow(&app).index, 1);
    }

    #[test]
    fn failure_advances_to_next_keyed_then_choices() {
        let mut app = started_app(false, |s| {
            s.set_secret(keys::MORRENUS_KEY, "hub-key");
        });
        // Pick Free from the choices instead of the keyed Hubcap start.
        let _task = app.update(Message::ProviderChosen(Free));
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));

        // Free fails empty: the cascade auto-advances to the keyed Hubcap.
        let _task = app.update(Message::AddGameFinished(
            Free,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Hubcap));
        assert!(flow(&app).attempted.contains(&Free));

        // Hubcap fails empty too (no Ryuu key): choices, Hubcap missing.
        let _task = app.update(Message::AddGameFinished(
            Hubcap,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);
        assert_eq!(flow(&app).hubcap_status, Availability::Missing);
    }

    #[test]
    fn ready_screen_opens_steam_install() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::AddGameFinished(Free, Ok(())));
        assert_eq!(flow(&app).screen, ProviderScreen::ReadyToDownload);
        assert!(
            flow(&app).back_stack.is_empty(),
            "terminal screen: Back leaves the flow"
        );
        assert_eq!(flow(&app).step, 3);

        let opened = Arc::new(Mutex::new(Vec::new()));
        let recorder = opened.clone();
        app.url_opener = Arc::new(move |url: &str| {
            recorder.lock().unwrap().push(url.to_string());
        });
        let _task = app.update(Message::OpenSteamInstall);
        assert_eq!(opened.lock().unwrap().as_slice(), ["steam://install/400"]);
        // The flow stays on the ready screen with the follow-up copy
        // state (step 4 = all done, `setStep(4)` in simple.js).
        assert_eq!(flow(&app).screen, ProviderScreen::ReadyToDownload);
        assert!(flow(&app).steam_opened);
        assert_eq!(flow(&app).step, 4);
    }

    #[test]
    fn install_progress_and_back_stack() {
        let mut app = started_app(true, |_| {});
        assert_eq!(flow(&app).screen, ProviderScreen::DrmWarning);

        // Continue runs the first provider and pushes the DRM screen.
        let _task = app.update(Message::ProviderContinue);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));
        assert_eq!(flow(&app).back_stack, vec![ProviderScreen::DrmWarning]);
        assert_eq!(flow(&app).step, 1);

        // Typed install steps map onto the visible step rows:
        // Lua/Manifests → 1, Registering → 2.
        let _task = app.update(Message::InstallProgress(
            neomidra_providers::install::InstallStep::Registering,
        ));
        assert_eq!(flow(&app).step, 2);
        let _task = app.update(Message::InstallProgress(
            neomidra_providers::install::InstallStep::Lua,
        ));
        assert_eq!(flow(&app).step, 1);

        // Back re-renders the DRM screen without restarting anything;
        // a second Back (empty stack) closes the flow to Home.
        let _task = app.update(Message::ProviderBack);
        assert_eq!(flow(&app).screen, ProviderScreen::DrmWarning);
        assert_eq!(app.screen, Screen::ProviderFlow);
        let _task = app.update(Message::ProviderBack);
        assert!(app.provider.is_none());
        assert_eq!(app.screen, Screen::Home);
    }

    #[test]
    fn key_prompt_skip_and_save() {
        let mut app = started_app(false, |_| {});
        // Choosing keyless Hubcap from the choices lands on its prompt.
        let _task = app.update(Message::ProviderChosen(Hubcap));
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));

        // An empty save is a no-op (simple.js focuses the input).
        let _task = app.update(Message::ProviderKeySaved("   ".to_string()));
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));

        // Skip advances to the next provider (Ryuu, also keyless here).
        let _task = app.update(Message::ProviderNext);
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Ryuu));

        // Saving trims, persists, and searches Ryuu at once.
        let _task = app.update(Message::ProviderKeyInputChanged(" ryuu-key ".to_string()));
        let _task = app.update(Message::ProviderKeySaved(" ryuu-key ".to_string()));
        assert_eq!(app.settings.ryuu_key().as_deref(), Some("ryuu-key"));
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Ryuu));
    }

    #[test]
    fn availability_ready_updates_choices_in_place() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::AddGameFinished(
            Free,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);

        let _task = app.update(Message::AvailabilityReady(
            Ryuu,
            "400".to_string(),
            Availability::Current,
        ));
        assert_eq!(flow(&app).ryuu_status, Availability::Current);

        // Another game's verdict and unknown providers are ignored.
        let _task = app.update(Message::AvailabilityReady(
            Ryuu,
            "999".to_string(),
            Availability::Missing,
        ));
        assert_eq!(flow(&app).ryuu_status, Availability::Current);
        let _task = app.update(Message::AvailabilityReady(
            Hubcap,
            "400".to_string(),
            Availability::Outdated,
        ));
        assert_eq!(flow(&app).hubcap_status, Availability::Outdated);
    }

    #[test]
    fn views_build_for_every_screen() {
        let mut app = started_app(false, |_| {});
        for screen in [
            ProviderScreen::DrmWarning,
            ProviderScreen::Searching(Free),
            ProviderScreen::Searching(Hubcap),
            ProviderScreen::KeyPrompt(Hubcap),
            ProviderScreen::KeyPrompt(Ryuu),
            ProviderScreen::ProviderChoices,
            ProviderScreen::NotFound(Free),
            ProviderScreen::Unavailable,
            ProviderScreen::ReadyToDownload,
        ] {
            if let Some(flow) = &mut app.provider {
                flow.screen = screen;
            }
            drop(app.view());
        }
        // Ready screen after Open Steam (follow-up copy + step 4).
        if let Some(flow) = &mut app.provider {
            flow.steam_opened = true;
            flow.step = 4;
        }
        drop(app.view());
    }

    #[test]
    fn focus_ring_cycles_choices_and_activates() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::AddGameFinished(
            Free,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);

        // Back, then each ranked choice with its Get-key button
        // (Ryuu before Hubcap at equal unknown rank). The attempted
        // Free row is disabled but stays in the tab order, like the
        // JS `tabindex=0` + aria-disabled rows.
        for expected in [
            FocusTarget::ProviderBack,
            FocusTarget::ProviderChoice(Ryuu),
            FocusTarget::ProviderGetKey(Ryuu),
            FocusTarget::ProviderChoice(Hubcap),
            FocusTarget::ProviderGetKey(Hubcap),
            FocusTarget::ProviderChoice(Free),
        ] {
            let _task = app.update(Message::FocusNext);
            assert_eq!(app.focus_target, Some(expected));
        }

        // Activating the disabled row is inert.
        let _task = app.update(Message::ActivateFocused);
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);

        let _task = app.update(Message::FocusNext);
        assert_eq!(app.focus_target, Some(FocusTarget::ProviderCancel));
        let _task = app.update(Message::ActivateFocused);
        assert!(app.provider.is_none());
        assert_eq!(app.screen, Screen::Home);

        // A fresh flow: activating an enabled choice runs it (here
        // Ryuu is keyless, so its key prompt opens).
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::AddGameFinished(
            Free,
            Err(ProviderError::SourceEmpty),
        ));
        let _task = app.update(Message::FocusNext);
        let _task = app.update(Message::FocusNext);
        assert_eq!(app.focus_target, Some(FocusTarget::ProviderChoice(Ryuu)));
        let _task = app.update(Message::ActivateFocused);
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Ryuu));
    }

    #[test]
    fn not_found_try_advances() {
        let mut app = started_app(false, |_| {});
        if let Some(flow) = &mut app.provider {
            flow.screen = ProviderScreen::NotFound(Free);
        }
        let _task = app.update(Message::ProviderNext);
        // Hubcap is next in the chain and keyless: its key prompt.
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
    }

    #[test]
    fn not_found_without_next_becomes_unavailable() {
        let mut app = started_app(false, |_| {});
        if let Some(flow) = &mut app.provider {
            flow.index = flow.chain.len() - 1;
        }
        // `showNotFound` entry check (simple.js:722-723): no next
        // provider in the chain lands on Unavailable instead.
        set_screen(&mut app, ProviderScreen::NotFound(Ryuu));
        assert_eq!(flow(&app).screen, ProviderScreen::Unavailable);
    }

    #[test]
    fn back_to_choices_rekicks_availability() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::AddGameFinished(
            Free,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);
        assert!(flow(&app).ryuu_check_sent, "entry kicked Ryuu");

        // Simulate unsent checks with the choices page on the back
        // stack under a searching page; popping to it re-renders
        // the choices (`goBackScreen`) and re-kicks.
        if let Some(flow) = &mut app.provider {
            flow.ryuu_check_sent = false;
            flow.screen = ProviderScreen::Searching(Free);
            flow.back_stack = vec![ProviderScreen::ProviderChoices];
        }
        let _task = app.update(Message::ProviderBack);
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);
        assert!(flow(&app).ryuu_check_sent, "pop re-kicked the Ryuu check");
    }

    #[test]
    fn stale_completion_dropped_after_flow_restart() {
        let mut app = started_app(false, |_| {});
        let generation = app.provider_generation.clone();
        let captured = generation.load(Ordering::SeqCst);
        use iced::futures::channel::mpsc;
        let (mut tx, rx) = mpsc::channel::<Message>(16);
        let mut stream = generation_guard(rx, generation, captured);

        // A completion from the current generation passes through.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        tx.try_send(Message::InstallProgress(
            neomidra_providers::install::InstallStep::Registering,
        ))
        .unwrap();
        let first = runtime.block_on(stream.by_ref().next());
        assert!(matches!(
            first,
            Some(Message::InstallProgress(
                neomidra_providers::install::InstallStep::Registering
            ))
        ));

        // Close the flow and start a new one on the same provider:
        // the old stream's late completion (the spawn thread
        // forwards unconditionally) must be dropped by the guard
        // instead of landing on the new flow.
        let _task = app.update(Message::ProviderCancel);
        assert!(app.provider.is_none());
        let _task = app.update(Message::ProviderStarted(result("400", "Portal", false)));
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));

        tx.try_send(Message::AddGameFinished(Free, Ok(()))).unwrap();
        tx.try_send(Message::InstallProgress(
            neomidra_providers::install::InstallStep::Lua,
        ))
        .unwrap();
        drop(tx);
        let rest: Vec<Message> = runtime.block_on(stream.collect());
        assert!(rest.is_empty(), "stale completions dropped by the guard");
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));
        assert!(flow(&app).attempted.is_empty());
    }
}
