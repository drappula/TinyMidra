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
//! - Choice icons show the row's rank number (1/2/3 by sorted
//!   position) instead of the JS letter/download glyphs, and the
//!   ranking itself follows the maintainer hierarchy (Current →
//!   Unknown → Outdated → Not there → Free; see `rank_choices`).
//!   The number rolls to its new value and the row settles into
//!   its new slot when a live availability verdict reorders the
//!   choices. Disabled choices dim their text instead of the CSS
//!   strikethrough + opacity (iced text has no decoration).
//! - Provider-choice tints are deliberately tamed (maintainer pick,
//!   2026-12-15, `docs/superpowers/specs/2026-12-15-provider-choices-
//!   tints-design.md`): rows stay neutral with fg titles and muted
//!   descriptions; tint lives only on the icon tile and the status
//!   badge. `simple.css` paints full danger/success row washes and
//!   tints title + description instead.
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
use crate::screens::DISCORD_URL;
use crate::screens::home;
use crate::screens::settings_screen::{self, KeyCheckOrigin, PendingKeyCheck};
use crate::state::{App, FocusTarget, Message, Panel, Screen};
use crate::theme;
use iced::futures::StreamExt;
use iced::widget::{Space, button, column, container, mouse_area, row, stack, text, text_input};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_core::library::installed_games_for;
use neomidra_core::settings::{Settings, data_dir, keys};
use neomidra_core::steam_path;
use neomidra_providers::add_game::{AddGameCtx, add_game};
use neomidra_providers::hubcap::HubcapClient;
use neomidra_providers::install::InstallStep;
use neomidra_providers::ryuu::RyuuClient;
use neomidra_providers::steam_search::SearchResult;
use neomidra_providers::{Availability, ProviderError, ProviderKind};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// `--simple-success` (`#5fd08a`): the available badge/row tint. The
/// palette has no success token (the iced theme maps accent-light
/// there, but choices style from the CSS tokens directly).
pub(crate) fn success_color() -> Color {
    Color::from_rgb8(0x5f, 0xd0, 0x8a)
}

fn success_soft() -> Color {
    theme::palette().success_soft
}

fn danger_soft() -> Color {
    theme::palette().danger_soft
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
    /// A Hubcap key check spawned from the key prompt is in flight.
    pub key_checking: bool,
    /// Error/status line shown under the key prompt input after a
    /// rejected or unverifiable check.
    pub key_status: Option<String>,
    /// Open Steam was clicked on the ready screen.
    pub steam_opened: bool,
    pub ryuu_check_sent: bool,
    pub hubcap_check_sent: bool,
    /// Set by `advanceProvider`/`continueAfterFailure` so the next
    /// `runNextProvider` swaps the label in place instead of pushing
    /// a new screen (`_switchingProvider`).
    pub switching: bool,
    /// A live availability verdict reordered the choices: settled
    /// row slide + rolling rank numbers animate from this snapshot
    /// until `CHOICE_ANIM_MS` elapses. Cleared on choices entry.
    pub choice_anim: Option<ChoiceAnim>,
}

/// One choices reorder animation: when it started and the ranked
/// order it is animating away from (`rank_choices` before the
/// verdict landed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceAnim {
    pub at: Instant,
    pub from: Vec<ProviderKind>,
}

/// Duration of the choices settle/number-roll animation.
pub const CHOICE_ANIM_MS: u64 = 340;

/// How far a reordered row starts from its new slot (px), in the
/// direction it travelled from.
const CHOICE_SETTLE_PX: f32 = 12.0;

/// The rank tile is a 42px box; rolling digits offset by whole
/// tile heights.
const CHOICE_TILE_PX: f32 = 42.0;

/// Eased progress of the choice animation `started_at` at `now`:
/// `Some(0..1)` while running, `None` once settled.
fn choice_anim_t(started_at: Instant, now: Instant) -> Option<f32> {
    let elapsed = now.duration_since(started_at).as_millis() as f32;
    if elapsed >= CHOICE_ANIM_MS as f32 {
        None
    } else {
        Some(theme::ease_out_cubic(elapsed / CHOICE_ANIM_MS as f32))
    }
}

/// Vertical offset (px) for a row settling from index `from` to
/// index `to` at eased progress `t`: a row that moved down starts
/// above its new slot and settles down; a row that moved up starts
/// below and settles up; unmoved rows never offset.
fn settle_offset(from: usize, to: usize, t: f32) -> f32 {
    let remaining = 1.0 - t.clamp(0.0, 1.0);
    if to > from {
        -CHOICE_SETTLE_PX * remaining
    } else if to < from {
        CHOICE_SETTLE_PX * remaining
    } else {
        0.0
    }
}

/// The rolling rank value (1-based) shown in a row's tile while it
/// settles from index `from` to index `to` at eased progress `t`.
fn roll_value(from: usize, to: usize, t: f32) -> f32 {
    let from = from as f32 + 1.0;
    let to = to as f32 + 1.0;
    from + (to - from) * t.clamp(0.0, 1.0)
}

/// Offset (px) of digit `number` (1-based) inside the rolling
/// tile when the tile shows value `value`: the digit nearest the
/// value sits centred, the others one tile above/below it
/// (clipped away by the tile).
fn roll_offset(number: usize, value: f32) -> f32 {
    (number as f32 - value) * CHOICE_TILE_PX
}

/// `PROVIDER_LABELS` in `simple.js`.
pub fn provider_label(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Free => "Free Providers",
        ProviderKind::Hubcap => "Hubcap",
        ProviderKind::Ryuu => "Ryuu",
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

fn has_key(settings: &Settings, kind: ProviderKind) -> bool {
    match kind {
        ProviderKind::Hubcap => has_hubcap_key(settings),
        ProviderKind::Ryuu => has_ryuu_key(settings),
        ProviderKind::Free => true,
    }
}

/// Rank the choices (maintainer hierarchy, 2026-12-16 —
/// deliberately unlike `showProviderChoices`): Current first,
/// then not checked yet (Unknown), then Outdated, then Not there
/// (Missing or attempted), Free always last. Initial order
/// [Ryuu, Hubcap, Free]; ascending rank, ties keep the initial
/// index.
pub fn rank_choices(
    attempted: &HashSet<ProviderKind>,
    ryuu: Availability,
    hubcap: Availability,
) -> Vec<ProviderKind> {
    fn rank(source: ProviderKind, status: Availability, attempted: &HashSet<ProviderKind>) -> u8 {
        if source == ProviderKind::Free {
            4
        } else if status == Availability::Missing || attempted.contains(&source) {
            3
        } else {
            match status {
                Availability::Current => 0,
                Availability::Unknown => 1,
                Availability::Outdated => 2,
                Availability::Missing => unreachable!("handled above"),
            }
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
/// Hubcap starts at 1, else Ryuu at 2; otherwise Free first.
fn initial_chain(settings: &Settings) -> (Vec<ProviderKind>, usize) {
    let hub = has_hubcap_key(settings) && !settings.is_key_dead(keys::HUBCAP_KEY_DEAD);
    let ryu = has_ryuu_key(settings) && !settings.is_key_dead(keys::RYUU_KEY_DEAD);
    if hub {
        (default_chain(), 1)
    } else if ryu {
        (default_chain(), 2)
    } else {
        (default_chain(), 0)
    }
}

fn reset_focus(app: &mut App) {
    app.hovered_provider_choice = None;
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
    let leaving_key_prompt = app.provider.as_ref().is_some_and(|flow| {
        flow.screen != next && matches!(flow.screen, ProviderScreen::KeyPrompt(_))
    });
    if leaving_key_prompt {
        abandon_flow_key_check(app);
    }
    if let Some(flow) = &mut app.provider {
        if flow.screen_set {
            flow.back_stack.push(flow.screen);
        }
        flow.screen = next;
        flow.screen_set = true;
        flow.key_draft.clear();
        flow.key_status = None;
    }
    reset_focus(app);
}

/// Abandon an in-flight provider-flow key check when leaving the
/// key prompt (Back/Skip/Cancel), so its late verdict cannot land.
fn abandon_flow_key_check(app: &mut App) {
    if app
        .pending_key_check
        .as_ref()
        .is_some_and(|pending| pending.origin == KeyCheckOrigin::FlowPrompt)
    {
        settings_screen::clear_pending_check(app);
    }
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
        key_checking: false,
        key_status: None,
        steam_opened: false,
        ryuu_check_sent: false,
        hubcap_check_sent: false,
        switching: false,
        choice_anim: None,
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
    abandon_flow_key_check(app);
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
    if let Some(flow) = &mut app.provider {
        flow.choice_anim = None;
    }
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
                settings_screen::remove_secret(app, ProviderKind::Hubcap);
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
        // Snapshot the pre-verdict order while the choices are on
        // screen; if the verdict reorders them, animate the move
        // (rows settle into their new slots, tile numbers roll).
        let before = (flow.screen == ProviderScreen::ProviderChoices)
            .then(|| rank_choices(&flow.attempted, flow.ryuu_status, flow.hubcap_status));
        match kind {
            ProviderKind::Ryuu => flow.ryuu_status = availability,
            ProviderKind::Hubcap => flow.hubcap_status = availability,
            _ => {}
        }
        if let Some(before) = before {
            let after = rank_choices(&flow.attempted, flow.ryuu_status, flow.hubcap_status);
            if after != before {
                tracing::debug!(
                    "provider-flow: {kind:?} verdict reordered choices {before:?} -> {after:?}"
                );
                flow.choice_anim = Some(ChoiceAnim {
                    at: Instant::now(),
                    from: before,
                });
            }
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
        flow.key_status = None;
    }
    Task::none()
}

/// The key prompt input's widget id (shared by the view and the
/// focus operations in `home.rs`).
pub(crate) fn key_input_id() -> iced::widget::Id {
    iced::widget::Id::new("simple-provider-key")
}

/// `showKeyPrompt`'s Save & search: Hubcap keys are validated first
/// (`connect_store` in Python) and persisted + searched only on an
/// `Ok` verdict (`KeyCheckFinished`, FlowPrompt origin). Ryuu's bridge
/// save is unvalidated, so its key persists at once (parity).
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
    if app.pending_key_check.is_some() {
        return Task::none();
    }
    if kind == ProviderKind::Hubcap {
        let captured = settings_screen::register_pending_check(
            app,
            PendingKeyCheck {
                kind,
                key: value.clone(),
                origin: KeyCheckOrigin::FlowPrompt,
            },
        );
        if let Some(flow) = &mut app.provider {
            flow.key_checking = true;
            flow.key_status = None;
        }
        return settings_screen::key_check_task(app, kind, value, captured);
    }
    if !settings_screen::persist_key(app, kind, &value) {
        app.provider_key_focused = true;
        return Task::none();
    }
    run_next(app)
}

/// `goBackScreen`: pop to the previous page (re-rendered fresh,
/// like the JS renderer closures), or close the flow when the
/// stack is empty. Popped-to Searching pages restart their step
/// row at 1 (the fresh `stepsMarkup(1)` render) but never restart
/// the download.
pub(crate) fn provider_back(app: &mut App) -> Task<Message> {
    abandon_flow_key_check(app);
    let popped = app.provider.as_mut().and_then(|flow| flow.back_stack.pop());
    match popped {
        Some(screen) => {
            if let Some(flow) = &mut app.provider {
                flow.screen = screen;
                flow.key_draft.clear();
                flow.key_status = None;
                if matches!(screen, ProviderScreen::Searching(_)) {
                    flow.step = 1;
                }
            }
            reset_focus(app);
            // Re-rendering the choices re-kicks any unsent
            // availability checks (`showProviderChoices` entry,
            // reached via `goBackScreen` in the JS).
            if screen == ProviderScreen::ProviderChoices {
                if let Some(flow) = &mut app.provider {
                    flow.choice_anim = None;
                }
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
    abandon_flow_key_check(app);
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
    use iced::futures::channel::mpsc;
    let (sender, receiver) = mpsc::channel::<Message>(16);
    let mut receiver = Some(receiver);
    let stream =
        iced::futures::stream::once(iced::futures::future::ready(())).flat_map(move |()| {
            let receiver = receiver.take().expect("spawn stream polled once");
            spawn_add_game_thread(sender.clone(), steam_path.clone(), app_id.clone(), kind);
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
            let result = add_game(&ctx, &http, &app_id, kind, &progress).await;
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

/// The colours of one provider-choice row (option B, see the module
/// docs): neutral row, fg title, muted description; tint only on the
/// icon tile/glyph and the status badge. `badge` is the badge text's
/// colour (`choice_row` decides whether a badge renders at all).
#[derive(Debug, Clone, Copy, PartialEq)]
struct ChoiceColors {
    icon_fg: Color,
    icon_bg: Color,
    title: Color,
    desc: Color,
    badge: Option<Color>,
}

/// Tint class → row colours. Free always takes the danger tint (CSS
/// `.free` groups with outdated/missing/exhausted); Hubcap/Ryuu take
/// success for current, danger for outdated/missing, accent when the
/// availability is still unknown. Disabled rows mix every colour
/// toward the backdrop exactly once (the CSS `opacity: 0.6`).
fn choice_colors(kind: ProviderKind, status: Availability, disabled: bool) -> ChoiceColors {
    let p = theme::palette();
    let (icon_fg, icon_bg, badge) = if kind == ProviderKind::Free {
        (p.danger, danger_soft(), Some(p.danger))
    } else {
        match status {
            Availability::Current => (success_color(), success_soft(), Some(success_color())),
            Availability::Outdated | Availability::Missing => {
                (p.danger, danger_soft(), Some(p.danger))
            }
            Availability::Unknown => (p.accent, p.accent_soft, None),
        }
    };
    let dim = |c: Color| {
        if disabled {
            theme::mix(c, p.bg, 0.4)
        } else {
            c
        }
    };
    ChoiceColors {
        icon_fg: dim(icon_fg),
        icon_bg: dim(icon_bg),
        title: dim(p.fg),
        desc: dim(p.muted),
        badge: badge.map(dim),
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
        .width(home::shell_width(app))
        .align_x(Alignment::Start);
    container(shell)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: home::shell_top_padding(app),
            right: home::shell_side_padding(app),
            bottom: home::shell_top_padding(app),
            left: home::shell_side_padding(app),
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
            // `.simple-back` glass (see settings panel_head).
            background: Some(theme::glass_fill()),
            border: home::focus_ring(
                back_focused,
                iced::Border {
                    color: p.glass_edge,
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
    button(text(label).size(14).align_y(Alignment::Center))
        .on_press(message)
        .padding(Padding {
            top: 6.0,
            right: 20.0,
            bottom: 6.0,
            left: 20.0,
        })
        .height(44.0)
        .style(move |_theme: &iced::Theme, status: button::Status| {
            // `.simple-primary`: sheen gradient over the accent,
            // hairline white edge, warm glow shadow; hover lifts
            // the ramp by brightness(1.08).
            button::Style {
                background: Some(theme::primary_fill(home::is_hovered(status))),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: theme::white_blend_over(0.18, theme::palette().accent),
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: p.on_accent,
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
            home::spinner(18.0),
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
    let mut rows = column![].spacing(0);
    for (index, label) in labels.iter().enumerate() {
        let number = (index + 1) as u8;
        if number > 1 {
            rows = rows.push(home::separator());
        }
        rows = rows.push(step_row(
            number,
            label,
            active,
            index == 0,
            index + 1 == labels.len(),
        ));
    }
    container(rows)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0))
        .into()
}

fn step_row(
    number: u8,
    label: &str,
    active: u8,
    first: bool,
    last: bool,
) -> Element<'static, Message> {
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
        border: iced::Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: home::edge_radius(first, last, 12.0),
        },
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
        .style(|_theme: &iced::Theme, status: text_input::Status| {
            crate::screens::settings_screen::api_key_input_style(status)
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
        container({
            let mut field_col = column![
                text(format!("{label} API key")).size(12).color(p.muted),
                field,
            ]
            .spacing(8)
            .width(Length::Fill);
            if let Some(status) = &flow.key_status {
                field_col = field_col.push(text(status.clone()).size(13).color(p.muted));
            }
            field_col
        },)
        .padding(Padding {
            top: 20.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill),
        home::remove_actions(vec![
            primary_button(
                if flow.key_checking {
                    "Checking…".to_string()
                } else {
                    "Save & search".to_string()
                },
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
    let ranked = rank_choices(&flow.attempted, flow.ryuu_status, flow.hubcap_status);
    let ranked_len = ranked.len();
    let anim_t = flow
        .choice_anim
        .as_ref()
        .and_then(|anim| choice_anim_t(anim.at, Instant::now()));
    for (i, kind) in ranked.into_iter().enumerate() {
        if i > 0 {
            card = card.push(home::separator());
        }
        let anim = match (&flow.choice_anim, anim_t) {
            (Some(snapshot), Some(t)) => Some((
                snapshot.from.iter().position(|k| *k == kind).unwrap_or(i),
                t,
            )),
            _ => None,
        };
        card = card.push(choice_row(
            app,
            flow,
            kind,
            i == 0,
            i + 1 == ranked_len,
            i,
            anim,
        ));
    }
    let boxed = container(card)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0));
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
/// `showProviderChoices`). The row is a padded container inside a
/// `mouse_area` select (the `home.rs` result-row pattern), not a
/// button: iced buttons cannot nest, and the Get key button lives in
/// the body column under the description/badge, like the JS. The
/// inner button captures its own press first, so it never triggers
/// the row select (the JS `stopPropagation`).
fn choice_row(
    app: &App,
    flow: &ProviderFlowState,
    kind: ProviderKind,
    first: bool,
    last: bool,
    rank_index: usize,
    anim: Option<(usize, f32)>,
) -> Element<'static, Message> {
    let (title, desc) = match kind {
        ProviderKind::Ryuu => ("Ryuu", "Supports a moderate amount of games, free"),
        ProviderKind::Hubcap => ("Hubcap", "Largest library of games, free"),
        ProviderKind::Free => ("Free Providers", "Public manifests, no key needed"),
    };
    let exhausted = flow.attempted.contains(&kind);
    let status = match kind {
        ProviderKind::Ryuu => flow.ryuu_status,
        ProviderKind::Hubcap => flow.hubcap_status,
        _ => Availability::Unknown,
    };
    // Badge text only; the colours come from `choice_colors`
    // (option B: tint on icon + badge, neutral row — see module docs).
    let (badge, disabled): (Option<String>, bool) = if exhausted {
        (Some(format!("Not on {title}")), true)
    } else {
        match kind {
            ProviderKind::Free => (None, false),
            _ => match status {
                Availability::Current => (Some(format!("Available on {title}")), false),
                Availability::Outdated => {
                    (Some(format!("Game will be outdated on {title}")), false)
                }
                Availability::Missing => (Some(format!("Not on {title}")), true),
                Availability::Unknown => (None, false),
            },
        }
    };
    let colors = choice_colors(kind, status, disabled);
    let icon_fg = colors.icon_fg;
    let icon_bg = colors.icon_bg;
    // Rank tile: the row's sorted position as a number, rolling
    // between the old and new positions while a reorder animates.
    // Each digit is a full tile in a clipped stack, shifted by
    // whole-tile offsets (padding pairs keep every digit's layout
    // size at one tile, so only the digit nearest the rolling
    // value shows).
    let roll = match anim {
        Some((from, t)) => roll_value(from, rank_index, t),
        None => rank_index as f32 + 1.0,
    };
    let digits: Vec<Element<'static, Message>> = (1..=3usize)
        .map(|number| {
            let offset = roll_offset(number, roll);
            container(
                text(number.to_string())
                    .size(16)
                    .font(home::semibold())
                    .color(icon_fg),
            )
            .width(CHOICE_TILE_PX)
            .height(CHOICE_TILE_PX)
            .center_x(Length::Fixed(CHOICE_TILE_PX))
            .center_y(Length::Fixed(CHOICE_TILE_PX))
            .padding(Padding {
                top: offset,
                right: 0.0,
                bottom: -offset,
                left: 0.0,
            })
            .into()
        })
        .collect();
    let icon_el: Element<'static, Message> = stack(digits).into();
    let icon_box = container(icon_el)
        .width(CHOICE_TILE_PX)
        .height(CHOICE_TILE_PX)
        .clip(true)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(icon_bg)),
            border: iced::Border {
                radius: 10.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        });
    let (title_color, desc_color) = (colors.title, colors.desc);
    let mut body_col = column![
        text(title.to_string())
            .size(16)
            .font(home::semibold())
            .color(title_color),
        text(desc.to_string())
            .size(13)
            .line_height(1.45)
            .color(desc_color),
    ]
    .spacing(4)
    .width(Length::Fill);
    if let Some(badge) = badge {
        body_col = body_col.push(
            container(text(badge).size(12).color(colors.badge.unwrap_or(icon_fg))).padding(
                Padding {
                    top: 7.0,
                    right: 0.0,
                    bottom: 0.0,
                    left: 0.0,
                },
            ),
        );
    }
    if choice_get_key(&app.settings, kind) {
        body_col = body_col.push(
            container(get_key_button(
                kind,
                app.focus_target == Some(FocusTarget::ProviderGetKey(kind)),
            ))
            .padding(Padding {
                top: 10.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
        );
    }
    let choice_focused = app.focus_target == Some(FocusTarget::ProviderChoice(kind));
    let row_hovered = !disabled && app.hovered_provider_choice == Some(kind);
    let content = container(
        row![icon_box, body_col, home::chevron_icon(18.0)]
            .spacing(18)
            .align_y(Alignment::Center)
            .width(Length::Fill)
            .padding(Padding {
                top: 16.0,
                right: 20.0,
                bottom: 16.0,
                left: 20.0,
            }),
    )
    .width(Length::Fill)
    .style(move |_theme: &iced::Theme| container::Style {
        // Neutral row (option B): the card glass shows through; the
        // only wash is the hover state. The focus ring wraps the
        // whole row, like the old outer container.
        background: row_hovered.then_some(iced::Background::Color(theme::white_blend_over(
            0.06,
            theme::card_bg(),
        ))),
        border: home::focus_ring(
            choice_focused,
            iced::Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: home::edge_radius(first, last, 12.0),
            },
        ),
        ..container::Style::default()
    });
    let mut area = mouse_area(content)
        .on_enter(Message::ProviderChoiceHoverChanged(Some(kind)))
        .on_exit(Message::ProviderChoiceHoverChanged(None));
    if !disabled {
        area = area
            .on_press(Message::ProviderChosen(kind))
            .interaction(iced::mouse::Interaction::Pointer);
    }
    // Settle + fade on reorder (always-present layers, like the
    // dropdown/screen fades): the row starts offset from the
    // direction it travelled and washed toward the card glass,
    // easing to its slot as the tile number finishes rolling.
    // The padding pair shifts the row without changing its layout
    // height, so neighbours never move.
    let (settle_px, fade_alpha) = match anim {
        Some((from, t)) => (settle_offset(from, rank_index, t), (1.0 - t) * 0.65),
        None => (0.0, 0.0),
    };
    let glass = match theme::glass_fill() {
        iced::Background::Color(c) => c,
        _ => Color::TRANSPARENT,
    };
    let fade = container(Space::new())
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(Color::from_rgba(
                glass.r, glass.g, glass.b, fade_alpha,
            ))),
            ..container::Style::default()
        });
    let area_el: Element<'static, Message> = area.into();
    container(stack![area_el, fade])
        .width(Length::Fill)
        .padding(Padding {
            top: settle_px,
            right: 0.0,
            bottom: -settle_px,
            left: 0.0,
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
                text_color: if hovered { p.on_accent } else { p.accent },
                ..button::Style::default()
            }
        })
        .into()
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
    use neomidra_providers::ProviderKind::{Free, Hubcap, Ryuu};
    use neomidra_providers::steam_search::SearchResult;
    use neomidra_providers::{Availability, KeyVerdict, ProviderError};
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
    fn choice_colors_tame_the_tints() {
        let p = theme::palette();
        // Enabled outdated: white title, muted desc, danger badge/icon.
        let c = choice_colors(ProviderKind::Ryuu, Availability::Outdated, false);
        assert_eq!(c.title, p.fg);
        assert_eq!(c.desc, p.muted);
        assert_eq!(c.badge, Some(p.danger));
        assert_eq!(c.icon_fg, p.danger);
        // Enabled unknown Hubcap: accent icon, no badge, muted desc.
        let c = choice_colors(ProviderKind::Hubcap, Availability::Unknown, false);
        assert_eq!(c.icon_fg, p.accent);
        assert_eq!(c.badge, None);
        assert_eq!(c.title, p.fg);
        // Disabled (exhausted Free): exactly one 0.4 mix — not two.
        let c = choice_colors(ProviderKind::Free, Availability::Unknown, true);
        assert_eq!(c.title, theme::mix(p.fg, p.bg, 0.4));
        assert_eq!(c.desc, theme::mix(p.muted, p.bg, 0.4));
        assert_eq!(c.badge, Some(theme::mix(p.danger, p.bg, 0.4)));
        // Available: success badge, white title.
        let c = choice_colors(ProviderKind::Hubcap, Availability::Current, false);
        assert_eq!(c.badge, Some(success_color()));
        assert_eq!(c.title, p.fg);
    }

    #[test]
    fn provider_choice_hover_tracks_and_resets() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::ProviderChoiceHoverChanged(Some(Ryuu)));
        assert_eq!(app.hovered_provider_choice, Some(Ryuu));
        let _task = app.update(Message::ProviderChoiceHoverChanged(None));
        assert_eq!(app.hovered_provider_choice, None);
        let _task = app.update(Message::ProviderChoiceHoverChanged(Some(Hubcap)));
        let _task = app.update(Message::ProviderCancel);
        assert_eq!(app.hovered_provider_choice, None);
    }

    #[test]
    fn rank_choices_current_then_unknown_then_outdated_then_not_there() {
        // Maintainer hierarchy (2026-12-16, deliberately unlike
        // `showProviderChoices`): Current first, then not checked
        // yet (Unknown), then Outdated, then Not there
        // (Missing/attempted), Free always last. Ties keep the
        // initial index [Ryuu, Hubcap, Free].
        let none: HashSet<ProviderKind> = HashSet::new();
        // Both unchecked: tie, initial order kept.
        assert_eq!(
            rank_choices(&none, Availability::Unknown, Availability::Unknown),
            vec![Ryuu, Hubcap, Free]
        );
        // The brief's example: Hubcap unchecked → 1, Ryuu outdated → 2,
        // Free Providers → 3.
        assert_eq!(
            rank_choices(&none, Availability::Outdated, Availability::Unknown),
            vec![Hubcap, Ryuu, Free]
        );
        // Current beats an unchecked provider.
        assert_eq!(
            rank_choices(&none, Availability::Current, Availability::Unknown),
            vec![Ryuu, Hubcap, Free]
        );
        // Current beats Outdated when both are checked.
        assert_eq!(
            rank_choices(&none, Availability::Outdated, Availability::Current),
            vec![Hubcap, Ryuu, Free]
        );
        assert_eq!(
            rank_choices(&none, Availability::Current, Availability::Outdated),
            vec![Ryuu, Hubcap, Free]
        );
        // Both missing: same bottom tier, stable initial order.
        assert_eq!(
            rank_choices(&none, Availability::Missing, Availability::Missing),
            vec![Ryuu, Hubcap, Free]
        );
        // Missing (Not there) sits below Outdated but above Free.
        assert_eq!(
            rank_choices(&none, Availability::Missing, Availability::Outdated),
            vec![Hubcap, Ryuu, Free]
        );
        let ryuu_tried: HashSet<ProviderKind> = [Ryuu].into_iter().collect();
        assert_eq!(
            rank_choices(&ryuu_tried, Availability::Unknown, Availability::Unknown),
            vec![Hubcap, Ryuu, Free]
        );
        // Attempted outranks even a Current verdict (exhausted rows
        // stay in the Not-there tier).
        let both_tried: HashSet<ProviderKind> = [Ryuu, Hubcap].into_iter().collect();
        assert_eq!(
            rank_choices(&both_tried, Availability::Current, Availability::Current),
            vec![Ryuu, Hubcap, Free]
        );
    }

    #[test]
    fn choice_settle_starts_from_the_direction_of_travel() {
        // Moved down (index 0 → 1): starts above its slot, settles down.
        assert_eq!(settle_offset(0, 1, 0.0), -12.0);
        assert_eq!(settle_offset(0, 1, 1.0), 0.0);
        // Moved up (index 1 → 0): starts below its slot, settles up.
        assert_eq!(settle_offset(1, 0, 0.0), 12.0);
        assert_eq!(settle_offset(1, 0, 1.0), 0.0);
        // Unmoved rows and clamped progress never offset.
        assert_eq!(settle_offset(2, 2, 0.0), 0.0);
        assert_eq!(settle_offset(2, 2, 0.5), 0.0);
        assert_eq!(settle_offset(0, 1, 1.5), 0.0);
    }

    #[test]
    fn choice_number_rolls_and_offsets_by_rank() {
        // The displayed rank value interpolates between the old and
        // new positions (1-based), clamped to the animation span.
        assert_eq!(roll_value(0, 1, 0.0), 1.0);
        assert_eq!(roll_value(0, 1, 0.5), 1.5);
        assert_eq!(roll_value(0, 1, 1.0), 2.0);
        assert_eq!(roll_value(2, 0, 0.5), 2.0);
        assert_eq!(roll_value(0, 1, 2.0), 2.0);
        // Each digit sits at (its rank − the rolling value) tiles away:
        // the current rank is at 0, neighbours one tile above/below.
        assert_eq!(roll_offset(1, 1.0), 0.0);
        assert_eq!(roll_offset(2, 1.0), 42.0);
        assert_eq!(roll_offset(1, 2.0), -42.0);
        assert_eq!(roll_offset(3, 2.5), 21.0);
    }

    #[test]
    fn choice_anim_progress_eases_and_expires() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        assert_eq!(choice_anim_t(t0, t0), Some(0.0));
        // Halfway through the span the ease-out cubic is at 0.875.
        let mid = choice_anim_t(t0, t0 + Duration::from_millis(CHOICE_ANIM_MS / 2));
        assert!(
            matches!(mid, Some(t) if (t - 0.875).abs() < 0.01),
            "{mid:?}"
        );
        assert_eq!(
            choice_anim_t(t0, t0 + Duration::from_millis(CHOICE_ANIM_MS)),
            None
        );
        assert_eq!(
            choice_anim_t(t0, t0 + Duration::from_millis(CHOICE_ANIM_MS * 4)),
            None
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
    fn key_prompt_save_syncs_exported_credentials() {
        let data_dir = tempfile::tempdir().unwrap();
        let settings = test_settings(data_dir.path());
        let steam_dir = tempfile::tempdir().unwrap();
        let root = steam_dir.path().to_path_buf();
        std::fs::write(root.join("steam.exe"), b"").unwrap();
        std::fs::write(root.join("steamclient64.dll"), b"").unwrap();
        let mut app = App::with_settings_for_test(settings, Some(root.clone()));
        let _task = app.update(Message::ProviderStarted(result("400", "Portal", false)));
        let _task = app.update(Message::ProviderChosen(Hubcap));
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));

        // Hubcap prompt save validates first: nothing persists before
        // the Ok verdict lands.
        let _task = app.update(Message::ProviderKeySaved("hub-key".to_string()));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
        assert!(flow(&app).key_checking);

        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));

        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("hub-key")
        );
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Hubcap));
        assert!(!flow(&app).key_checking);
        assert!(
            root.join("lumacore/provider_credentials.dat").exists(),
            "prompt save must sync provider credentials"
        );
    }

    #[test]
    fn key_prompt_save_failure_stays_on_prompt() {
        let data_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(data_dir.path().join("settings.bin")).unwrap();
        let settings = test_settings(data_dir.path());
        let steam_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(steam_dir.path().join("steamapps")).unwrap();
        let mut app = App::with_settings_for_test(settings, Some(steam_dir.path().to_path_buf()));
        let _task = app.update(Message::ProviderStarted(result("400", "Portal", false)));
        let _task = app.update(Message::ProviderChosen(Hubcap));
        let _task = app.update(Message::ProviderKeySaved("hub-key".to_string()));
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));

        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
        assert!(!flow(&app).key_checking);
        assert!(app.toasts.iter().any(|t| t.text.contains("Failed to save")));
    }

    #[test]
    fn key_prompt_hubcap_rejected_and_unknown_stay_on_prompt() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::ProviderChosen(Hubcap));
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));

        // Rejected: no secret, no search, error status, spinner cleared.
        let _task = app.update(Message::ProviderKeySaved("bad-key".to_string()));
        assert_eq!(
            app.pending_key_check
                .as_ref()
                .expect("flow check registered")
                .origin,
            KeyCheckOrigin::FlowPrompt
        );
        assert!(flow(&app).key_checking);
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Rejected));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
        assert!(!flow(&app).key_checking);
        assert!(
            flow(&app)
                .key_status
                .as_deref()
                .is_some_and(|status| status.contains("rejected")),
            "rejected status shown: {:?}",
            flow(&app).key_status
        );
        assert!(app.pending_key_check.is_none());

        // Unknown: never persists or blames the key, still on prompt.
        let _task = app.update(Message::ProviderKeySaved("other-key".to_string()));
        assert!(flow(&app).key_checking);
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Unknown));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
        assert!(!flow(&app).key_checking);
        assert!(
            flow(&app)
                .key_status
                .as_deref()
                .is_some_and(|status| status.contains("Could not verify")),
            "unknown status shown: {:?}",
            flow(&app).key_status
        );
    }

    #[test]
    fn key_prompt_ryuu_saves_without_validation() {
        // Python `save_ryuu_key` stores unchecked: no pending check,
        // immediate save + search.
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::ProviderChosen(Ryuu));
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Ryuu));
        let _task = app.update(Message::ProviderKeySaved("ryuu-key".to_string()));
        assert!(app.pending_key_check.is_none());
        assert_eq!(app.settings.ryuu_key().as_deref(), Some("ryuu-key"));
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Ryuu));
        assert!(!flow(&app).key_checking);
    }

    #[test]
    fn flow_key_check_abandoned_on_close_and_back() {
        // Close from the prompt clears the pending check; a late
        // verdict for a gone flow persists nothing.
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::ProviderChosen(Hubcap));
        let _task = app.update(Message::ProviderKeySaved("key-a".to_string()));
        assert!(app.pending_key_check.is_some());
        let _task = app.update(Message::ProviderCancel);
        assert!(app.provider.is_none());
        assert!(app.pending_key_check.is_none());
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);

        // Back from the prompt to the choices likewise abandons it.
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::ProviderChosen(Hubcap));
        let _task = app.update(Message::ProviderKeySaved("key-b".to_string()));
        assert!(app.pending_key_check.is_some());
        let _task = app.update(Message::ProviderBack);
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Free));
        assert!(app.pending_key_check.is_none());
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
    }

    #[test]
    fn flow_key_check_stale_after_close_reopen_dropped() {
        use iced::futures::StreamExt;
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::ProviderChosen(Hubcap));
        let _task = app.update(Message::ProviderKeySaved("key-a".to_string()));
        assert_eq!(
            app.pending_key_check.as_ref().expect("check A pending").key,
            "key-a"
        );
        let captured_a = app.key_check_generation.load(Ordering::SeqCst);
        let mut stale_stream = Box::pin(generation_guard(
            iced::futures::stream::once(async {
                Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok)
            }),
            app.key_check_generation.clone(),
            captured_a,
        ));

        // Close the flow, reopen it on the same provider, register B.
        let _task = app.update(Message::ProviderCancel);
        assert!(app.pending_key_check.is_none());
        let _task = app.update(Message::ProviderStarted(result("400", "Portal", false)));
        let _task = app.update(Message::ProviderChosen(Hubcap));
        let _task = app.update(Message::ProviderKeySaved("key-b".to_string()));
        assert_eq!(app.pending_key_check.as_ref().unwrap().key, "key-b");
        assert_ne!(captured_a, app.key_check_generation.load(Ordering::SeqCst));

        // A's late Ok through its guarded stream is dropped before
        // `App::update`, so B is neither persisted nor skipped.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let landed: Vec<Message> = runtime.block_on(stale_stream.by_ref().collect());
        assert!(landed.is_empty(), "stale flow verdict dropped by guard");
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert_eq!(flow(&app).screen, ProviderScreen::KeyPrompt(Hubcap));
        assert_eq!(app.pending_key_check.as_ref().unwrap().key, "key-b");

        // B's own verdict persists B and advances to searching.
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));
        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("key-b")
        );
        assert_eq!(flow(&app).screen, ProviderScreen::Searching(Hubcap));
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
    fn availability_reorder_starts_choice_anim() {
        let mut app = started_app(false, |_| {});
        let _task = app.update(Message::AddGameFinished(
            Free,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(flow(&app).screen, ProviderScreen::ProviderChoices);
        assert!(flow(&app).choice_anim.is_none(), "no anim on entry");

        // Ryuu's verdict lands Outdated: Hubcap (unchecked) takes
        // rank 1 and Ryuu drops to 2 — the reorder snapshots the
        // previous order for the settle/roll animation.
        let _task = app.update(Message::AvailabilityReady(
            Ryuu,
            "400".to_string(),
            Availability::Outdated,
        ));
        let anim = flow(&app)
            .choice_anim
            .clone()
            .expect("reorder started a choice anim");
        assert_eq!(anim.from, vec![Ryuu, Hubcap, Free]);

        // A later verdict that does not reorder leaves the running
        // animation untouched.
        let _task = app.update(Message::AvailabilityReady(
            Hubcap,
            "400".to_string(),
            Availability::Current,
        ));
        assert_eq!(flow(&app).choice_anim, Some(anim));
    }

    #[test]
    fn views_build_with_choice_anim_active() {
        // The rolling-tile/settle/fade layers build while a
        // reorder animation is running (and after it expires).
        let mut app = started_app(false, |_| {});
        if let Some(flow) = &mut app.provider {
            flow.screen = ProviderScreen::ProviderChoices;
            flow.choice_anim = Some(ChoiceAnim {
                at: Instant::now(),
                from: vec![Hubcap, Ryuu, Free],
            });
        }
        drop(app.view());
        if let Some(flow) = &mut app.provider {
            flow.choice_anim = Some(ChoiceAnim {
                at: Instant::now() - std::time::Duration::from_secs(5),
                from: vec![Hubcap, Ryuu, Free],
            });
        }
        drop(app.view());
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
