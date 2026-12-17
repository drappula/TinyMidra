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

//! Settings panel: transliteration of `#simple-panel-settings` in
//! `index.html` with behaviour from `simple.js` (`loadSettings`, the
//! `.simple-toggle-row` click handler, and `refreshKeyStates`).
//!
//! Deliberate deviations, recorded here and in the task report:
//! - Toggle flips write real bools via `Settings::set_bool`; the JS
//!   wrote the strings `"True"`/`"False"`. The accessors accept both,
//!   so mixed files behave identically.
//! - Save-key goes through the brief-mandated `check_key` task and
//!   persists only on an `Ok` verdict (the Hubcap bridge save did the
//!   same validation; the Ryuu bridge save stored unchecked — the
//!   brief unifies both behind the check, matching the key-guide
//!   flow). `Unknown` (network/server) never persists and never
//!   blames the key; its toast copy is new because Task 15's verdict
//!   collapses Python's separate server/network reasons.
//! - The "All settings in Advanced UI" footer row is dropped: this
//!   port has no Advanced UI (brief-sanctioned, like the home link).
//! - The brief's `ProviderKeySaved(ProviderKind, String)` message is
//!   named `SettingsKeySaved` here because Task 23 already owns
//!   `ProviderKeySaved(String)` for the provider-flow key prompt.
//! - URLs open through the existing `Message::OpenUrl` spawn
//!   (`cmd /C start`, as the Discord corner button does) instead of
//!   adding the `open` crate the brief lists as consumed.

use crate::cover;
use crate::screens::home;
use crate::screens::key_guide;
use crate::screens::provider_flow::{self, ProviderScreen, provider_label};
use crate::state::{App, FocusTarget, Message, Panel, Toast};
use crate::theme;
use iced::widget::{
    Space, button, column, container, mouse_area, row, scrollable, text, text_input,
};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_core::provider_credentials::{sync_onlinefix_presence, sync_provider_credentials};
use neomidra_core::settings::{Settings, keys};
use neomidra_providers::hubcap::HubcapClient;
use neomidra_providers::ryuu::RyuuClient;
use neomidra_providers::{KeyVerdict, ProviderKind};
use std::sync::atomic::Ordering;

/// The masked placeholder shown in a saved key's input
/// (`SAVED_KEY_MASK` in `simple.js`: ten bullet characters).
pub const SAVED_KEY_MASK: &str = "••••••••••";

/// One Behaviour toggle row (`data-setting` / `data-default-on` /
/// `data-invert` on the `.simple-switch` in `index.html`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToggleDef {
    pub label: &'static str,
    pub desc: &'static str,
    pub key: &'static str,
    pub default_on: bool,
    pub invert: bool,
}

/// The five toggle rows, in `index.html` order, copy verbatim.
pub fn toggle_defs() -> Vec<ToggleDef> {
    vec![
        ToggleDef {
            label: "Check for updates on startup",
            desc: "Look for a newer NeoMidra build when the app opens.",
            key: keys::AUTO_UPDATE_CHECK,
            default_on: true,
            invert: false,
        },
        ToggleDef {
            label: "Close to system tray",
            desc: "Closing the window keeps downloads running in the background.",
            key: keys::CLOSE_TO_TRAY,
            default_on: true,
            invert: false,
        },
        ToggleDef {
            label: "Hide store cover images",
            desc: "Search results show text only, which loads faster.",
            key: keys::HIDE_STORE_IMAGES,
            default_on: false,
            invert: false,
        },
        ToggleDef {
            label: "Show adult games in search",
            desc: "Adult-only titles appear in store and search results.",
            key: keys::STORE_BLOCK_NSFW,
            default_on: true,
            invert: true,
        },
        ToggleDef {
            label: "Show real game name with online fix",
            desc: "While an online-fix game runs, friends see its real name instead of \u{201c}Spacewar\u{201d}.",
            key: keys::ONLINEFIX_SHOW_PRESENCE,
            default_on: true,
            invert: false,
        },
    ]
}

/// Whether the row's switch displays on: the stored bool (absent →
/// the row default), flipped for inverted rows — exactly
/// `loadSettings`' `setSwitchState(sw, invert ? !on : on)`.
pub fn displayed_on(settings: &Settings, def: &ToggleDef) -> bool {
    let stored = settings.get_bool(def.key, def.default_on);
    if def.invert { !stored } else { stored }
}

/// The stored bool to write for a desired display state (the row
/// handler: `value = on; if (invert) value = !value`).
fn stored_for_display(def: &ToggleDef, displayed: bool) -> bool {
    if def.invert { !displayed } else { displayed }
}

/// Where a pending key check was initiated: the settings panel save
/// persists straight on `Ok`; the key guide requires the extra Done
/// click (`onKeyCheck` in `simple.js`); the provider-flow key prompt
/// validates Hubcap keys (`connect_store`) before persisting + searching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyCheckOrigin {
    Settings,
    Guide,
    FlowPrompt,
}

/// A key whose `check_key` verdict is still in flight. The result
/// message (`KeyCheckFinished`) carries no key, so the pending key
/// lives here until the verdict lands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingKeyCheck {
    pub kind: ProviderKind,
    pub key: String,
    pub origin: KeyCheckOrigin,
}

/// One provider-key row's input state. `mask_active` mirrors the JS
/// input holding `SAVED_KEY_MASK`: shown while a key is saved and
/// the draft is untouched, cleared on focus (the JS focus handler).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderKeyRowState {
    pub draft: String,
    pub mask_active: bool,
    pub checking: bool,
}

impl Default for ProviderKeyRowState {
    fn default() -> Self {
        Self {
            draft: String::new(),
            mask_active: true,
            checking: false,
        }
    }
}

/// Settings panel state: the two provider-key rows' drafts.
#[derive(Clone, Debug, Default)]
pub struct SettingsPanelState {
    pub hubcap: ProviderKeyRowState,
    pub ryuu: ProviderKeyRowState,
    /// The last flipped toggle and when: drives the switch knob's
    /// 260ms slide (`.simple-switch-knob` transition). The new
    /// state is read back from settings, so only the start
    /// instant is stored.
    pub switch_anim: Option<(&'static str, std::time::Instant)>,
}

impl SettingsPanelState {
    fn row_mut(&mut self, kind: ProviderKind) -> Option<&mut ProviderKeyRowState> {
        match kind {
            ProviderKind::Hubcap => Some(&mut self.hubcap),
            ProviderKind::Ryuu => Some(&mut self.ryuu),
            _ => None,
        }
    }

    fn row_ref(&self, kind: ProviderKind) -> Option<&ProviderKeyRowState> {
        match kind {
            ProviderKind::Hubcap => Some(&self.hubcap),
            ProviderKind::Ryuu => Some(&self.ryuu),
            _ => None,
        }
    }

    /// What the row's input displays: the mask while saved and
    /// untouched, otherwise the draft (`refreshKeyStates`).
    pub fn input_value(&self, settings: &Settings, kind: ProviderKind) -> &str {
        match self.row_ref(kind) {
            Some(row) if row.mask_active && saved_key_present(settings, kind) => SAVED_KEY_MASK,
            Some(row) => &row.draft,
            None => "",
        }
    }
}

/// Whether a non-empty secret is saved for the provider (Hubcap via
/// `morrenus_key`, Ryuu via `ryuu_key()` with its legacy fallback).
pub fn saved_key_present(settings: &Settings, kind: ProviderKind) -> bool {
    let secret = match kind {
        ProviderKind::Hubcap => settings.get_secret(keys::MORRENUS_KEY),
        ProviderKind::Ryuu => settings.ryuu_key(),
        _ => None,
    };
    secret.is_some_and(|value| !value.trim().is_empty())
}

/// The settings secrets a save writes and clears, mirroring the
/// bridge saves (`connect_store` clears the disabled + dead flags;
/// `save_ryuu_key` clears the legacy slot + dead flag).
fn persist_secret(app: &mut App, kind: ProviderKind, key: &str) {
    match kind {
        ProviderKind::Hubcap => {
            app.settings.set_secret(keys::MORRENUS_KEY, key);
            app.settings.clear(keys::HUBCAP_KEY_DEAD);
            app.settings.clear(keys::HUBCAP_DISABLED);
        }
        ProviderKind::Ryuu => {
            app.settings.set_secret(keys::RYUU_API_KEY, key);
            app.settings.clear(keys::RYUU_KEY);
            app.settings.clear(keys::RYUU_KEY_DEAD);
        }
        _ => {}
    }
}

/// Persist a verified key, save settings, and re-sync the exported
/// provider credentials (Python's `setting_changed` hook). Shared by
/// the settings save and the key guide's Done click. Returns false
/// when the settings save failed: the error is toasted and the
/// credential sync is skipped, mirroring Python's `set_setting`
/// raising before its `setting_changed` sync runs.
pub(crate) fn persist_key(app: &mut App, kind: ProviderKind, key: &str) -> bool {
    let key = key.trim();
    if key.is_empty() {
        return false;
    }
    persist_secret(app, kind, key);
    if let Err(err) = app.settings.save() {
        tracing::warn!("failed to save provider key: {err}");
        push_toast(
            app,
            format!("Failed to save the {} key.", provider_label(kind)),
        );
        return false;
    }
    if let Some(root) = app.steam_path.clone()
        && let Err(err) = sync_provider_credentials(&root, &app.settings)
    {
        tracing::warn!("failed to sync provider credentials: {err}");
    }
    true
}

/// Clear a provider's secret(s) + dead flag, save, and re-sync —
/// `_bridge_simple_remove_provider_key` in the Python bridge.
pub(crate) fn remove_secret(app: &mut App, kind: ProviderKind) {
    match kind {
        ProviderKind::Hubcap => {
            app.settings.clear(keys::MORRENUS_KEY);
            app.settings.clear(keys::HUBCAP_KEY_DEAD);
        }
        ProviderKind::Ryuu => {
            app.settings.clear(keys::RYUU_API_KEY);
            app.settings.clear(keys::RYUU_KEY);
            app.settings.clear(keys::RYUU_KEY_DEAD);
        }
        _ => {}
    }
    if let Err(err) = app.settings.save() {
        tracing::warn!("failed to save settings after removing provider key: {err}");
        push_toast(
            app,
            format!("Failed to remove the {} key.", provider_label(kind)),
        );
        return;
    }
    if let Some(root) = app.steam_path.clone()
        && let Err(err) = sync_provider_credentials(&root, &app.settings)
    {
        tracing::warn!("failed to sync provider credentials: {err}");
    }
}

fn push_toast(app: &mut App, text: String) {
    app.toasts.push(Toast {
        text,
        shown_at: std::time::Instant::now(),
    });
}

fn saved_toast(kind: ProviderKind) -> String {
    format!("{} key saved.", provider_label(kind))
}

/// The Hubcap wording is Python's `connect_store` invalid-key message
/// verbatim; Ryuu follows the same sentence shape.
pub(crate) fn rejected_toast(kind: ProviderKind) -> String {
    format!(
        "API key rejected by {}. Check your key or try again.",
        provider_label(kind)
    )
}

/// `Unknown` (network/server failure): the key was not checked, so
/// the copy says so instead of blaming it.
pub(crate) fn unknown_toast(kind: ProviderKind) -> String {
    format!(
        "Could not verify the {} key. Try again.",
        provider_label(kind)
    )
}

// ── Message handling ────────────────────────────────────────────────

/// A toggle row click (the whole row is the hit target in the JS):
/// flip the displayed state, write the (possibly inverted) stored
/// bool, save, and sync the online-fix presence file when that row
/// flipped.
pub(crate) fn toggle_flipped(app: &mut App, key: &'static str) -> Task<Message> {
    let Some(def) = toggle_defs().into_iter().find(|def| def.key == key) else {
        return Task::none();
    };
    let stored = stored_for_display(&def, !displayed_on(&app.settings, &def));
    let previous_display = displayed_on(&app.settings, &def);
    app.settings.set_bool(def.key, stored);
    app.settings_panel.switch_anim = Some((def.key, std::time::Instant::now()));
    if let Err(err) = app.settings.save() {
        tracing::warn!("failed to save setting {key}: {err}");
        app.settings
            .set_bool(def.key, stored_for_display(&def, previous_display));
        app.settings_panel.switch_anim = None;
        push_toast(app, "Failed to save setting.".to_string());
        return Task::none();
    }
    if def.key == keys::ONLINEFIX_SHOW_PRESENCE
        && let Some(root) = app.steam_path.clone()
        && let Err(err) = sync_onlinefix_presence(&root, stored)
    {
        tracing::warn!("failed to sync online-fix presence: {err}");
    }
    Task::none()
}

/// The key input's text changed. A shown mask is part of the widget
/// value (secure inputs append), so it is stripped and the mask
/// deactivates on the first edit.
pub(crate) fn settings_key_input_changed(
    app: &mut App,
    kind: ProviderKind,
    value: String,
) -> Task<Message> {
    // Was the mask on screen before this edit? (saved + untouched)
    let prev_was_mask = app.settings_panel.input_value(&app.settings, kind) == SAVED_KEY_MASK;
    let Some(row) = app.settings_panel.row_mut(kind) else {
        return Task::none();
    };
    // A first edit over the displayed mask keeps a bullet prefix in
    // the widget value (append: mask + typed; backspace: mask minus
    // one bullet). Strip the whole bullet run so the draft is only
    // what the user actually typed — Python's focus handler clears
    // the mask before typing for the same reason.
    let value = if prev_was_mask && row.mask_active {
        value.trim_start_matches('\u{2022}').to_string()
    } else {
        value
    };
    row.draft = value;
    row.mask_active = false;
    app.settings_key_focused = Some(kind);
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.guide_key_focused = false;
    Task::none()
}

/// Focus entered/left a settings key input. 0.14 text inputs expose
/// no focus callbacks, so the view's mouse press sends this; focus
/// clears a shown mask, like the JS focus handler.
pub(crate) fn settings_key_input_focus_changed(
    app: &mut App,
    kind: ProviderKind,
    focused: bool,
) -> Task<Message> {
    app.settings_key_focused = if focused {
        Some(kind)
    } else if app.settings_key_focused == Some(kind) {
        None
    } else {
        app.settings_key_focused
    };
    if focused {
        app.search_input_focused = false;
        app.provider_key_focused = false;
        app.guide_key_focused = false;
        if let Some(row) = app.settings_panel.row_mut(kind)
            && row.mask_active
        {
            row.mask_active = false;
            row.draft.clear();
        }
    }
    Task::none()
}

/// The settings key input's widget id (mirrors the HTML ids).
pub(crate) fn settings_key_input_id(kind: ProviderKind) -> iced::widget::Id {
    iced::widget::Id::new(match kind {
        ProviderKind::Ryuu => "simple-ryuu-key-input",
        _ => "simple-hubcap-key-input",
    })
}

/// Focus a settings key input (the empty-save refocus). The mask
/// display is cleared first — via the focus handler's own clearing
/// — so the user faces an empty focused field, not the bullets.
fn focus_settings_input(app: &mut App, kind: ProviderKind) -> Task<Message> {
    let _task = settings_key_input_focus_changed(app, kind, true);
    app.settings_key_focused = Some(kind);
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.guide_key_focused = false;
    iced::advanced::widget::operate(iced::advanced::widget::operation::focusable::focus::<()>(
        settings_key_input_id(kind),
    ))
    .map(|_| Message::FocusOperationDone)
}

/// Settings "Save key": trim, ignore the mask/empty (refocusing the
/// input like the JS), otherwise start the `check_key` task. The
/// verdict lands later as `KeyCheckFinished`.
pub(crate) fn settings_key_saved(
    app: &mut App,
    kind: ProviderKind,
    value: String,
) -> Task<Message> {
    let Some(row) = app.settings_panel.row_mut(kind) else {
        return Task::none();
    };
    if row.checking {
        return Task::none();
    }
    // One check in flight at a time across both surfaces: starting a
    // second would overwrite the pending slot and strand the first
    // verdict (its key is gone; only kind+verdict ride back).
    if app.pending_key_check.is_some() {
        return Task::none();
    }
    let value = value.trim().to_string();
    if value.is_empty() || value == SAVED_KEY_MASK {
        return focus_settings_input(app, kind);
    }
    let captured = register_pending_check(
        app,
        PendingKeyCheck {
            kind,
            key: value.clone(),
            origin: KeyCheckOrigin::Settings,
        },
    );
    if let Some(row) = app.settings_panel.row_mut(kind) {
        row.checking = true;
        row.mask_active = false;
    }
    key_check_task(app, kind, value, captured)
}

/// Register the single in-flight key check and return its
/// generation. Every registration bumps the counter, orphaning any
/// previously spawned check stream (fix round 2).
pub(crate) fn register_pending_check(app: &mut App, pending: PendingKeyCheck) -> u64 {
    let captured = app.key_check_generation.fetch_add(1, Ordering::SeqCst) + 1;
    app.pending_key_check = Some(pending);
    captured
}

/// Abandon the in-flight key check, if any, bumping the generation
/// so its late verdict is dropped at the stream level and can
/// never land on the next registered check — not even a same-kind
/// one (`KeyCheckFinished` carries no key, only kind + verdict).
pub(crate) fn clear_pending_check(app: &mut App) {
    if let Some(abandoned) = app.pending_key_check.take() {
        tracing::debug!(
            "key check: abandoning in-flight {:?} check (late verdict will be dropped)",
            abandoned.kind
        );
        clear_checking(app, abandoned.kind);
    }
    app.key_check_generation.fetch_add(1, Ordering::SeqCst);
}

/// Spawn the provider `check_key` probe (Task 15 clients over the
/// shared HTTP client) behind the generation guard: the stream
/// forwards its verdict only while `captured` is still the current
/// generation (Task 23's `generation_guard` pattern).
pub(crate) fn key_check_task(
    app: &App,
    kind: ProviderKind,
    key: String,
    captured: u64,
) -> Task<Message> {
    let http = cover::shared_client();
    let stream = iced::futures::stream::once(async move {
        let verdict = match kind {
            ProviderKind::Hubcap => HubcapClient { http: &http }.check_key(&key).await,
            ProviderKind::Ryuu => RyuuClient { http: &http }.check_key(&key).await,
            other => {
                tracing::debug!("key check: no probe implemented for {other:?}; reporting unknown");
                KeyVerdict::Unknown
            }
        };
        Message::KeyCheckFinished(kind, verdict)
    });
    Task::stream(provider_flow::generation_guard(
        stream,
        app.key_check_generation.clone(),
        captured,
    ))
}

/// A `check_key` verdict landed. Settings-origin: `Ok` persists
/// (+ sync + toast), `Rejected`/`Unknown` store nothing and toast.
/// Guide-origin: `Ok` only marks the guide verified (the Done click
/// persists); rejections set the guide status text. Verdicts for a
/// closed/mismatched guide are dropped, like `onKeyCheck`.
pub(crate) fn key_check_finished(
    app: &mut App,
    kind: ProviderKind,
    verdict: KeyVerdict,
) -> Task<Message> {
    let Some(pending) = app.pending_key_check.take() else {
        // No check registered (its slot was cleared by a close path
        // while the probe ran): drop the verdict, but unwedge the
        // finished kind's checking flags so no surface spins forever.
        tracing::debug!(
            "key check: dropping {verdict:?} verdict for {kind:?} (no check in flight)"
        );
        clear_checking(app, kind);
        return Task::none();
    };
    if pending.kind != kind {
        // A verdict for a different provider than the one in flight
        // (its slot was cleared + a new check started): drop it,
        // keep waiting for the pending one, and unwedge the finished
        // kind's checking flags on both surfaces.
        tracing::debug!(
            "key check: dropping {verdict:?} verdict for {kind:?} (pending check is {:?})",
            pending.kind
        );
        clear_checking(app, kind);
        app.pending_key_check = Some(pending);
        return Task::none();
    }
    match pending.origin {
        KeyCheckOrigin::Settings => {
            if let Some(row) = app.settings_panel.row_mut(kind) {
                row.checking = false;
            }
            match verdict {
                KeyVerdict::Ok => {
                    // Draft resets (back to the mask) and the success
                    // toast fire only when the save actually landed;
                    // persist_key toasts the failure itself.
                    if persist_key(app, kind, &pending.key) {
                        if let Some(row) = app.settings_panel.row_mut(kind) {
                            let draft = row.draft.trim();
                            if draft.is_empty() || draft == pending.key {
                                row.draft.clear();
                                row.mask_active = true;
                            }
                        }
                        push_toast(app, saved_toast(kind));
                    }
                }
                KeyVerdict::Rejected => push_toast(app, rejected_toast(kind)),
                KeyVerdict::Unknown => push_toast(app, unknown_toast(kind)),
            }
        }
        KeyCheckOrigin::Guide => {
            let guide_open = matches!(app.panel, Panel::KeyGuide(open) if open == kind)
                && app
                    .key_guide_state
                    .as_ref()
                    .is_some_and(|guide| guide.kind == kind);
            if !guide_open {
                tracing::debug!(
                    "key check: dropping guide-origin {verdict:?} verdict for {kind:?} (guide not open)"
                );
                return Task::none();
            }
            if let Some(guide) = &mut app.key_guide_state {
                guide.checking = false;
                match verdict {
                    KeyVerdict::Ok => {
                        guide.verified_key = Some(pending.key.clone());
                        guide.status = Some(key_guide::VERIFIED_STATUS.to_string());
                    }
                    KeyVerdict::Rejected => {
                        guide.verified_key = None;
                        guide.status = Some(key_guide::REJECTED_STATUS.to_string());
                    }
                    KeyVerdict::Unknown => {
                        guide.verified_key = None;
                        guide.status = Some(key_guide::UNKNOWN_STATUS.to_string());
                    }
                }
            }
        }
        KeyCheckOrigin::FlowPrompt => {
            if let Some(flow) = &mut app.provider {
                flow.key_checking = false;
            }
            let prompt_open = app
                .provider
                .as_ref()
                .is_some_and(|flow| flow.screen == ProviderScreen::KeyPrompt(kind));
            if !prompt_open {
                tracing::debug!(
                    "key check: dropping flow-origin {verdict:?} verdict for {kind:?} (key prompt not open)"
                );
                return Task::none();
            }
            match verdict {
                KeyVerdict::Ok => {
                    if persist_key(app, kind, &pending.key) {
                        return provider_flow::run_next(app);
                    }
                }
                KeyVerdict::Rejected => {
                    if let Some(flow) = &mut app.provider {
                        flow.key_status = Some(rejected_toast(kind));
                    }
                }
                KeyVerdict::Unknown => {
                    if let Some(flow) = &mut app.provider {
                        flow.key_status = Some(unknown_toast(kind));
                    }
                }
            }
        }
    }
    Task::none()
}

/// Clear the `checking` flag for a provider on both surfaces
/// (settings row + guide when it shows that provider). Used when a
/// verdict lands with no matching pending check, so a superseded
/// check can never wedge a spinner.
fn clear_checking(app: &mut App, kind: ProviderKind) {
    if let Some(row) = app.settings_panel.row_mut(kind) {
        row.checking = false;
    }
    if let Some(guide) = &mut app.key_guide_state
        && guide.kind == kind
    {
        guide.checking = false;
    }
    if let Some(flow) = &mut app.provider {
        flow.key_checking = false;
    }
}

/// "Remove" on a provider key row: clear the secret + dead flag,
/// reset the row, re-sync credentials, and cancel any in-flight
/// check for that provider.
pub(crate) fn provider_key_removed(app: &mut App, kind: ProviderKind) -> Task<Message> {
    if !matches!(kind, ProviderKind::Hubcap | ProviderKind::Ryuu) {
        return Task::none();
    }
    remove_secret(app, kind);
    if let Some(row) = app.settings_panel.row_mut(kind) {
        row.draft.clear();
        row.mask_active = true;
        row.checking = false;
    }
    if app
        .pending_key_check
        .as_ref()
        .is_some_and(|pending| pending.kind == kind)
    {
        clear_pending_check(app);
    }
    Task::none()
}

/// Tab order on the settings panel (DOM order): head Back, the five
/// toggle rows, then per provider Get key, input, Save, Remove.
pub(crate) fn focus_targets(app: &App) -> Vec<FocusTarget> {
    let _ = app;
    let mut targets = vec![FocusTarget::PanelClose];
    for def in toggle_defs() {
        targets.push(FocusTarget::SettingsToggle(def.key));
    }
    for kind in [ProviderKind::Hubcap, ProviderKind::Ryuu] {
        targets.push(FocusTarget::SettingsGetKey(kind));
        targets.push(FocusTarget::SettingsKeyInput(kind));
        targets.push(FocusTarget::SettingsKeySave(kind));
        targets.push(FocusTarget::SettingsKeyRemove(kind));
    }
    targets
}

// ── Views ───────────────────────────────────────────────────────────

/// The panel head (`providerHead` shape): Back button + 22 px title.
pub(crate) fn panel_head(
    title: &str,
    message: Message,
    back_disabled: bool,
    focused: bool,
) -> Element<'static, Message> {
    let p = theme::palette();
    let back = button(
        row![home::back_icon(14.0), text("Back").size(13)]
            .spacing(6)
            .align_y(Alignment::Center),
    )
    .on_press(message)
    .padding(Padding {
        top: 8.0,
        right: 10.0,
        bottom: 8.0,
        left: 10.0,
    })
    .style(move |_theme: &iced::Theme, status: button::Status| {
        // `.simple-back:disabled { opacity: .45 }`: at step 0 the
        // guide's Back is visually distinct AT REST — transparent
        // fill, translucent border, 45%-alpha muted text, no hover
        // lift — while its click still closes, per the brief. (The
        // baked-grey back icon cannot be dimmed; known limitation.)
        let hovered = home::is_hovered(status) && !back_disabled;
        button::Style {
            // `.simple-back` is in the glass recipe: gradient fill,
            // hairline edge, seat shadow (disabled stays bare).
            background: Some(if back_disabled {
                iced::Background::Color(Color::TRANSPARENT)
            } else {
                theme::glass_fill()
            }),
            border: home::focus_ring(
                focused,
                iced::Border {
                    color: if back_disabled {
                        Color::from_rgba(p.border.r, p.border.g, p.border.b, p.border.a * 0.5)
                    } else {
                        p.glass_edge
                    },
                    width: 1.0,
                    radius: 8.0.into(),
                },
            ),
            shadow: iced::Shadow::default(),
            text_color: if back_disabled {
                theme::blend_over(
                    Color::from_rgba(p.muted.r, p.muted.g, p.muted.b, 0.45),
                    theme::window_bg(),
                )
            } else if hovered {
                p.fg
            } else {
                p.muted
            },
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
            bottom: 28.0,
            left: 0.0,
        }),
    )
    .width(Length::Fill)
    .into()
}

pub fn view(app: &App) -> Element<'_, Message> {
    let head = panel_head(
        "Settings",
        Message::ClosePanel,
        false,
        app.focus_target == Some(FocusTarget::PanelClose),
    );
    let defs = toggle_defs();
    let mut toggles = column![].spacing(0);
    for (index, def) in defs.iter().enumerate() {
        if index > 0 {
            toggles = toggles.push(home::faint_separator());
        }
        toggles = toggles.push(toggle_row(app, def, index == 0, index + 1 == defs.len()));
    }
    let toggle_card = container(toggles)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(14.0));
    let key_card = container(column![
        provider_key_row(app, ProviderKind::Hubcap),
        home::faint_separator(),
        provider_key_row(app, ProviderKind::Ryuu),
    ])
    .width(Length::Fill)
    .clip(true)
    .style(move |_theme: &iced::Theme| theme::card_style(14.0));
    let shell = column![
        head,
        section_title("BEHAVIOUR"),
        toggle_card,
        container(section_title("PROVIDER KEYS")).padding(Padding {
            top: 26.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        key_card,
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
    // Smooth-wheel scrolling (the shared interception every panel
    // uses): wheel deltas accumulate as pending and the 16ms
    // FrameTick eases them in via `scroll_by` (`scroll-behavior:
    // smooth`), so a notch glides over ~120ms instead of jumping.
    mouse_area(
        scrollable(centered)
            .id("settings-scroll")
            .on_scroll(|vp| home::scroll_bounds_message("settings-scroll", vp))
            .direction(home::slim_scrollbars())
            .style(home::slim_scrollbar_style)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_scroll(|delta| home::wheel_pending_message("settings-scroll", delta))
    .into()
}

/// `.simple-section-title`: 11 px semibold uppercase muted, 10 px
/// below, 2 px left inset.
fn section_title(label: &str) -> Element<'static, Message> {
    let p = theme::palette();
    container(
        text(label.to_string())
            .size(11)
            .font(home::semibold())
            .color(p.muted),
    )
    .padding(Padding {
        top: 0.0,
        right: 0.0,
        bottom: 10.0,
        left: 2.0,
    })
    .into()
}

/// One `.simple-toggle-row`: label + description, switch on the
/// right; the whole row is the click target (one tall button).
fn toggle_row(app: &App, def: &ToggleDef, first: bool, last: bool) -> Element<'static, Message> {
    let p = theme::palette();
    let on = displayed_on(&app.settings, def);
    let row_button = button(
        row![
            column![
                text(def.label).size(14).color(p.fg),
                text(def.desc).size(12).line_height(1.45).color(p.muted),
            ]
            .spacing(3)
            .width(Length::Fill),
            switch(on, switch_slide(app, def.key, on)),
        ]
        .spacing(18)
        .align_y(Alignment::Center)
        .width(Length::Fill),
    )
    .on_press(Message::ToggleFlipped(def.key))
    .width(Length::Fill)
    .padding(Padding {
        top: 14.0,
        right: 18.0,
        bottom: 14.0,
        left: 18.0,
    })
    .style(
        move |_theme: &iced::Theme, status: button::Status| button::Style {
            // `.simple-toggle-row:hover`: a faint white wash.
            background: home::is_hovered(status)
                .then(|| iced::Background::Color(theme::white_blend_over(0.035, theme::card_bg()))),
            border: iced::Border {
                color: Color::TRANSPARENT,
                width: 0.0,
                radius: home::edge_radius(first, last, 14.0),
            },
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        },
    );
    let focused = app.focus_target == Some(FocusTarget::SettingsToggle(def.key));
    container(row_button)
        .width(Length::Fill)
        .style(move |_theme: &iced::Theme| container::Style {
            border: home::focus_ring(
                focused,
                iced::Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: home::edge_radius(first, last, 14.0),
                },
            ),
            ..container::Style::default()
        })
        .into()
}

/// The knob's slide position for this toggle: 0 = fully off,
/// 1 = fully on, eased over 260ms from the last flip
/// (`.simple-switch-knob`'s transform transition).
fn switch_slide(app: &App, key: &'static str, on: bool) -> f32 {
    match app.settings_panel.switch_anim {
        Some((anim_key, at)) if anim_key == key => {
            let t = theme::ease_out_cubic(at.elapsed().as_millis() as f32 / 260.0);
            if on { t } else { 1.0 - t }
        }
        _ => {
            if on {
                1.0
            } else {
                0.0
            }
        }
    }
}

/// `.simple-switch`: the 42×24 pill with an 18 px knob; on-state is
/// the accent fill with the knob slid right (`#f4ead9` on, `#d3dade`
/// off). `slide` (0..1 toward on) positions the knob by padding so
/// the transition animates across frames.
fn switch(on: bool, slide: f32) -> Element<'static, Message> {
    let p = theme::palette();
    let knob_color = if on {
        Color::from_rgb8(0xf4, 0xea, 0xd9)
    } else {
        Color::from_rgb8(0xd3, 0xda, 0xde)
    };
    let knob =
        container(Space::new())
            .width(18.0)
            .height(18.0)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(knob_color)),
                border: iced::Border {
                    radius: 9.0.into(),
                    ..iced::Border::default()
                },
                ..container::Style::default()
            });
    container(knob)
        .width(42.0)
        .height(24.0)
        .padding(Padding {
            top: 2.0,
            right: 2.0 + 18.0 * (1.0 - slide),
            bottom: 2.0,
            left: 2.0 + 18.0 * slide,
        })
        .align_x(Alignment::Start)
        .align_y(Alignment::Center)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(if on {
                p.accent
            } else {
                theme::white_blend_over(0.10, theme::card_bg())
            })),
            border: iced::Border {
                color: if on {
                    theme::white_blend_over(0.38, p.accent)
                } else {
                    theme::white_blend_over(0.16, theme::card_bg())
                },
                width: 1.0,
                radius: 12.0.into(),
            },
            // `.simple-switch.is-on`'s 3px accent halo, approximated
            // as a tight zero-offset glow (iced has no ring shadow).
            shadow: iced::Shadow::default(),
            ..container::Style::default()
        })
        .into()
}

/// The shared key-input well style (`.simple-api-key-input`), also
/// used by the key guide's final-step input.
pub(crate) fn api_key_input_style(status: text_input::Status) -> text_input::Style {
    let p = theme::palette();
    // The shared input well (`.simple-api-key-input` + the well
    // rules): recessed fill, faint edge, accent-tinted focus border.
    let (background, border_color) = match status {
        text_input::Status::Focused { .. } => (
            p.surface_solid_hover,
            theme::blend_over(
                Color::from_rgba(242.0 / 255.0, 200.0 / 255.0, 138.0 / 255.0, 0.55),
                theme::card_bg(),
            ),
        ),
        text_input::Status::Hovered => (
            p.surface_solid,
            theme::white_blend_over(0.16, theme::card_bg()),
        ),
        _ => (
            p.surface_solid,
            theme::white_blend_over(0.09, theme::card_bg()),
        ),
    };
    text_input::Style {
        background: iced::Background::Color(background),
        border: iced::Border {
            color: border_color,
            width: 1.0,
            radius: 10.0.into(),
        },
        icon: Color::TRANSPARENT,
        placeholder: p.placeholder,
        value: p.fg,
        selection: p.accent_soft,
    }
}

/// `.simple-key-action`: the compact (36 px, 13 px) secondary button
/// under each key input.
fn key_action_button(label: String, message: Message, focused: bool) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label).size(13).align_y(Alignment::Center))
        .on_press(message)
        .padding(Padding {
            top: 6.0,
            right: 14.0,
            bottom: 6.0,
            left: 14.0,
        })
        .height(36.0)
        .style(move |_theme: &iced::Theme, status: button::Status| {
            // `.simple-key-action` is the compact `.simple-secondary`:
            // glass fill + edge at rest, hover tint + accent text.
            let hovered = home::is_hovered(status);
            button::Style {
                background: Some(if hovered {
                    iced::Background::Color(p.surface_hover)
                } else {
                    theme::glass_fill()
                }),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: p.glass_edge,
                        width: 1.0,
                        radius: 9.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: if hovered { p.accent } else { p.fg },
                ..button::Style::default()
            }
        })
        .into()
}

/// One `.simple-api-key-row`: name + Saved/Not set + Get key head,
/// the masked password input, and Save/Remove actions.
fn provider_key_row(app: &App, kind: ProviderKind) -> Element<'_, Message> {
    let p = theme::palette();
    let label = provider_label(kind);
    let saved = saved_key_present(&app.settings, kind);
    let state_text = if saved { "Saved" } else { "Not set" };
    let state_color = if saved {
        provider_flow::success_color()
    } else {
        p.muted
    };
    let row_state = app.settings_panel.row_ref(kind);
    let draft = row_state.map(|row| row.draft.clone()).unwrap_or_default();
    let checking = row_state.is_some_and(|row| row.checking);
    let head = row![
        text(label.to_string())
            .size(14)
            .font(home::semibold())
            .color(p.fg)
            .width(Length::Fill),
        text(state_text).size(12).color(state_color),
        provider_flow::get_key_button(
            kind,
            app.focus_target == Some(FocusTarget::SettingsGetKey(kind)),
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let placeholder = match kind {
        ProviderKind::Ryuu => "Paste your Ryuu key",
        _ => "Paste your Hubcap key",
    };
    let input = text_input(
        placeholder,
        app.settings_panel.input_value(&app.settings, kind),
    )
    .id(settings_key_input_id(kind))
    .secure(true)
    .on_input(move |value| Message::SettingsKeyInputChanged(kind, value))
    .width(Length::Fill)
    .padding(Padding {
        top: 12.0,
        right: 14.0,
        bottom: 12.0,
        left: 14.0,
    })
    .style(move |_theme, status| api_key_input_style(status));
    // 0.14 text inputs have no focus callbacks; a press anywhere on
    // the field records focus (and clears a shown mask).
    let field = mouse_area(input).on_press(Message::SettingsKeyInputFocusChanged(kind, true));
    let actions = row![
        Space::new().width(Length::Fill),
        key_action_button(
            if checking {
                "Checking…".to_string()
            } else {
                "Save key".to_string()
            },
            Message::SettingsKeySaved(kind, draft),
            app.focus_target == Some(FocusTarget::SettingsKeySave(kind)),
        ),
        key_action_button(
            "Remove".to_string(),
            Message::ProviderKeyRemoved(kind),
            app.focus_target == Some(FocusTarget::SettingsKeyRemove(kind)),
        ),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    container(
        column![
            container(head).padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 10.0,
                left: 0.0,
            }),
            field,
            container(actions).padding(Padding {
                top: 12.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
        ]
        .spacing(0)
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .padding(Padding {
        top: 16.0,
        right: 18.0,
        bottom: 16.0,
        left: 18.0,
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::key_guide::key_guide;
    use crate::state::{App, FocusTarget, Message, Panel, Screen};
    use neomidra_core::settings::{Settings, keys};
    use neomidra_providers::ProviderKind::{Hubcap, Ryuu};
    use neomidra_providers::steam_search::SearchResult;
    use neomidra_providers::{KeyVerdict, ProviderError, ProviderKind};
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

    fn steam_root() -> PathBuf {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("steamapps")).unwrap();
        let root = dir.path().to_path_buf();
        std::mem::forget(dir);
        root
    }

    fn home_app(configure: impl FnOnce(&mut Settings)) -> App {
        let data_dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(data_dir.path());
        configure(&mut settings);
        std::mem::forget(data_dir);
        App::with_settings_for_test(settings, Some(steam_root()))
    }

    fn def_for<'a>(defs: &'a [ToggleDef], key: &str) -> &'a ToggleDef {
        defs.iter().find(|def| def.key == key).expect("toggle def")
    }

    #[test]
    fn toggle_invert_semantics() {
        // Exact rows from index.html `#simple-panel-settings` (label,
        // description, data-default-on, data-invert).
        let defs = toggle_defs();
        assert_eq!(defs.len(), 5);
        let auto = def_for(&defs, "auto_update_check");
        assert_eq!(auto.label, "Check for updates on startup");
        assert_eq!(
            auto.desc,
            "Look for a newer NeoMidra build when the app opens."
        );
        assert!(auto.default_on);
        assert!(!auto.invert);
        let tray = def_for(&defs, "close_to_tray");
        assert_eq!(tray.label, "Close to system tray");
        assert_eq!(
            tray.desc,
            "Closing the window keeps downloads running in the background."
        );
        assert!(tray.default_on);
        assert!(!tray.invert);
        let hide = def_for(&defs, "hide_store_images");
        assert_eq!(hide.label, "Hide store cover images");
        assert_eq!(
            hide.desc,
            "Search results show text only, which loads faster."
        );
        assert!(!hide.default_on);
        assert!(!hide.invert);
        let adult = def_for(&defs, keys::STORE_BLOCK_NSFW);
        assert_eq!(adult.label, "Show adult games in search");
        assert_eq!(
            adult.desc,
            "Adult-only titles appear in store and search results."
        );
        assert!(adult.default_on);
        assert!(adult.invert);
        let presence = def_for(&defs, keys::ONLINEFIX_SHOW_PRESENCE);
        assert_eq!(presence.label, "Show real game name with online fix");
        assert_eq!(
            presence.desc,
            "While an online-fix game runs, friends see its real name instead of \u{201c}Spacewar\u{201d}."
        );
        assert!(presence.default_on);
        assert!(!presence.invert);

        // Python `loadSettings`: absent stored value displays as the
        // row's default-on, then invert flips the display. So the
        // inverted adult row (default_on=true) displays OFF while
        // absent (stored meaning: block NSFW = true), and a flip
        // writes stored false; the next flip writes true.
        let mut app = home_app(|_| {});
        assert!(displayed_on(&app.settings, auto), "absent auto_update → on");
        assert!(
            !displayed_on(&app.settings, adult),
            "absent inverted adult row → off (Python loadSettings)"
        );
        assert!(!displayed_on(&app.settings, hide), "absent hide → off");

        let _task = app.update(Message::ToggleFlipped(auto.key));
        assert_eq!(app.settings.get_bool(keys::AUTO_UPDATE_CHECK, true), false);
        assert!(!displayed_on(&app.settings, auto));

        let _task = app.update(Message::ToggleFlipped(adult.key));
        assert_eq!(app.settings.get_bool(keys::STORE_BLOCK_NSFW, true), false);
        assert!(displayed_on(&app.settings, adult));
        let _task = app.update(Message::ToggleFlipped(adult.key));
        assert_eq!(app.settings.get_bool(keys::STORE_BLOCK_NSFW, true), true);
        assert!(!displayed_on(&app.settings, adult));
    }

    #[test]
    fn key_guide_content_matches_simple_js() {
        let (title, steps) = key_guide(Hubcap);
        assert_eq!(title, "Get a Hubcap key");
        assert_eq!(steps.len(), 5);
        assert_eq!(steps[0].url, Some("https://discord.gg/hubcapsmanifest"));
        assert_eq!(
            steps[1].url,
            Some("https://hubcapmanifest.com/auth/discord")
        );
        assert_eq!(
            steps[2].url,
            Some("https://hubcapmanifest.com/api-keys/stats")
        );
        assert_eq!(steps[3].url, None);
        assert!(
            steps[0]
                .text_html
                .contains("<strong>Hubcap Manifests</strong>")
        );
        assert!(!steps[0].has_input);
        assert!(!steps[0].show_auth_key_mock);
        assert!(steps[4].has_input, "Hubcap final step carries the input");
        assert!(!steps[4].show_auth_key_mock);

        let (rtitle, rsteps) = key_guide(Ryuu);
        assert_eq!(rtitle, "Get a Ryuu key");
        assert_eq!(rsteps.len(), 4);
        assert_eq!(rsteps[0].url, Some("https://discord.gg/manifests"));
        assert_eq!(rsteps[1].url, Some("https://generator.ryuu.lol/"));
        assert_eq!(rsteps[2].url, Some("https://generator.ryuu.lol/api"));
        assert!(rsteps[3].has_input);
        assert!(
            rsteps[3].show_auth_key_mock,
            "Ryuu final step shows the auth_key mock"
        );
        assert!(rsteps[3].text_html.contains("<strong>auth_key</strong>"));
    }

    #[test]
    fn key_save_persists_only_on_ok() {
        // Ok verdict persists the pasted key.
        let mut app = home_app(|_| {});
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "pasted-key".to_string()));
        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY),
            None,
            "not saved before verdict"
        );
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));
        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("pasted-key")
        );
        assert!(
            app.toasts.iter().any(|t| t.text.contains("Hubcap")),
            "Ok shows a saved toast: {:?}",
            app.toasts
        );

        // Rejected leaves settings unchanged and surfaces an error toast.
        let mut app = home_app(|_| {});
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "bad-key".to_string()));
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Rejected));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert!(!app.toasts.is_empty(), "Rejected sets an error toast");

        // Unknown (network/server) never persists and never blames the key.
        let mut app = home_app(|_| {});
        let _task = app.update(Message::SettingsKeySaved(Ryuu, "ryuu-key".to_string()));
        let _task = app.update(Message::KeyCheckFinished(Ryuu, KeyVerdict::Unknown));
        assert_eq!(app.settings.ryuu_key(), None);
        assert!(!app.toasts.is_empty(), "Unknown surfaces a toast");
    }

    #[test]
    fn key_remove_clears_secret_and_dead_flag() {
        let mut app = home_app(|s| {
            s.set_secret(keys::MORRENUS_KEY, "hub-key");
            s.set_bool(keys::HUBCAP_KEY_DEAD, true);
            s.set_secret(keys::RYUU_API_KEY, "ryuu-key");
            s.set_secret(keys::RYUU_KEY, "legacy-key");
            s.set_bool(keys::RYUU_KEY_DEAD, true);
        });
        let _task = app.update(Message::ProviderKeyRemoved(Hubcap));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        assert!(!app.settings.is_key_dead(keys::HUBCAP_KEY_DEAD));

        let _task = app.update(Message::ProviderKeyRemoved(Ryuu));
        assert_eq!(app.settings.get_secret(keys::RYUU_API_KEY), None);
        assert_eq!(app.settings.get_secret(keys::RYUU_KEY), None);
        assert!(!app.settings.is_key_dead(keys::RYUU_KEY_DEAD));
    }

    #[test]
    fn settings_key_mask_clears_on_focus_and_typing() {
        let mut app = home_app(|s| {
            s.set_secret(keys::MORRENUS_KEY, "saved-key");
        });
        let _task = app.update(Message::OpenPanel(Panel::Settings));
        assert_eq!(
            app.settings_panel.input_value(&app.settings, Hubcap),
            SAVED_KEY_MASK
        );
        // Typing over the mask strips it (secure input appends to it).
        let _task = app.update(Message::SettingsKeyInputChanged(
            Hubcap,
            format!("{SAVED_KEY_MASK}abc"),
        ));
        assert_eq!(app.settings_panel.hubcap.draft, "abc");

        // Focus clears a shown mask entirely (Python focus handler).
        let mut app = home_app(|s| {
            s.set_secret(keys::MORRENUS_KEY, "saved-key");
        });
        let _task = app.update(Message::SettingsKeyInputFocusChanged(Hubcap, true));
        assert_eq!(app.settings_panel.input_value(&app.settings, Hubcap), "");
    }

    #[test]
    fn guide_verified_two_step_save_and_navigation() {
        let mut app = home_app(|_| {});
        let _task = app.update(Message::OpenKeyGuide(Ryuu));
        assert_eq!(app.panel, Panel::KeyGuide(Ryuu));
        let guide = app.key_guide_state.as_ref().expect("guide open");
        assert_eq!(guide.kind, Ryuu);
        assert_eq!(guide.index, 0);

        // Next walks to the last step and stops there.
        for _ in 0..3 {
            let _task = app.update(Message::GuideNext);
        }
        assert_eq!(app.key_guide_state.as_ref().unwrap().index, 3);
        let _task = app.update(Message::GuideNext);
        assert_eq!(
            app.key_guide_state.as_ref().unwrap().index,
            3,
            "Next stops at last step"
        );
        // Back walks one step back.
        let _task = app.update(Message::GuideBack);
        assert_eq!(app.key_guide_state.as_ref().unwrap().index, 2);
        let _task = app.update(Message::GuideNext);
        assert_eq!(app.key_guide_state.as_ref().unwrap().index, 3);

        // Check with an empty input does nothing; a pasted key is
        // checked first and only a verified Done click persists it.
        let _task = app.update(Message::GuideCheckPressed);
        assert!(app.pending_key_check.is_none());
        let _task = app.update(Message::GuideInputChanged("ryuu-key".to_string()));
        let _task = app.update(Message::GuideCheckPressed);
        assert!(app.pending_key_check.is_some(), "check spawned");
        let _task = app.update(Message::KeyCheckFinished(Ryuu, KeyVerdict::Ok));
        assert_eq!(app.settings.ryuu_key(), None, "verified but not yet saved");
        let guide = app.key_guide_state.as_ref().unwrap();
        assert_eq!(guide.verified_key.as_deref(), Some("ryuu-key"));
        assert_eq!(
            guide.status.as_deref(),
            Some("Key verified. Click Done to save it.")
        );

        let _task = app.update(Message::GuideCheckPressed);
        assert_eq!(app.settings.ryuu_key().as_deref(), Some("ryuu-key"));
        assert_eq!(app.panel, Panel::None, "Done saves and closes");
    }

    #[test]
    fn guide_rejected_status_and_back_closes_at_start() {
        let mut app = home_app(|_| {});
        let _task = app.update(Message::OpenKeyGuide(Hubcap));
        let _task = app.update(Message::GuideBack);
        assert_eq!(
            app.panel,
            Panel::None,
            "Back at first step closes the guide"
        );

        let _task = app.update(Message::OpenKeyGuide(Hubcap));
        for _ in 0..4 {
            let _task = app.update(Message::GuideNext);
        }
        let _task = app.update(Message::GuideInputChanged("bad".to_string()));
        let _task = app.update(Message::GuideCheckPressed);
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Rejected));
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);
        let guide = app.key_guide_state.as_ref().unwrap();
        assert_eq!(guide.verified_key, None);
        assert_eq!(
            guide.status.as_deref(),
            Some("That key was not accepted. Check it and try again.")
        );
    }

    #[test]
    fn presence_toggle_syncs_lumacore_toml() {
        let root = steam_root();
        std::fs::write(root.join("steam.exe"), b"").unwrap();
        std::fs::write(root.join("steamclient64.dll"), b"").unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        let mut app = App::with_settings_for_test(settings, Some(root.clone()));

        // Default on; one flip writes show_presence = false.
        let _task = app.update(Message::ToggleFlipped(keys::ONLINEFIX_SHOW_PRESENCE));
        let toml = std::fs::read_to_string(root.join("lumacore.toml")).unwrap();
        assert!(toml.contains("show_presence = false"), "toml: {toml}");
        let _task = app.update(Message::ToggleFlipped(keys::ONLINEFIX_SHOW_PRESENCE));
        let toml = std::fs::read_to_string(root.join("lumacore.toml")).unwrap();
        assert!(toml.contains("show_presence = true"), "toml: {toml}");
    }

    #[test]
    fn provider_choice_get_key_opens_matching_guide() {
        // End-to-end kind duty: the choices screen's Get key focus stop
        // for Ryuu opens the Ryuu guide, not the generic scaffold.
        let mut app = home_app(|_| {});
        let result = SearchResult {
            app_id: "400".to_string(),
            name: "Portal".to_string(),
            drm: false,
        };
        let _task = app.update(Message::ProviderStarted(result));
        let _task = app.update(Message::AddGameFinished(
            ProviderKind::Free,
            Err(ProviderError::SourceEmpty),
        ));
        assert_eq!(app.screen, Screen::ProviderFlow);
        // Back, Ryuu choice, Ryuu Get key.
        for _ in 0..3 {
            let _task = app.update(Message::FocusNext);
        }
        assert_eq!(app.focus_target, Some(FocusTarget::ProviderGetKey(Ryuu)));
        let _task = app.update(Message::ActivateFocused);
        assert_eq!(app.panel, Panel::KeyGuide(Ryuu));
        assert_eq!(app.key_guide_state.as_ref().expect("guide open").kind, Ryuu);
    }

    #[test]
    fn settings_focus_ring_covers_toggles_and_key_rows() {
        let mut app = home_app(|_| {});
        let _task = app.update(Message::OpenPanel(Panel::Settings));
        let _task = app.update(Message::FocusNext);
        assert_eq!(app.focus_target, Some(FocusTarget::PanelClose));
        let _task = app.update(Message::FocusNext);
        assert_eq!(
            app.focus_target,
            Some(FocusTarget::SettingsToggle("auto_update_check"))
        );
        // The ring reaches the Hubcap key controls on the same panel.
        let mut seen_get_key = false;
        for _ in 0..20 {
            let _task = app.update(Message::FocusNext);
            if app.focus_target == Some(FocusTarget::SettingsGetKey(Hubcap)) {
                seen_get_key = true;
                break;
            }
        }
        assert!(seen_get_key, "tab order reaches Hubcap Get key");
    }

    #[test]
    fn second_check_refused_while_one_is_pending() {
        // Fix round 1: both starters refuse while any check is in
        // flight, so the single pending slot is never overwritten.
        let mut app = home_app(|_| {});
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "key-b".to_string()));
        let pending = app.pending_key_check.as_ref().expect("check B pending");
        assert_eq!(pending.kind, Hubcap);
        assert_eq!(pending.key, "key-b");
        assert!(app.settings_panel.hubcap.checking);

        // A second settings save is refused: slot and flags untouched.
        let _task = app.update(Message::SettingsKeySaved(Ryuu, "key-c".to_string()));
        let pending = app.pending_key_check.as_ref().unwrap();
        assert_eq!(pending.kind, Hubcap);
        assert_eq!(pending.key, "key-b");
        assert!(
            !app.settings_panel.ryuu.checking,
            "refused start sets no flag"
        );

        // The guide starter refuses too (guide state installed
        // directly: `open_guide` clears pending by design, which is
        // the close-side half of the same guard).
        app.panel = Panel::KeyGuide(Ryuu);
        app.key_guide_state = Some(crate::screens::key_guide::GuideState::new(Ryuu));
        let _task = app.update(Message::GuideInputChanged("key-a".to_string()));
        let _task = app.update(Message::GuideCheckPressed);
        let pending = app.pending_key_check.as_ref().unwrap();
        assert_eq!(pending.kind, Hubcap);
        assert_eq!(pending.key, "key-b");
        assert!(
            !app.key_guide_state.as_ref().unwrap().checking,
            "refused guide start sets no flag"
        );
        assert_eq!(app.settings.get_secret(keys::MORRENUS_KEY), None);

        // The original check still resolves and persists normally.
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));
        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("key-b")
        );
        assert!(!app.settings_panel.hubcap.checking);
    }

    #[test]
    fn stale_guide_verdict_after_close_never_persists_pending_key() {
        // Fix round 1 regression: guide check A → close guide →
        // settings save B → A's late Ok verdict must persist
        // neither A (abandoned) nor B (unchecked by that verdict),
        // and no checking flag may wedge.
        let mut app = home_app(|_| {});
        let _task = app.update(Message::OpenKeyGuide(Ryuu));
        for _ in 0..3 {
            let _task = app.update(Message::GuideNext);
        }
        let _task = app.update(Message::GuideInputChanged("key-a".to_string()));
        let _task = app.update(Message::GuideCheckPressed);
        assert_eq!(
            app.pending_key_check.as_ref().expect("check A pending").key,
            "key-a"
        );
        assert!(app.key_guide_state.as_ref().unwrap().checking);

        // Closing the guide abandons the in-flight check.
        let _task = app.update(Message::ClosePanel);
        assert_eq!(app.panel, Panel::None);
        assert!(app.key_guide_state.is_none());
        assert!(app.pending_key_check.is_none(), "close cleared the slot");

        // Settings save B registers in the freed slot.
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "key-b".to_string()));
        assert_eq!(app.pending_key_check.as_ref().unwrap().key, "key-b");
        assert!(app.settings_panel.hubcap.checking);

        // A's late verdict (Ryuu) lands while B is pending: dropped
        // as a mismatch — nothing persists, B stays pending, the
        // finished kind's flags are cleared.
        let _task = app.update(Message::KeyCheckFinished(Ryuu, KeyVerdict::Ok));
        assert_eq!(
            app.settings.ryuu_key(),
            None,
            "A was abandoned, never persisted"
        );
        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY),
            None,
            "B must not be persisted by A's verdict"
        );
        assert_eq!(
            app.pending_key_check.as_ref().expect("B still pending").key,
            "key-b"
        );
        assert!(!app.settings_panel.ryuu.checking, "finished kind unwedged");

        // B's own verdict persists B and clears its flag.
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));
        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("key-b")
        );
        assert!(!app.settings_panel.hubcap.checking);
        assert_eq!(app.settings.ryuu_key(), None);
    }

    #[test]
    fn save_failure_skips_sync_and_success_toast() {
        // Fix round 1: a failed settings save must not run the
        // credential sync or claim the key was saved.
        let root = steam_root();
        std::fs::write(root.join("steam.exe"), b"").unwrap();
        std::fs::write(root.join("steamclient64.dll"), b"").unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        // A directory where settings.bin belongs makes every save
        // fail at rename time (load tolerates it, warn-only).
        std::fs::create_dir(data_dir.path().join("settings.bin")).unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        let mut app = App::with_settings_for_test(settings, Some(root.clone()));

        let _task = app.update(Message::SettingsKeyInputChanged(Hubcap, "key".to_string()));
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "key".to_string()));
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));

        assert!(
            app.toasts.iter().any(|t| t.text.contains("Failed to save")),
            "failure toast expected: {:?}",
            app.toasts
        );
        assert!(
            !app.toasts.iter().any(|t| t.text.contains("key saved.")),
            "no success toast on save failure: {:?}",
            app.toasts
        );
        assert!(
            !root.join("lumacore/provider_credentials.dat").exists(),
            "credential sync skipped after failed save"
        );
        assert_eq!(
            app.settings_panel.hubcap.draft, "key",
            "draft retained for retry"
        );
        assert!(!app.settings_panel.hubcap.checking);
    }

    #[test]
    fn mask_backspace_first_edit_strips_bullets() {
        // Fix round 1: backspacing the shown mask as the first edit
        // leaves 9 bullets in the widget value; the draft must be
        // the (empty) suffix, not a bullet string that slips past
        // the exact-mask save guard into a spurious check.
        let mut app = home_app(|s| {
            s.set_secret(keys::MORRENUS_KEY, "saved-key");
        });
        let nine_bullets = "\u{2022}".repeat(9);
        let _task = app.update(Message::SettingsKeyInputChanged(Hubcap, nine_bullets));
        assert_eq!(app.settings_panel.hubcap.draft, "");

        let draft = app.settings_panel.hubcap.draft.clone();
        let _task = app.update(Message::SettingsKeySaved(Hubcap, draft));
        assert!(
            app.pending_key_check.is_none(),
            "empty draft after mask backspace spawns no check"
        );
    }

    #[test]
    fn stale_same_kind_check_stream_dropped_by_generation_guard() {
        // Fix round 2 regression (same-kind scenario): guide Ryuu
        // check A → guide closed → settings Ryuu B registers →
        // A's late Ryuu Ok must be dropped at the stream level by
        // the generation guard (Task 23's pattern), never reaching
        // `App::update` where kind alone would match B unchecked.
        use iced::futures::StreamExt;
        use std::sync::atomic::Ordering;

        let mut app = home_app(|_| {});
        let _task = app.update(Message::OpenKeyGuide(Ryuu));
        for _ in 0..3 {
            let _task = app.update(Message::GuideNext);
        }
        let _task = app.update(Message::GuideInputChanged("key-a".to_string()));
        // The returned check task is dropped unexecuted (no network);
        // registration itself is synchronous and in the handler.
        let _task = app.update(Message::GuideCheckPressed);
        assert_eq!(
            app.pending_key_check.as_ref().expect("check A pending").key,
            "key-a"
        );
        let captured_a = app.key_check_generation.load(Ordering::SeqCst);
        // A's stream exactly as `key_check_task` builds it.
        let mut stale_stream = Box::pin(crate::screens::provider_flow::generation_guard(
            iced::futures::stream::once(async { Message::KeyCheckFinished(Ryuu, KeyVerdict::Ok) }),
            app.key_check_generation.clone(),
            captured_a,
        ));

        // Guide closed (slot cleared, generation bumped), then the
        // settings Ryuu save B registers (generation bumped again).
        let _task = app.update(Message::ClosePanel);
        assert!(app.pending_key_check.is_none());
        let _task = app.update(Message::SettingsKeySaved(Ryuu, "key-b".to_string()));
        assert_eq!(app.pending_key_check.as_ref().unwrap().key, "key-b");
        assert!(app.settings_panel.ryuu.checking);
        assert_ne!(captured_a, app.key_check_generation.load(Ordering::SeqCst));

        // A's late verdict through its guarded stream: dropped
        // before `App::update`, so B is not persisted unchecked.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let landed: Vec<Message> = runtime.block_on(stale_stream.by_ref().collect());
        assert!(
            landed.is_empty(),
            "stale same-kind verdict dropped at stream level"
        );
        assert_eq!(
            app.settings.ryuu_key(),
            None,
            "B not persisted by A's verdict"
        );
        assert_eq!(
            app.pending_key_check.as_ref().expect("B still pending").key,
            "key-b"
        );

        // B's own verdict persists B only.
        let _task = app.update(Message::KeyCheckFinished(Ryuu, KeyVerdict::Ok));
        assert_eq!(app.settings.ryuu_key().as_deref(), Some("key-b"));
        assert!(!app.settings_panel.ryuu.checking);
    }

    #[test]
    fn empty_save_clears_mask_and_refocuses() {
        // Fix round 2: an empty/mask Save clears the mask display
        // (routing through the focus handler's clearing) so the
        // user faces an empty focused field, then focuses it.
        let mut app = home_app(|s| {
            s.set_secret(keys::MORRENUS_KEY, "saved-key");
        });
        assert_eq!(
            app.settings_panel.input_value(&app.settings, Hubcap),
            SAVED_KEY_MASK
        );
        let _task = app.update(Message::SettingsKeySaved(Hubcap, String::new()));
        assert_eq!(app.settings_panel.input_value(&app.settings, Hubcap), "");
        assert!(!app.settings_panel.hubcap.mask_active);
        assert_eq!(app.settings_key_focused, Some(Hubcap));
        assert!(
            app.pending_key_check.is_none(),
            "empty save spawns no check"
        );

        // The literal mask value takes the same path.
        let mut app = home_app(|s| {
            s.set_secret(keys::MORRENUS_KEY, "saved-key");
        });
        let _task = app.update(Message::SettingsKeySaved(
            Hubcap,
            SAVED_KEY_MASK.to_string(),
        ));
        assert_eq!(app.settings_panel.input_value(&app.settings, Hubcap), "");
        assert!(app.pending_key_check.is_none());
    }

    #[test]
    fn closing_panel_clears_abandoned_key_check_spinner() {
        let mut app = home_app(|_| {});
        let _task = app.update(Message::OpenPanel(Panel::Settings));
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "key".to_string()));
        assert!(app.settings_panel.hubcap.checking);

        let _task = app.update(Message::ClosePanel);
        assert!(!app.settings_panel.hubcap.checking, "spinner must unwedge");
        assert!(app.pending_key_check.is_none());

        let _task = app.update(Message::OpenPanel(Panel::Settings));
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "second".to_string()));
        assert!(app.settings_panel.hubcap.checking, "new save registers");
        assert_eq!(
            app.pending_key_check.as_ref().map(|p| p.key.as_str()),
            Some("second")
        );
    }

    #[test]
    fn late_ok_does_not_clobber_draft_edited_during_check() {
        let mut app = home_app(|_| {});
        let _task = app.update(Message::SettingsKeyInputChanged(
            Hubcap,
            "key-a".to_string(),
        ));
        let _task = app.update(Message::SettingsKeySaved(Hubcap, "key-a".to_string()));
        let _task = app.update(Message::SettingsKeyInputChanged(
            Hubcap,
            "key-b".to_string(),
        ));
        let _task = app.update(Message::KeyCheckFinished(Hubcap, KeyVerdict::Ok));

        assert_eq!(
            app.settings.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("key-a")
        );
        assert_eq!(app.settings_panel.hubcap.draft, "key-b");
        assert!(!app.settings_panel.hubcap.mask_active);
    }

    #[test]
    fn toggle_save_failure_toasts_and_reverts_display() {
        let data_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(data_dir.path().join("settings.bin")).unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        let mut app = App::with_settings_for_test(settings, Some(steam_root()));
        let defs = toggle_defs();
        let def = def_for(&defs, "auto_update_check");
        let before = displayed_on(&app.settings, def);

        let _task = app.update(Message::ToggleFlipped(def.key));

        assert!(
            app.toasts.iter().any(|t| t.text.contains("Failed to save")),
            "failure toast expected: {:?}",
            app.toasts
        );
        assert_eq!(displayed_on(&app.settings, def), before);
    }
}
