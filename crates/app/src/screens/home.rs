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

//! Home / search screen: the Simple UI shell from `index.html` +
//! `simple.css`, with behaviour transliterated from `simple.js`
//! (`runSearch`/`renderResults`/`refreshInstalledGames` and the
//! remove-from-search page/confirm pair).
//!
//! Layout deviations forced by iced, recorded in the task report:
//! native scrolling replaces the JS rAF wheel easing, the bottom-only row
//! separators are 1 px containers (iced borders are uniform), the
//! dropdown flows under the field instead of overlapping its
//! bottom 16 px (iced's Stack diff would recreate the input
//! state; see `search_field`), and the `:focus-visible` ring is a
//! tracked border (iced buttons expose no focused style status;
//! see `focus_ring`).

use crate::cover;
use crate::screens::DISCORD_URL;
use crate::screens::fixes as fixes_screen;
use crate::screens::key_guide;
use crate::screens::library as library_screen;
use crate::screens::lumacore_gate as lumacore_gate_screen;
use crate::screens::provider_flow;
use crate::screens::settings_screen;
use crate::state::{App, FocusTarget, Message, Panel, RemoveFlow, RemoveStage, Screen, SearchKind};
use crate::theme;
use iced::widget::image::Handle as ImageHandle;
use iced::widget::{
    Space, button, column, container, image, mouse_area, row, scrollable, stack, svg, text,
    text_input,
};
use iced::{Alignment, Color, Element, Font, Length, Padding, Task};
use neomidra_core::library::{InstalledInfo, installed_games_for};
use neomidra_core::remove::{RemoveMode, delete_game};
use neomidra_core::settings::keys;
use neomidra_core::steam_path;
use neomidra_providers::steam_search::{SearchResult, resolve_app_id, search};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Debounce between the last keystroke and the search (`simple.js`
/// input handler: `setTimeout(..., 120)`).
const SEARCH_DEBOUNCE: Duration = Duration::from_millis(120);
/// How long a search may run before the dropdown reports
/// "Steam did not respond. Try again." (`runSearch`'s 30 s timer).
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Result cap for the suggestions path (`search_suggestions(query,
/// limit=10)` in the bridge).
const SEARCH_LIMIT: usize = 10;
/// The shell column width (`width: min(640px, 100%)`).
pub(crate) const SHELL_WIDTH: f32 = 640.0;
/// Dropdown cap height (`max-height: min(52vh, 460px)`); the vh half
/// comes from the tracked window size (see `dropdown_cap`).
const DROPDOWN_MAX_HEIGHT: f32 = 460.0;
/// Whether `query` takes the resolve path first: digits only, at most
/// 10 of them, trimmed — the guard in Python's
/// `_appid_search_result` (`query.isdigit() and len(query) <= 10`).
pub(crate) fn is_numeric_app_id_query(query: &str) -> bool {
    let query = query.trim();
    !query.is_empty() && query.len() <= 10 && query.bytes().all(|b| b.is_ascii_digit())
}

/// The path a search for `query` selects first (see [`SearchKind`]).
pub(crate) fn search_kind_for(query: &str) -> SearchKind {
    if is_numeric_app_id_query(query) {
        SearchKind::Resolve
    } else {
        SearchKind::Suggestions
    }
}

fn hide_store_images(app: &App) -> bool {
    app.settings.get_bool(keys::HIDE_STORE_IMAGES, false)
}

// ── Message handling ────────────────────────────────────────────────

/// `input` event in `simple.js`: re-arm the 120 ms timer with the
/// current value. The tagged sleep's result is discarded when the
/// query has moved on by the time it lands.
pub(crate) fn query_changed(app: &mut App, value: String) -> Task<Message> {
    app.home.query = value.clone();
    // Text only arrives here from the input itself, so the box owns
    // the keyboard right now (0.14 text inputs have no focus
    // callbacks to tell us; clicks set the same flag via mouse_area).
    app.search_input_focused = true;
    // Every keystroke starts a new search generation; debounce,
    // finish, and timeout messages from older ones are dropped,
    // mirroring Python clearing its timers per search.
    app.home.search_generation += 1;
    let generation = app.home.search_generation;
    Task::perform(
        async move {
            tokio::time::sleep(SEARCH_DEBOUNCE).await;
            (generation, value)
        },
        |(generation, value)| Message::SearchDebounceElapsed(generation, value),
    )
}

/// The debounce fired (`runSearch` in `simple.js`): empty queries
/// clear and close; otherwise the dropdown opens on the loading row,
/// the 30 s deadline arms, and the search + timeout tasks spawn.
pub(crate) fn debounce_elapsed(app: &mut App, generation: u64, tag: String) -> Task<Message> {
    if generation != app.home.search_generation || tag.trim() != app.home.query.trim() {
        tracing::debug!(
            "home search: dropping stale debounce (generation {generation} != current {})",
            app.home.search_generation
        );
        return Task::none();
    }
    let query = tag.trim().to_string();
    if query.is_empty() {
        app.home.results.clear();
        app.home.searching = false;
        app.home.timed_out = false;
        app.home.search_deadline = None;
        app.home.dropdown_open = false;
        app.home.clicked_app_id = None;
        return Task::none();
    }
    app.home.results.clear();
    app.home.searching = true;
    app.home.timed_out = false;
    app.home.dropdown_open = true;
    app.home.clicked_app_id = None;
    app.home.search_deadline = Some(std::time::Instant::now() + SEARCH_TIMEOUT);
    app.home.last_search_kind = Some(search_kind_for(&query));
    // The rows the ring pointed at are being replaced.
    if matches!(
        app.focus_target,
        Some(FocusTarget::ResultRow(_) | FocusTarget::SearchRemove(_))
    ) {
        app.focus_target = None;
    }

    let metadata = app.metadata.clone();
    let search_query = query.clone();
    let search_task = Task::perform(
        async move {
            let results = run_search_query(&search_query, metadata).await;
            (generation, search_query, results)
        },
        |(generation, query, results)| Message::SearchFinished(generation, query, results),
    );
    let timeout_task = Task::perform(
        async move {
            tokio::time::sleep(SEARCH_TIMEOUT).await;
            (generation, query)
        },
        |(generation, query)| Message::SearchTimedOut(generation, query),
    );
    Task::batch([search_task, timeout_task])
}

/// The bridge composition from `_bridge_simple_search`: numeric
/// queries resolve first; an empty resolution (or any non-numeric
/// query) falls through to suggestions, capped at 10.
async fn run_search_query(
    query: &str,
    metadata: Arc<neomidra_providers::datasets::Metadata>,
) -> Vec<SearchResult> {
    let http = cover::shared_client();
    if is_numeric_app_id_query(query) {
        let resolved = resolve_app_id(&http, &metadata, query).await;
        if !resolved.is_empty() {
            return resolved;
        }
    }
    search(&http, &metadata, query, SEARCH_LIMIT).await
}

/// `renderResults` in `simple.js`: answers tagged for a superseded
/// query are dropped; a matching answer replaces the rows, stops the
/// loading row and the timeout, then kicks off the installed-games
/// refresh and the covers.
pub(crate) fn search_finished(
    app: &mut App,
    generation: u64,
    tag: String,
    results: Vec<SearchResult>,
) -> Task<Message> {
    if generation != app.home.search_generation
        || tag.trim() != app.home.query.trim()
        || app.home.query.trim().is_empty()
    {
        tracing::debug!(
            "home search: dropping stale results (generation {generation} != current {}, {} result(s) discarded)",
            app.home.search_generation,
            results.len()
        );
        return Task::none();
    }
    app.home.searching = false;
    app.home.timed_out = false;
    app.home.search_deadline = None;
    app.home.results = results;
    app.home.dropdown_open = true;
    app.home.clicked_app_id = None;

    let mut tasks = Task::none();
    // `refreshInstalledGames`: one refresh at a time; the completion
    // re-renders the rows with Remove buttons (state-driven here).
    if !app.home.results.is_empty()
        && !app.home.installed_pending
        && let Some(root) = app.steam_path.clone()
    {
        app.home.installed_pending = true;
        let ids: Vec<String> = app
            .home
            .results
            .iter()
            .map(|result| result.app_id.clone())
            .collect();
        tasks = tasks.chain(Task::perform(
            async move {
                let paths = steam_path::libraries(&root);
                installed_games_for(&paths, &ids)
            },
            Message::InstalledLoaded,
        ));
    }
    // Covers per row, deduped against the cache and in-flight fetches;
    // skipped entirely when store images are hidden.
    if !hide_store_images(app) {
        let mut cover_tasks = Vec::new();
        for result in &app.home.results {
            if app.covers.contains_key(&result.app_id)
                || app.covers_pending.contains(&result.app_id)
            {
                continue;
            }
            app.covers_pending.insert(result.app_id.clone());
            let app_id = result.app_id.clone();
            cover_tasks.push(Task::perform(
                async move {
                    let bytes = cover::fetch_cover(&app_id).await;
                    (app_id, bytes)
                },
                |(app_id, bytes)| Message::CoverLoaded(app_id, bytes),
            ));
        }
        tasks = tasks.chain(Task::batch(cover_tasks));
    }
    tasks
}

/// The 30 s timer in `runSearch`: only the live query's timeout
/// lands; the dropdown stays open on the timeout copy.
pub(crate) fn search_timed_out(app: &mut App, generation: u64, tag: String) -> Task<Message> {
    if generation != app.home.search_generation
        || tag.trim() != app.home.query.trim()
        || !app.home.searching
    {
        tracing::debug!(
            "home search: dropping stale timeout (generation {generation} != current {})",
            app.home.search_generation
        );
        return Task::none();
    }
    app.home.searching = false;
    app.home.timed_out = true;
    app.home.search_deadline = None;
    Task::none()
}

/// `refreshInstalledGames`' callback: keep the entries that are
/// installed or managed, drop the rest.
pub(crate) fn installed_loaded(
    app: &mut App,
    map: HashMap<String, InstalledInfo>,
) -> Task<Message> {
    app.home.installed_pending = false;
    for (app_id, info) in map {
        if info.installed || info.managed {
            app.home.installed.insert(app_id, info);
        } else {
            app.home.installed.remove(&app_id);
        }
    }
    Task::none()
}

/// A cover fetch landed: cache successes as image handles; failures
/// only clear the pending mark, so the tile stays empty (and the
/// next search retries, like the JS redraw re-requesting the chain).
pub(crate) fn cover_loaded(
    app: &mut App,
    app_id: String,
    result: Result<Vec<u8>, ()>,
) -> Task<Message> {
    app.covers_pending.remove(&app_id);
    if let Ok(bytes) = result {
        app.covers.insert(app_id, ImageHandle::from_bytes(bytes));
    }
    Task::none()
}

/// Row click in `renderResults`: the row's spinner shows while the
/// provider flow starts. The click hands off through
/// `ProviderStarted` (Task 23 consumes `pending_search_result`
/// there), mirroring the JS 100 ms spinner pause before
/// `beginProviderFlow`.
pub(crate) fn result_clicked(app: &mut App, result: SearchResult) -> Task<Message> {
    app.home.clicked_app_id = Some(result.app_id.clone());
    app.home.pending_search_result = Some(result.clone());
    app.home.dropdown_open = false;
    app.focus_target = None;
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    app.guide_key_focused = false;
    app.screen = Screen::ProviderFlow;
    Task::done(Message::ProviderStarted(result))
}

/// Row Remove button (`stopPropagation` + `showRemovePage`): capture
/// the game and its installed path, open the mode page.
pub(crate) fn remove_from_search(app: &mut App, app_id: String) -> Task<Message> {
    let path = app
        .home
        .installed
        .get(&app_id)
        .map(|info| info.path.clone())
        .unwrap_or_default();
    let name = app
        .home
        .results
        .iter()
        .find(|result| result.app_id == app_id)
        .map(|result| result.name.clone())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("App {app_id}"));
    app.home.remove = Some(RemoveFlow {
        app_id,
        name,
        path,
        stage: RemoveStage::ModeChoice,
    });
    // The dropdown stays open underneath (Python never closes it on
    // provider-flow open/close), so returning Home shows the rows
    // again; only the focus ring moves with the screen change.
    app.focus_target = None;
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    app.guide_key_focused = false;
    app.screen = Screen::ProviderFlow;
    Task::none()
}

/// Mode choice clicked: advance to that mode's confirm page.
pub(crate) fn remove_mode_chosen(app: &mut App, mode: RemoveMode) -> Task<Message> {
    if let Some(flow) = &mut app.home.remove {
        flow.stage = RemoveStage::Confirm(mode);
    }
    Task::none()
}

/// Head Back button (and Esc on either stage): close the whole
/// flow. Python's provider Back runs `goBackScreen`, whose stack is
/// empty here, so it lands in `closeProviderFlow` — both stages end
/// at Home, unlike the confirm page's Cancel (fix round 1).
pub(crate) fn remove_back(app: &mut App) -> Task<Message> {
    app.home.remove = None;
    app.focus_target = None;
    app.screen = Screen::Home;
    Task::none()
}

/// Cancel buttons: on the confirm page, back to the mode page; on
/// the mode page, close the flow. Mirrors the two Cancel handlers in
/// `showRemoveConfirm`/`showRemovePage` (`simple.js:823-825` sends
/// the confirm Cancel back to `showRemovePage`, not home).
pub(crate) fn remove_cancelled(app: &mut App) -> Task<Message> {
    match app.home.remove.as_ref().map(|flow| flow.stage) {
        Some(RemoveStage::Confirm(_)) => {
            if let Some(flow) = &mut app.home.remove {
                flow.stage = RemoveStage::ModeChoice;
            }
            Task::none()
        }
        Some(RemoveStage::ModeChoice) => remove_back(app),
        None => Task::none(),
    }
}

/// "Yes, remove it": drop the installed entry and close the flow at
/// once (like the JS yes handler), and run the deletion in a task.
pub(crate) fn remove_confirmed(app: &mut App) -> Task<Message> {
    let Some(flow) = app.home.remove.take() else {
        return Task::none();
    };
    let RemoveStage::Confirm(mode) = flow.stage else {
        // Confirmation only exists on the confirm page; put the flow
        // back untouched.
        app.home.remove = Some(flow);
        return Task::none();
    };
    app.home.installed.remove(&flow.app_id);
    app.focus_target = None;
    app.screen = Screen::Home;
    // No Steam path (first-run state): bail with a warning instead
    // of running the deletion against an empty path. The flow still
    // closes and the installed entry is dropped, like the JS yes
    // handler, which never waits on the bridge result.
    let Some(steam_root) = app.steam_path.clone() else {
        tracing::warn!(
            "remove from search aborted for {}: no Steam path resolved",
            flow.app_id
        );
        return Task::none();
    };
    Task::perform(
        async move {
            perform_delete(&steam_root, &flow.app_id, &flow.path, mode);
        },
        |()| Message::RemoveFinished,
    )
}

/// The deletion itself, shared by the confirm task and the tests.
/// Errors are logged; the Python bridge's result is ignored by the
/// UI the same way.
pub(crate) fn perform_delete(steam_path: &Path, app_id: &str, game_path: &Path, mode: RemoveMode) {
    if let Err(err) = delete_game(steam_path, app_id, game_path, mode) {
        tracing::warn!("remove from search failed for {app_id}: {err}");
    }
}

/// Esc chain: the remove flow's Back button first (closes the
/// whole flow from either stage, unlike the confirm Cancel), then
/// the provider flow's Back (`goBackScreen`), then the dropdown,
/// then the open panel. The flows outrank the dropdown because the
/// dropdown intentionally stays open beneath the remove flow
/// (fix round 1, ruling 5) — Python's literal handler would spend
/// the first Esc on that invisible dropdown; the ruling mandates
/// the one-press step-back instead.
pub(crate) fn escape_pressed(app: &mut App) -> Task<Message> {
    if app.home.remove.is_some() {
        return remove_back(app);
    }
    if matches!(app.panel, Panel::KeyGuide(_)) {
        return key_guide::guide_back(app);
    }
    if app.panel == Panel::Settings {
        app.panel = Panel::None;
        app.settings_key_focused = None;
        settings_screen::clear_pending_check(app);
        return Task::none();
    }
    if app.panel == Panel::Library {
        // Esc clicks the visible Back button, which closes the panel
        // from every library sub-page (Python's `bindBack`).
        app.panel = Panel::None;
        library_screen::panel_closed(app);
        return Task::none();
    }
    if app.panel == Panel::Fixes {
        // Esc clicks the visible Back button: mid-flow it cancels and
        // returns to the list, on the list it closes the panel
        // (Python's `bindBack` in `fixes.js`).
        return fixes_screen::back_pressed(app);
    }
    if app.provider.is_some() {
        return provider_flow::provider_back(app);
    }
    if app.home.dropdown_open {
        app.home.dropdown_open = false;
        return Task::none();
    }
    if app.panel != Panel::None {
        app.panel = Panel::None;
    }
    Task::none()
}

// ── Keyboard focus ring ────────────────────────────────────────────
// iced 0.14 buttons carry no focus state in their style status, so
// Tab order and the 2 px accent ring (`.simple-*:focus-visible`) are
// tracked in `App.focus_target`. The search input keeps its real
// widget focus in sync via focus operations, so typing, Tab, and
// Enter/Space behave like the browser's: Space types in the box,
// activates a ringed row/button elsewhere.

/// The search input's widget id (shared by the view and focus ops).
fn search_input_id() -> iced::widget::Id {
    iced::widget::Id::new("simple-search-input")
}

/// Focusable elements in DOM order for the current screen, mirroring
/// Python's tab order (hidden dropdown rows are not focusable).
fn focus_targets(app: &App) -> Vec<FocusTarget> {
    match app.panel {
        Panel::Settings => return settings_screen::focus_targets(app),
        Panel::KeyGuide(_) => return key_guide::focus_targets(app),
        Panel::Library => return library_screen::focus_targets(app),
        Panel::Fixes => return fixes_screen::focus_targets(app),
        Panel::Lumacore => return lumacore_gate_screen::focus_targets(app),
        Panel::None => {}
    }
    match app.screen {
        Screen::Home => {
            // The update notice bar sits above the body; its buttons
            // lead the tab order while it is showing.
            let mut targets = Vec::new();
            if app.lumacore.update_notice.is_some() {
                targets.push(FocusTarget::UpdateNoticeOpen);
                targets.push(FocusTarget::UpdateNoticeDismiss);
            }
            // The LumaCore gate swaps the search field for the setup
            // action until a check confirms LumaCore is installed.
            if app.lumacore.setup_visible() {
                targets.push(FocusTarget::LumacoreSetup);
            } else if app.lumacore.search_visible() {
                targets.push(FocusTarget::SearchInput);
            }
            if app.lumacore.search_visible() && app.home.dropdown_open {
                for result in &app.home.results {
                    targets.push(FocusTarget::ResultRow(result.app_id.clone()));
                    let removable = app
                        .home
                        .installed
                        .get(&result.app_id)
                        .is_some_and(|info| info.installed || info.managed);
                    if removable {
                        targets.push(FocusTarget::SearchRemove(result.app_id.clone()));
                    }
                }
            }
            targets.extend([
                FocusTarget::CornerDiscord,
                FocusTarget::CornerLibrary,
                FocusTarget::CornerFixes,
                FocusTarget::CornerSettings,
            ]);
            targets
        }
        Screen::ProviderFlow => {
            if app.provider.is_some() {
                return provider_flow::focus_targets(app);
            }
            let Some(flow) = &app.home.remove else {
                return Vec::new();
            };
            match flow.stage {
                RemoveStage::ModeChoice => vec![
                    FocusTarget::RemoveBack,
                    FocusTarget::RemoveChoice(RemoveMode::Full),
                    FocusTarget::RemoveChoice(RemoveMode::AppList),
                    FocusTarget::RemoveCancel,
                ],
                RemoveStage::Confirm(_) => vec![
                    FocusTarget::RemoveBack,
                    FocusTarget::RemoveYes,
                    FocusTarget::RemoveCancel,
                ],
            }
        }
        Screen::FirstRun => Vec::new(),
    }
}

/// Tab / Shift+Tab: move the ring, keeping the search input's real
/// widget focus in sync (focus op when landing on it, unfocus op
/// when the ring leaves it while it owns the keyboard).
pub(crate) fn focus_step(app: &mut App, forward: bool) -> Task<Message> {
    let targets = focus_targets(app);
    if targets.is_empty() {
        app.focus_target = None;
        return Task::none();
    }
    // A mouse-clicked input counts as the current stop even if the
    // ring was never engaged.
    let current = app
        .focus_target
        .clone()
        .or(if app.search_input_focused {
            Some(FocusTarget::SearchInput)
        } else if app.provider_key_focused {
            Some(FocusTarget::ProviderKeyInput)
        } else {
            None
        })
        .or(app.settings_key_focused.map(FocusTarget::SettingsKeyInput))
        .or(if app.guide_key_focused {
            Some(FocusTarget::GuideKeyInput)
        } else {
            None
        });
    let index = current
        .as_ref()
        .and_then(|current| targets.iter().position(|target| target == current));
    let next_index = match (index, forward) {
        (Some(i), true) => (i + 1) % targets.len(),
        (Some(i), false) => (i + targets.len() - 1) % targets.len(),
        (None, true) => 0,
        (None, false) => targets.len() - 1,
    };
    let target = targets[next_index].clone();
    // Keep the tracked input-focus flags in sync with the op we are
    // about to issue (0.14 text inputs expose no focus callbacks;
    // mouse clicks on the fields set the flags via their focus
    // messages). Two text inputs exist over the app's life: the
    // search box and the provider key prompt.
    let entering_search = target == FocusTarget::SearchInput;
    let entering_key = target == FocusTarget::ProviderKeyInput;
    let entering_settings = match &target {
        FocusTarget::SettingsKeyInput(kind) => Some(*kind),
        _ => None,
    };
    let entering_guide = target == FocusTarget::GuideKeyInput;
    let entering_input =
        entering_search || entering_key || entering_settings.is_some() || entering_guide;
    let leaving_input = !entering_input
        && (app.search_input_focused
            || app.provider_key_focused
            || app.settings_key_focused.is_some()
            || app.guide_key_focused);
    app.focus_target = Some(target.clone());
    app.search_input_focused = entering_search;
    app.provider_key_focused = entering_key;
    app.settings_key_focused = entering_settings;
    app.guide_key_focused = entering_guide;
    if let Some(kind) = entering_settings {
        // Tab focus clears a shown mask, like the JS focus handler.
        let _task = settings_screen::settings_key_input_focus_changed(app, kind, true);
    }
    if entering_search {
        iced::advanced::widget::operate(iced::advanced::widget::operation::focusable::focus::<()>(
            search_input_id(),
        ))
        .map(|_| Message::FocusOperationDone)
    } else if entering_key {
        iced::advanced::widget::operate(iced::advanced::widget::operation::focusable::focus::<()>(
            provider_flow::key_input_id(),
        ))
        .map(|_| Message::FocusOperationDone)
    } else if let Some(kind) = entering_settings {
        iced::advanced::widget::operate(iced::advanced::widget::operation::focusable::focus::<()>(
            settings_screen::settings_key_input_id(kind),
        ))
        .map(|_| Message::FocusOperationDone)
    } else if entering_guide {
        iced::advanced::widget::operate(iced::advanced::widget::operation::focusable::focus::<()>(
            key_guide::guide_input_id(),
        ))
        .map(|_| Message::FocusOperationDone)
    } else if leaving_input {
        iced::advanced::widget::operate(
            iced::advanced::widget::operation::focusable::unfocus::<()>(),
        )
        .map(|_| Message::FocusOperationDone)
    } else {
        Task::none()
    }
}

/// Enter/Space on the ringed element (`row.click()` in `simple.js`).
/// No-ops while the search box owns the keyboard (typing wins) and
/// on the input target itself.
pub(crate) fn activate_focused(app: &mut App) -> Task<Message> {
    if app.search_input_focused
        || app.provider_key_focused
        || app.settings_key_focused.is_some()
        || app.guide_key_focused
    {
        return Task::none();
    }
    let Some(target) = app.focus_target.clone() else {
        return Task::none();
    };
    match target {
        FocusTarget::SearchInput => Task::none(),
        FocusTarget::ResultRow(app_id) => match app
            .home
            .results
            .iter()
            .find(|result| result.app_id == app_id)
            .cloned()
        {
            Some(result) => result_clicked(app, result),
            None => Task::none(),
        },
        FocusTarget::SearchRemove(app_id) => remove_from_search(app, app_id),
        FocusTarget::CornerDiscord => open_url(DISCORD_URL),
        FocusTarget::CornerLibrary => library_screen::opened(app),
        FocusTarget::CornerFixes => fixes_screen::opened(app),
        FocusTarget::CornerSettings => {
            app.panel = Panel::Settings;
            Task::none()
        }
        FocusTarget::RemoveBack => remove_back(app),
        FocusTarget::RemoveChoice(mode) => remove_mode_chosen(app, mode),
        FocusTarget::RemoveYes => remove_confirmed(app),
        FocusTarget::RemoveCancel => remove_cancelled(app),
        FocusTarget::ProviderBack => provider_flow::provider_back(app),
        FocusTarget::DrmContinue => provider_flow::provider_continue(app),
        FocusTarget::ProviderCancel => provider_flow::close_flow(app),
        FocusTarget::ProviderChoice(kind) => provider_flow::provider_chosen(app, kind),
        FocusTarget::ProviderGetKey(kind) => key_guide::open_guide(app, kind),
        FocusTarget::ProviderKeyInput => Task::none(),
        FocusTarget::ProviderKeySave => {
            let draft = app
                .provider
                .as_ref()
                .map(|flow| flow.key_draft.clone())
                .unwrap_or_default();
            provider_flow::key_saved(app, draft)
        }
        FocusTarget::ProviderKeySkip => provider_flow::advance_provider(app),
        FocusTarget::NotFoundTry => provider_flow::advance_provider(app),
        FocusTarget::ReadyOpenSteam => provider_flow::open_steam_install(app),
        FocusTarget::SettingsToggle(key) => settings_screen::toggle_flipped(app, key),
        FocusTarget::SettingsKeyInput(_) => Task::none(),
        FocusTarget::SettingsKeySave(kind) => {
            let draft = app
                .settings_panel
                .input_value(&app.settings, kind)
                .to_string();
            settings_screen::settings_key_saved(app, kind, draft)
        }
        FocusTarget::SettingsKeyRemove(kind) => settings_screen::provider_key_removed(app, kind),
        FocusTarget::SettingsGetKey(kind) => key_guide::open_guide(app, kind),
        FocusTarget::GuideHeaderBack => key_guide::guide_back(app),
        FocusTarget::GuideOpen(url) => open_url(url),
        FocusTarget::GuideKeyInput => Task::none(),
        FocusTarget::GuideCheckBtn => key_guide::guide_check_pressed(app),
        FocusTarget::GuideNextBtn => key_guide::guide_next(app),
        FocusTarget::GuideCancelBtn => {
            app.panel = Panel::None;
            app.key_guide_state = None;
            app.guide_key_focused = false;
            settings_screen::clear_pending_check(app);
            Task::none()
        }
        FocusTarget::LibraryOnlineFix(app_id) => library_screen::online_fix_clicked(app, app_id),
        FocusTarget::LibraryInstall(app_id) => library_screen::install_in_steam(app, &app_id),
        FocusTarget::LibraryPlay(app_id) => library_screen::play_game(app, &app_id),
        FocusTarget::LibraryRemove(app_id) => library_screen::remove_from_library(app, app_id),
        FocusTarget::LibraryRemoveChoice(mode) => library_screen::remove_mode_picked(app, mode),
        FocusTarget::LibraryRemoveYes => library_screen::remove_confirmed(app),
        FocusTarget::LibraryOnlineFixConfirm => {
            let app_id = app
                .library
                .pending
                .as_ref()
                .map(|game| game.app_id.clone())
                .unwrap_or_default();
            library_screen::online_fix_steam_close_confirmed(app, app_id)
        }
        FocusTarget::LibraryCancel => library_screen::cancel_pressed(app),
        FocusTarget::FixesRow(app_id) => fixes_screen::game_clicked(app, app_id),
        FocusTarget::FixesDiscord => open_url(DISCORD_URL),
        FocusTarget::FixesOpenSteam => fixes_screen::open_steam_clicked(app),
        FocusTarget::FixesOpenPage => fixes_screen::open_page_clicked(app),
        FocusTarget::FixesPickFile => fixes_screen::pick_file_clicked(app),
        FocusTarget::FixesCancel => fixes_screen::cancel_clicked(app),
        FocusTarget::FixesStartGame => fixes_screen::start_game_clicked(app),
        FocusTarget::FixesBackToGames => fixes_screen::back_pressed(app),
        FocusTarget::LumacoreSetup => {
            app.panel = Panel::Lumacore;
            Task::none()
        }
        FocusTarget::LumacoreFaq(index) => lumacore_gate_screen::faq_toggled(app, index),
        FocusTarget::LumacoreInstall => lumacore_gate_screen::install_clicked(app),
        FocusTarget::LumacoreCancel => Task::done(Message::ClosePanel),
        FocusTarget::UpdateNoticeOpen => match app.lumacore.update_notice.clone() {
            Some(notice) => open_url(&notice.url),
            None => Task::none(),
        },
        FocusTarget::UpdateNoticeDismiss => lumacore_gate_screen::notice_dismissed(app),
        FocusTarget::PanelClose => {
            if app.panel == Panel::Fixes {
                // The fixes head Back is `bindBack`, not a plain close:
                // mid-flow it cancels and returns to the list.
                return fixes_screen::back_pressed(app);
            }
            app.panel = Panel::None;
            app.key_guide_state = None;
            app.guide_key_focused = false;
            app.settings_key_focused = None;
            settings_screen::clear_pending_check(app);
            library_screen::panel_closed(app);
            fixes_screen::panel_closed(app);
            Task::none()
        }
    }
}

/// Open a URL in the default browser (the Discord corner button's
/// `Bridge.call('open_url', ...)`). Windows-only v1: `cmd /C start`.
pub(crate) fn open_url(url: &str) -> Task<Message> {
    match std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn()
    {
        Ok(_) => {}
        Err(err) => tracing::warn!("failed to open {url}: {err}"),
    }
    Task::none()
}

// ── Icons ───────────────────────────────────────────────────────────
// Stroke/fill colours are baked in (the palette's muted token): iced's
// svg widget has no per-instance tint in this build, so the muted
// look is baked and the CSS hover-accent shift is the only casualty.

const SEARCH_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><circle cx='11' cy='11' r='7'/><path d='M20 20l-4-4'/></svg>";
const DISCORD_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='#98a4ac'><path d='M20.32 4.37a19.8 19.8 0 00-4.89-1.52.07.07 0 00-.08.04c-.21.38-.44.87-.61 1.25a18.3 18.3 0 00-5.49 0 12.6 12.6 0 00-.61-1.25.08.08 0 00-.08-.04 19.7 19.7 0 00-4.89 1.52.07.07 0 00-.08-.04C.53 9.05-.32 13.58.1 18.06a.08.08 0 00.03.06 19.9 19.9 0 006 3.03.08.08 0 00.08-.03c.46-.63.87-1.3 1.23-1.99a.08.08 0 00-.04-.11c-.65-.25-1.28-.55-1.88-.89a.08.08 0 01-.01-.13c.13-.09.25-.19.37-.29a.07.07 0 01.08-.01 14.2 14.2 0 0012.06 0 .07.07 0 01.08.01c.12.1.24.2.37.29a.08.08 0 01-.01.13c-.6.35-1.22.64-1.87.89a.08.08 0 00-.04.11c.36.7.77 1.36 1.22 1.99a.08.08 0 00.09.03 19.8 19.8 0 006-3.03.08.08 0 00.03-.06c.5-5.18-.84-9.68-3.55-13.66a.06.06 0 00-.03-.03zM8.02 15.33c-1.18 0-2.16-1.09-2.16-2.42s.96-2.42 2.16-2.42c1.21 0 2.18 1.1 2.16 2.42 0 1.33-.96 2.42-2.16 2.42zm7.97 0c-1.18 0-2.15-1.09-2.15-2.42s.95-2.42 2.15-2.42c1.21 0 2.18 1.1 2.16 2.42 0 1.33-.95 2.42-2.16 2.42z'/></svg>";
const LIBRARY_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.5'><path d='M4 4v16M8 7v13M12 4v16M16 6l4 14'/></svg>";
const FIXES_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.5'><path d='M14.7 6.3a1 1 0 000 1.4l1.6 1.6a1 1 0 001.4 0l3.77-3.77a6 6 0 01-7.94 7.94l-6.91 6.91a2.12 2.12 0 01-3-3l6.91-6.91a6 6 0 017.94-7.94l-3.76 3.76z'/></svg>";
const SETTINGS_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.5' stroke-linecap='round' stroke-linejoin='round'><circle cx='12' cy='12' r='3'/><path d='M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 01-2.83 2.83l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 01-4 0v-.09A1.65 1.65 0 009 19.4a1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 01-2.83-2.83l.06-.06A1.65 1.65 0 004.6 15a1.65 1.65 0 00-1.51-1H3a2 2 0 010-4h.09A1.65 1.65 0 004.6 9a1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 012.83-2.83l.06.06A1.65 1.65 0 009 4.68a1.65 1.65 0 001-1.51V3a2 2 0 014 0v.09a1.65 1.65 0 001 1.51 1.65 1.65 0 001.82-.33l.06-.06a2 2 0 012.83 2.83l-.06.06A1.65 1.65 0 0019.4 9a1.65 1.65 0 001.51 1H21a2 2 0 010 4h-.09a1.65 1.65 0 00-1.51 1z'/></svg>";
const TRASH_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M4 7h16M9 7V4h6v3M6 7l1 14h10l1-14'/></svg>";
const LINK_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M10 13a5 5 0 007.54.54l3-3a5 5 0 00-7.07-7.07l-1.72 1.71'/><path d='M14 11a5 5 0 00-7.54-.54l-3 3a5 5 0 007.07 7.07l1.71-1.71'/></svg>";
const CHEVRON_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M9 6l6 6-6 6'/></svg>";
const BACK_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.8' stroke-linecap='round' stroke-linejoin='round'><path d='M15 18l-6-6 6-6'/></svg>";
/// The setup action's shield (`#simple-setup` icon): accent-tinted
/// here (the CSS `currentColor` + accent-soft tile), since iced's
/// svg widget cannot tint per instance.
const SHIELD_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#f2c88a' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M12 2l8 4v6c0 5-3.4 8.4-8 10-4.6-1.6-8-5-8-10V6l8-4z'/><path d='M9 12l2 2 4-4'/></svg>";

pub(crate) fn svg_handle(
    source: &'static str,
    cache: &'static OnceLock<svg::Handle>,
) -> svg::Handle {
    cache
        .get_or_init(|| svg::Handle::from_memory(source.as_bytes().to_vec()))
        .clone()
}

pub(crate) fn icon(
    source: &'static str,
    cache: &'static OnceLock<svg::Handle>,
    size: f32,
) -> svg::Svg<'static> {
    svg::Svg::new(svg_handle(source, cache))
        .width(size)
        .height(size)
}

fn search_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(SEARCH_SVG, &HANDLE, size)
}

fn discord_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(DISCORD_SVG, &HANDLE, size)
}

fn library_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(LIBRARY_SVG, &HANDLE, size)
}

fn fixes_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(FIXES_SVG, &HANDLE, size)
}

fn settings_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(SETTINGS_SVG, &HANDLE, size)
}

fn shield_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(SHIELD_SVG, &HANDLE, size)
}

fn trash_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(TRASH_SVG, &HANDLE, size)
}

fn link_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(LINK_SVG, &HANDLE, size)
}

pub(crate) fn chevron_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(CHEVRON_SVG, &HANDLE, size)
}

pub(crate) fn back_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(BACK_SVG, &HANDLE, size)
}

/// The CSS border spinner (`.simple-loading-spinner` /
/// `.simple-result-spinner`): a faint track ring with an accent
/// arc rotating one revolution per 700ms (`simple-spin`).
/// Rendered as 32 pre-baked rotated SVG frames (canvas geometry
/// leaves ghost fragments in this renderer when redrawn per
/// frame; swapped SVG handles repaint cleanly), advanced by the
/// frame-tick subscription while visible.
pub(crate) fn spinner(size: f32) -> Element<'static, Message> {
    static FRAMES: OnceLock<Vec<svg::Handle>> = OnceLock::new();
    let frames = FRAMES.get_or_init(|| {
        (0..32)
            .map(|frame| {
                let start = frame as f32 * std::f32::consts::TAU / 32.0 - 1.1;
                let mut points = String::new();
                for i in 0..=12 {
                    let a = start + (i as f32) * 2.2 / 12.0;
                    let (x, y) = (12.0 + 10.0 * a.cos(), 12.0 + 10.0 * a.sin());
                    points.push_str(&format!(
                        "{} {:.1} {:.1}",
                        if i == 0 { "M" } else { "L" },
                        x,
                        y
                    ));
                }
                let svg = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none'>\
                     <circle cx='12' cy='12' r='10' stroke='rgba(150,168,180,0.058)' stroke-width='2'/>\
                     <path d='{points}' stroke='#f2c88a' stroke-width='2' stroke-linecap='round'/></svg>"
                );
                svg::Handle::from_memory(svg.into_bytes())
            })
            .collect::<Vec<_>>()
    });
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let idx = ((now_ms / 22) % 32) as usize;
    svg::Svg::new(frames[idx].clone())
        .width(size)
        .height(size)
        .into()
}

/// Per-corner radius for a row's wash at a card edge: the first
/// row takes the card's top corners, the last its bottom ones
/// (minus the card's 1px border), so hover/selected fills round
/// with the card instead of squaring off its corners — the
/// container clip alone doesn't round child backgrounds.
pub(crate) fn edge_radius(first: bool, last: bool, card_radius: f32) -> iced::border::Radius {
    let r = (card_radius - 1.0).max(0.0);
    iced::border::Radius {
        top_left: if first { r } else { 0.0 },
        top_right: if first { r } else { 0.0 },
        bottom_right: if last { r } else { 0.0 },
        bottom_left: if last { r } else { 0.0 },
    }
}

/// A 1 px row separator (the CSS `border-bottom` on all but the last
/// row; iced borders are uniform, so the line is its own element).
pub(crate) fn separator() -> Element<'static, Message> {
    let p = theme::palette();
    container(Space::new())
        .width(Length::Fill)
        .height(1.0)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(p.border)),
            ..container::Style::default()
        })
        .into()
}

/// The settings rows' hairline (`.simple-toggle-row` /
/// `.simple-api-key-row` separators: `rgba(255,255,255,0.055)`).
pub(crate) fn faint_separator() -> Element<'static, Message> {
    container(Space::new())
        .width(Length::Fill)
        .height(1.0)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(theme::white_blend_over(
                0.055,
                theme::card_bg(),
            ))),
            ..container::Style::default()
        })
        .into()
}

pub(crate) fn semibold() -> Font {
    Font {
        weight: iced::font::Weight::Semibold,
        ..Font::default()
    }
}

// ── Home view ───────────────────────────────────────────────────────

/// The Simple shell: 640 px column (title, search field with its
/// dropdown), plus the corner buttons — Discord top-right, Library /
/// Fixes / Settings stacked bottom-right, in Python's DOM/CSS order.
/// `.simple-title { font-size: clamp(40px, 7vw, 64px) }` from the
/// tracked window width (64 px until the first resize event —
/// already the clamped value at desktop widths).
fn title_size(app: &App) -> f32 {
    app.window_size
        .map(|size| (size.width * 0.07).clamp(40.0, 64.0))
        .unwrap_or(64.0)
}

/// `.simple-dropdown { max-height: min(52vh, 460px) }` from the
/// tracked window height.
fn dropdown_cap(app: &App) -> f32 {
    app.window_size
        .map(|size| (size.height * 0.52).min(DROPDOWN_MAX_HEIGHT))
        .unwrap_or(DROPDOWN_MAX_HEIGHT)
}

/// The ≤640px media query (`simple.css`): narrower gutters, closer
/// corners, tighter shell gap.
pub(crate) fn is_narrow(app: &App) -> bool {
    app.window_size.is_some_and(|size| size.width <= 640.0)
}

/// Shell column width: `min(640px, 100%)` of the padded content box
/// (48px of gutters, 36px at the narrow breakpoint).
pub(crate) fn shell_width(app: &App) -> f32 {
    let gutter = if is_narrow(app) { 36.0 } else { 48.0 };
    match app.window_size {
        Some(size) => SHELL_WIDTH.min((size.width - gutter).max(0.0)),
        None => SHELL_WIDTH,
    }
}

/// The shell/panel top padding: `clamp(72px, 18vh, 168px)`, or
/// `12vh` at the narrow breakpoint. Falls back to the clamp value
/// at the default 780px window height until the first resize lands.
pub(crate) fn shell_top_padding(app: &App) -> f32 {
    match app.window_size {
        Some(size) if size.width <= 640.0 => size.height * 0.12,
        Some(size) => (size.height * 0.18).clamp(72.0, 168.0),
        None => 140.0,
    }
}

/// Horizontal shell gutter: 24px (18px at the narrow breakpoint).
pub(crate) fn shell_side_padding(app: &App) -> f32 {
    if is_narrow(app) { 18.0 } else { 24.0 }
}

/// The slim scrollbar sizing (`.simple-dropdown`/`.simple-panel`
/// webkit rules): an 8px rail with the scroller inset like the
/// CSS transparent-border thumb.
pub(crate) fn slim_scrollbars() -> iced::widget::scrollable::Direction {
    iced::widget::scrollable::Direction::Vertical(
        iced::widget::scrollable::Scrollbar::new()
            .width(8)
            .scroller_width(5),
    )
}

/// The slim scrollbar look: translucent pill scroller, warming to
/// the accent at thumb hover/drag (the CSS `::-webkit-scrollbar`
/// treatment), over iced's default rail otherwise.
pub(crate) fn slim_scrollbar_style(
    theme: &iced::Theme,
    status: iced::widget::scrollable::Status,
) -> iced::widget::scrollable::Style {
    use iced::widget::scrollable::{Rail, Scroller, Status};
    let scroller_color = match status {
        Status::Dragged {
            is_vertical_scrollbar_dragged: true,
            ..
        }
        | Status::Hovered {
            is_vertical_scrollbar_hovered: true,
            ..
        } => theme::palette().accent,
        Status::Active { .. } => theme::white_blend_over(0.16, theme::window_bg()),
        _ => theme::white_blend_over(0.18, theme::window_bg()),
    };
    let rail = Rail {
        background: None,
        border: iced::Border::default(),
        scroller: Scroller {
            background: iced::Background::Color(scroller_color),
            border: iced::Border {
                radius: 999.0.into(),
                ..iced::Border::default()
            },
        },
    };
    let mut style = iced::widget::scrollable::default(theme, status);
    style.vertical_rail = rail;
    style.horizontal_rail = rail;
    style
}

/// Convert a captured wheel delta to a pending smooth-scroll
/// delta (the native scrollable's own factors: lines × 60px,
/// pixels raw, both negated into offset space).
pub(crate) fn wheel_pending_message(id: &'static str, delta: iced::mouse::ScrollDelta) -> Message {
    let dy = match delta {
        iced::mouse::ScrollDelta::Lines { y, .. } => -y * 60.0,
        iced::mouse::ScrollDelta::Pixels { y, .. } => -y,
    };
    Message::ScrollPending(id.to_string(), dy)
}

/// A scrollable's native viewport report: the bounds the
/// smooth-scroll pending clamp needs (offset and overflow).
pub(crate) fn scroll_bounds_message(
    id: &'static str,
    viewport: iced::widget::scrollable::Viewport,
) -> Message {
    let offset = viewport.absolute_offset();
    let max_y = (viewport.content_bounds().height - viewport.bounds().height).max(0.0);
    Message::ScrollBounds(id.to_string(), offset.y, max_y)
}

pub fn view(app: &App) -> Element<'_, Message> {
    let mut shell = column![
        container(
            text("NeoMidra")
                .size(title_size(app))
                .font(semibold())
                // The CSS title is gradient-clipped text
                // (#f0dcb6 → #e8c084 → #bf8f5c); iced text has no
                // gradient fill, so the mid stop stands in.
                .color(Color::from_rgb8(0xe8, 0xc0, 0x84)),
        )
        .width(Length::Fill)
        .align_x(Alignment::Center)
    ]
    .spacing(if is_narrow(app) { 22.0 } else { 28.0 })
    .width(shell_width(app))
    .align_x(Alignment::Center);
    // The LumaCore gate (`refreshLumacoreStatus`): until a version
    // check confirms LumaCore is installed, the setup action stands
    // where the search field would be (both hidden before the first
    // check lands, like the JS initial state).
    if app.lumacore.search_visible() {
        shell = shell.push(search_field(app));
    } else if app.lumacore.setup_visible() {
        shell = shell.push(setup_action_row(app));
    }
    let body = container(shell)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: shell_top_padding(app),
            right: shell_side_padding(app),
            bottom: 88.0,
            left: shell_side_padding(app),
        })
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(theme::backdrop()),
            ..container::Style::default()
        });
    stack![body, corner_buttons(app)].into()
}

/// The search field with its dropdown stacked below it (the CSS
/// dropdown is absolutely positioned at `top: calc(100% - 16px)`).
fn search_field(app: &App) -> Element<'_, Message> {
    let input = text_input("Search for a game", &app.home.query)
        .id(search_input_id())
        .on_input(Message::SearchQueryChanged)
        .size(16)
        .width(Length::Fill)
        // `.simple-input`: min-height 56px, padding 0 18px 0 52px at
        // 16px type (17px vertical padding lands the 56px box).
        .padding(Padding {
            top: 17.0,
            right: 18.0,
            bottom: 17.0,
            left: 52.0,
        })
        .style(move |_theme: &iced::Theme, status: text_input::Status| {
            let p = theme::palette();
            // The shared input "well" treatment: recessed dark fill,
            // faint white edge, accent-tinted border + lighter well
            // while focused.
            let (background, border_color) = match status {
                text_input::Status::Focused { .. } => (
                    p.surface_solid_hover,
                    theme::blend_over(
                        Color::from_rgba(242.0 / 255.0, 200.0 / 255.0, 138.0 / 255.0, 0.55),
                        theme::window_bg(),
                    ),
                ),
                text_input::Status::Hovered => (
                    p.surface_solid,
                    theme::white_blend_over(0.16, theme::window_bg()),
                ),
                _ => (
                    p.surface_solid,
                    theme::white_blend_over(0.09, theme::window_bg()),
                ),
            };
            text_input::Style {
                background: iced::Background::Color(background),
                border: iced::Border {
                    color: border_color,
                    width: 1.0,
                    radius: 12.0.into(),
                },
                icon: iced::Color::TRANSPARENT,
                placeholder: p.placeholder,
                value: p.fg,
                selection: p.accent_soft,
            }
        });
    let icon_overlay = container(search_icon(20.0)).padding(Padding {
        top: 18.0,
        right: 0.0,
        bottom: 0.0,
        left: 18.0,
    });
    // 0.14 text inputs have no focus callbacks; a press anywhere on
    // the field records that the box owns the keyboard (the click
    // itself still lands in the input natively).
    let field = mouse_area(stack![input, icon_overlay].width(Length::Fill))
        .on_press(Message::SearchInputFocusChanged(true));
    // The field must keep the same tree position whether or not
    // the dropdown is open: iced diffs widgets positionally, so
    // inserting a layer above the field when the dropdown first
    // opened recreated its state and dropped keyboard focus just
    // as results landed. A zero-height slot keeps the shape
    // stable; only the slot's own subtree changes. (The CSS
    // dropdown tucks 16 px under the field via absolute
    // positioning; a stack layer would need the dropdown painted
    // under the field, but iced's Stack diff reorders children
    // between fresh trees and diffs — recreating the input state
    // again — so the dropdown flows directly under the field and
    // the tuck is the casualty.)
    let slot: Element<'_, Message> = if app.home.dropdown_open {
        // The dropdown's enter animation (`simple-dropdown-in`:
        // fade + 8px rise over 240ms), approximated with a
        // bg-colored fade overlay and a negative top inset that
        // settles to 0 — both confined to the slot subtree.
        let p = theme::palette();
        let t = theme::anim_progress(app.dropdown_anim_at, 180);
        let overlay_alpha = 1.0 - t;
        let fade = container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(Color::from_rgba(
                    p.bg.r,
                    p.bg.g,
                    p.bg.b,
                    overlay_alpha,
                ))),
                ..container::Style::default()
            });
        container(stack![dropdown_content(app), fade])
            .width(Length::Fill)
            .padding(Padding {
                top: -8.0 * overlay_alpha,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            })
            .into()
    } else {
        Space::new().width(Length::Fill).height(0.0).into()
    };
    column![field, slot].spacing(0).width(Length::Fill).into()
}

/// The "Install LumaCore" setup action (`#simple-setup`): stands in
/// for the search field while the gate is closed. Its click opens
/// the gate panel.
fn setup_action_row(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let focused = app.focus_target == Some(FocusTarget::LumacoreSetup);
    let tile = container(shield_icon(22.0))
        .width(42.0)
        .height(42.0)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_theme: &iced::Theme| container::Style {
            // `.simple-action-icon`: tinted tile, no border.
            background: Some(iced::Background::Color(p.accent_soft)),
            border: iced::Border {
                radius: 10.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        });
    let body = column![
        text("Install LumaCore")
            .size(16)
            .font(semibold())
            .color(p.fg),
        text("Set up Steam so games can be added to your library.")
            .size(13)
            .color(p.muted),
    ]
    .spacing(3)
    .width(Length::Fill);
    container(
        button(
            row![tile, body, chevron_icon(18.0)]
                .spacing(18)
                .align_y(Alignment::Center),
        )
        .on_press(Message::OpenPanel(Panel::Lumacore))
        .width(Length::Fill)
        .padding(Padding {
            top: 16.0,
            right: 20.0,
            bottom: 16.0,
            left: 20.0,
        })
        .style(
            move |_theme: &iced::Theme, status: button::Status| button::Style {
                // `.simple-action` glass: gradient fill at rest,
                // surface-hover tint over it on hover.
                background: Some(if is_hovered(status) {
                    iced::Background::Color(p.surface_hover)
                } else {
                    theme::glass_fill()
                }),
                border: focus_ring(
                    focused,
                    iced::Border {
                        color: p.glass_edge,
                        width: 1.0,
                        radius: 12.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: p.fg,
                ..button::Style::default()
            },
        ),
    )
    .width(Length::Fill)
    .into()
}

/// Dropdown contents: the loading row while searching, the result
/// rows, or the empty/timeout copy — mirroring the three regions in
/// `#simple-dropdown`.
fn dropdown_content(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let home = &app.home;
    let mut contents = column![].spacing(0);
    if home.searching {
        contents = contents.push(
            container(
                row![
                    spinner(18.0),
                    text("Searching Steam…").color(p.muted).size(13),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding(Padding {
                top: 20.0,
                right: 14.0,
                bottom: 20.0,
                left: 14.0,
            }),
        );
    } else {
        for (index, result) in home.results.iter().enumerate() {
            if index > 0 {
                contents = contents.push(separator());
            }
            contents = contents.push(result_row(app, result));
        }
        if home.results.is_empty() {
            let copy = if home.timed_out {
                "Steam did not respond. Try again."
            } else {
                "No games found."
            };
            contents = contents.push(container(text(copy).color(p.muted).size(13)).padding(
                Padding {
                    top: 14.0,
                    right: 12.0,
                    bottom: 14.0,
                    left: 12.0,
                },
            ));
        }
    }
    // `.simple-dropdown { padding: 16px 0 0 }` — the rows carry their
    // own horizontal padding.
    let boxed = container(contents)
        .width(Length::Fill)
        .padding(Padding {
            top: 16.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .style(move |_theme: &iced::Theme| container::Style {
            // Floating glass: gradient fill, hairline edge,
            // `0 16px 40px` seat shadow.
            background: Some(theme::glass_fill()),
            border: iced::Border {
                color: p.glass_edge,
                width: 1.0,
                radius: 12.0.into(),
            },
            shadow: iced::Shadow::default(),
            ..container::Style::default()
        });
    // Cap tall result lists at the CSS max-height (min(52vh, 460px)
    // from the tracked window size) and scroll inside; short content
    // (loading/empty/few rows) keeps its natural height. Row height
    // is the fixed 54 px from `result_row`, plus 1 px separators and
    // the box's 16 px top padding.
    let cap = dropdown_cap(app);
    let rows = home.results.len() as f32;
    let content_height = 16.0 + rows * 54.0 + (rows - 1.0).max(0.0);
    if !home.searching && content_height > cap {
        mouse_area(
            scrollable(boxed)
                .id("dropdown-scroll")
                .on_scroll(|vp| scroll_bounds_message("dropdown-scroll", vp))
                .direction(slim_scrollbars())
                .style(slim_scrollbar_style)
                .height(Length::Fixed(cap))
                .width(Length::Fill),
        )
        .on_scroll(|delta| wheel_pending_message("dropdown-scroll", delta))
        .into()
    } else {
        boxed.into()
    }
}

/// Whether a button status counts as the CSS `:hover` state.
pub(crate) fn is_hovered(status: button::Status) -> bool {
    matches!(status, button::Status::Hovered | button::Status::Pressed)
}

/// The `:focus-visible` ring (`simple.css:271-283`: 2 px accent
/// outline; iced has no outline offset, so the border takes the
/// ring's place, keeping the fallback's radius). iced 0.14 buttons
/// expose no focused status, so `focused` comes from the tracked
/// `App.focus_target`.
pub(crate) fn focus_ring(focused: bool, fallback: iced::Border) -> iced::Border {
    if focused {
        let p = theme::palette();
        iced::Border {
            color: p.accent,
            width: 2.0,
            radius: fallback.radius,
        }
    } else {
        fallback
    }
}

/// One results row (`simple.js renderResults`): cover tile, name +
/// app id, DRM badge, Remove button when installed/managed, and the
/// spinner while the provider flow starts. The clickable part is the
/// cover+text block; the controls beside it are siblings, so the row
/// never nests buttons (the Python `stopPropagation` case).
fn result_row<'a>(app: &'a App, result: &SearchResult) -> Element<'a, Message> {
    let p = theme::palette();
    let tile: Element<'_, Message> = if hide_store_images(app) {
        container(Space::new()).width(48.0).height(32.0).into()
    } else if let Some(handle) = app.covers.get(&result.app_id) {
        image(handle.clone())
            .width(48.0)
            .height(32.0)
            .content_fit(iced::ContentFit::Cover)
            .into()
    } else {
        container(Space::new()).width(48.0).height(32.0).into()
    };
    let cover_box =
        container(tile)
            .width(48.0)
            .height(32.0)
            .clip(true)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(theme::white_blend_over(
                    0.05,
                    theme::card_bg(),
                ))),
                border: iced::Border {
                    color: theme::white_blend_over(0.10, theme::card_bg()),
                    width: 1.0,
                    radius: 4.0.into(),
                },
                ..container::Style::default()
            });
    let name = if result.name.is_empty() {
        format!("Game {}", result.app_id)
    } else {
        result.name.clone()
    };
    let text_column = column![
        text(name).size(13).font(semibold()).color(p.fg),
        text(result.app_id.clone()).size(12).color(p.muted),
    ]
    .spacing(3)
    .width(Length::Fill);
    let row_button = button(
        row![cover_box, text_column]
            .spacing(12)
            .align_y(Alignment::Center),
    )
    .on_press(Message::ResultClicked(result.clone()))
    .width(Length::Fill)
    .style(
        move |_theme: &iced::Theme, _status: button::Status| button::Style {
            // The hover wash lives on the outer row container
            // (full-bleed, like the CSS row); this button is just
            // the click target for the cover+text area.
            background: None,
            border: iced::Border::default(),
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        },
    );
    let mut trailing = row![].spacing(10).align_y(Alignment::Center);
    if result.drm {
        trailing = trailing.push(
            container(text("DRM").size(11).font(semibold()).color(p.accent))
                .padding(Padding {
                    top: 3.0,
                    right: 7.0,
                    bottom: 3.0,
                    left: 7.0,
                })
                .style(move |_theme: &iced::Theme| container::Style {
                    background: Some(iced::Background::Color(p.accent_soft)),
                    border: iced::Border {
                        color: p.border,
                        width: 1.0,
                        radius: 999.0.into(),
                    },
                    ..container::Style::default()
                }),
        );
    }
    let installed = app
        .home
        .installed
        .get(&result.app_id)
        .is_some_and(|info| info.installed || info.managed);
    if installed {
        let remove_focused =
            app.focus_target == Some(FocusTarget::SearchRemove(result.app_id.clone()));
        trailing = trailing.push(
            button(text("Remove").size(12).font(semibold()))
                .on_press(Message::RemoveFromSearch(result.app_id.clone()))
                .padding(Padding {
                    top: 7.0,
                    right: 12.0,
                    bottom: 7.0,
                    left: 12.0,
                })
                .style(move |_theme: &iced::Theme, status: button::Status| {
                    // `.simple-remove:hover`: solid danger fill,
                    // white text (the -1px lift has no analogue).
                    let hovered = is_hovered(status);
                    button::Style {
                        background: Some(iced::Background::Color(if hovered {
                            p.danger
                        } else {
                            p.danger_soft
                        })),
                        border: focus_ring(
                            remove_focused,
                            iced::Border {
                                color: p.danger,
                                width: 1.0,
                                radius: 999.0.into(),
                            },
                        ),
                        shadow: iced::Shadow::default(),
                        text_color: if hovered { Color::WHITE } else { p.danger },
                        ..button::Style::default()
                    }
                }),
        );
    }
    if app.home.clicked_app_id.as_deref() == Some(result.app_id.as_str()) {
        // The row spinner (`simple-result-spinner`), static as above.
        trailing = trailing.push(spinner(16.0));
    }
    // The ring wraps the whole row (Python's row outline), so it
    // lives on this container rather than the inner row button;
    // the hover wash does too (`.simple-result:hover` covers the
    // entire row element, padding and trailing area included),
    // tracked via the mouse-area enter/exit below.
    let row_focused = app.focus_target == Some(FocusTarget::ResultRow(result.app_id.clone()));
    let row_hovered = app.hovered_result.as_deref() == Some(result.app_id.as_str());
    let row_pos = app
        .home
        .results
        .iter()
        .position(|r| r.app_id == result.app_id);
    let row_first = row_pos == Some(0);
    let row_last = row_pos == Some(app.home.results.len().saturating_sub(1));
    mouse_area(
        container(
            row![row_button, trailing]
                .padding(Padding {
                    top: 7.0,
                    right: 12.0,
                    bottom: 7.0,
                    left: 12.0,
                })
                .align_y(Alignment::Center)
                .width(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fixed(54.0))
        .center_y(Length::Fixed(54.0))
        .style(move |_theme: &iced::Theme| container::Style {
            background: row_hovered.then_some(iced::Background::Color(theme::white_blend_over(
                0.06,
                theme::card_bg(),
            ))),
            border: focus_ring(
                row_focused,
                iced::Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: edge_radius(row_first, row_last, 12.0),
                },
            ),
            ..container::Style::default()
        }),
    )
    .on_enter(Message::ResultHoverChanged(Some(result.app_id.clone())))
    .on_exit(Message::ResultHoverChanged(None))
    .into()
}

/// The corner buttons: Discord top-right; Library, Fixes, Settings
/// stacked bottom-right (`.simple-cog*` positions: bottoms 130/76/22
/// with 44 px circles, i.e. 10 px gaps). Discord opens its invite;
/// the others open their (still scaffolded) panels.
fn corner_buttons(app: &App) -> Element<'static, Message> {
    // `.simple-cog*` offsets: 28px sides / 22px bottoms, tightening
    // to 16px at the ≤640px breakpoint.
    let inset = if is_narrow(app) { 16.0 } else { 28.0 };
    let bottom = if is_narrow(app) { 16.0 } else { 22.0 };
    let discord = corner_button(
        discord_icon(18.0),
        Message::OpenUrl(DISCORD_URL.to_string()),
        app.focus_target == Some(FocusTarget::CornerDiscord),
    );
    let library = corner_button(
        library_icon(20.0),
        Message::OpenPanel(Panel::Library),
        app.focus_target == Some(FocusTarget::CornerLibrary),
    );
    let fixes = corner_button(
        fixes_icon(20.0),
        Message::OpenPanel(Panel::Fixes),
        app.focus_target == Some(FocusTarget::CornerFixes),
    );
    let settings = corner_button(
        settings_icon(20.0),
        Message::OpenPanel(Panel::Settings),
        app.focus_target == Some(FocusTarget::CornerSettings),
    );
    let bottom_stack = container(column![library, fixes, settings].spacing(10))
        .width(Length::Fill)
        .align_x(Alignment::End)
        .padding(Padding {
            top: 0.0,
            right: inset,
            bottom,
            left: 0.0,
        });
    container(
        column![
            container(discord)
                .width(Length::Fill)
                .align_x(Alignment::End)
                .padding(Padding {
                    top: bottom,
                    right: inset,
                    bottom: 0.0,
                    left: 0.0,
                }),
            Space::new().height(Length::Fill),
            bottom_stack,
        ]
        .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn corner_button(
    icon: svg::Svg<'static>,
    message: Message,
    focused: bool,
) -> Element<'static, Message> {
    let p = theme::palette();
    button(icon)
        .width(44.0)
        .height(44.0)
        .on_press(message)
        .style(move |_theme: &iced::Theme, status: button::Status| {
            // `.simple-cog` glass: faint white fill, bright rim
            // border, soft lift shadow; hover lightens both.
            let hovered = is_hovered(status);
            let background = if hovered {
                theme::white_blend_over(0.10, theme::window_bg())
            } else {
                theme::white_blend_over(0.08, theme::window_bg())
            };
            button::Style {
                background: Some(iced::Background::Color(background)),
                border: focus_ring(
                    focused,
                    iced::Border {
                        color: if hovered {
                            p.accent
                        } else {
                            theme::white_blend_over(0.22, theme::window_bg())
                        },
                        width: 1.0,
                        radius: 22.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: p.muted,
                ..button::Style::default()
            }
        })
        .into()
}

// ── Remove-from-search views ────────────────────────────────────────

/// The remove flow pages (`showRemovePage` / `showRemoveConfirm`),
/// rendered in the provider-flow shell (the 640 px column).
pub fn remove_view(app: &App) -> Element<'_, Message> {
    let Some(flow) = &app.home.remove else {
        return container(Space::new()).into();
    };
    let body = match flow.stage {
        RemoveStage::ModeChoice => remove_mode_body(app, flow),
        RemoveStage::Confirm(mode) => remove_confirm_body(app, flow, mode),
    };
    let shell = column![remove_head(app), body]
        .spacing(0)
        .width(shell_width(app))
        .align_x(Alignment::Start);
    container(shell)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: shell_top_padding(app),
            right: shell_side_padding(app),
            bottom: shell_top_padding(app),
            left: shell_side_padding(app),
        })
        .into()
}

/// `providerHead('Remove game')`: Back button + title. Back closes
/// the whole flow from either stage (`goBackScreen` → empty stack →
/// `closeProviderFlow`); only the confirm page's Cancel stages back.
fn remove_head(app: &App) -> Element<'static, Message> {
    let p = theme::palette();
    let back_focused = app.focus_target == Some(FocusTarget::RemoveBack);
    let back = button(
        row![back_icon(14.0), text("Back").size(13)]
            .spacing(6)
            .align_y(Alignment::Center),
    )
    .on_press(Message::RemoveBack)
    .padding(Padding {
        top: 8.0,
        right: 10.0,
        bottom: 8.0,
        left: 10.0,
    })
    .style(move |_theme: &iced::Theme, status: button::Status| {
        // `.simple-back` glass (see settings panel_head).
        let hovered = is_hovered(status);
        button::Style {
            background: Some(theme::glass_fill()),
            border: focus_ring(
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
            text("Remove game").size(22).font(semibold()).color(p.fg)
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

/// `showRemovePage`'s two mode choices and their exact copy.
fn remove_mode_body<'a>(app: &'a App, flow: &'a RemoveFlow) -> Element<'a, Message> {
    let p = theme::palette();
    let question = row![
        text("How do you want to remove ").size(14).color(p.muted),
        text(flow.name.clone())
            .size(14)
            .font(semibold())
            .color(p.fg),
        text("?").size(14).color(p.muted),
    ]
    .align_y(Alignment::Center);
    let full = remove_choice(
        trash_icon(22.0),
        "Remove all files",
        "Permanently deletes the game files and its library entry. Cannot be undone.",
        RemoveMode::Full,
        app.focus_target == Some(FocusTarget::RemoveChoice(RemoveMode::Full)),
        true,
        false,
    );
    let applist = remove_choice(
        link_icon(22.0),
        "Unregister from Steam",
        "Removes the game from your Steam library. The files stay on disk.",
        RemoveMode::AppList,
        app.focus_target == Some(FocusTarget::RemoveChoice(RemoveMode::AppList)),
        false,
        true,
    );
    let choices = container(column![full, separator(), applist].spacing(0))
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0));
    column![
        question,
        container(choices).padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        remove_actions(vec![secondary_button(
            "Cancel",
            Message::RemoveCancelled,
            app.focus_target == Some(FocusTarget::RemoveCancel),
        )]),
    ]
    .width(Length::Fill)
    .into()
}

/// `showRemoveConfirm`: question, the chosen mode's title + blurb,
/// and Yes/Cancel. Cancel returns to the mode page (the update
/// handler owns that staging).
fn remove_confirm_body<'a>(
    app: &'a App,
    flow: &'a RemoveFlow,
    mode: RemoveMode,
) -> Element<'a, Message> {
    let p = theme::palette();
    let (title, desc) = match mode {
        RemoveMode::Full => (
            "Remove all files",
            "Permanently deletes the game files and its library entry. Cannot be undone.",
        ),
        RemoveMode::AppList => (
            "Unregister from Steam",
            "Removes the game from your Steam library. The files stay on disk.",
        ),
        // The home flow only offers Full/AppList; the other modes'
        // copy lives with their own UIs (Task 24+).
        RemoveMode::Manifests | RemoveMode::Files => ("Remove game", ""),
    };
    let question = row![
        text("Are you sure you want to remove ")
            .size(14)
            .color(p.muted),
        text(flow.name.clone())
            .size(14)
            .font(semibold())
            .color(p.fg),
        text("?").size(14).color(p.muted),
    ]
    .align_y(Alignment::Center);
    let detail = if desc.is_empty() {
        format!("{title}.")
    } else {
        format!("{title}. {desc}")
    };
    let yes_focused = app.focus_target == Some(FocusTarget::RemoveYes);
    let yes: Element<'static, Message> = {
        let p = theme::palette();
        button(text("Yes, remove it").size(14).align_y(Alignment::Center))
            .on_press(Message::RemoveConfirmed)
            .padding(Padding {
                top: 6.0,
                right: 20.0,
                bottom: 6.0,
                left: 20.0,
            })
            .height(44.0)
            .style(
                move |_theme: &iced::Theme, status: button::Status| button::Style {
                    // `.simple-primary:hover`: brightness(1.08) —
                    // approximated by the lifted danger rgb.
                    background: Some(iced::Background::Color(if is_hovered(status) {
                        Color::from_rgb8(255, 83, 85)
                    } else {
                        p.danger
                    })),
                    border: focus_ring(
                        yes_focused,
                        iced::Border {
                            color: p.danger,
                            width: 1.0,
                            radius: 10.0.into(),
                        },
                    ),
                    // `.simple-primary`'s warm glow shadow carries
                    // over to the danger variant in the CSS.
                    shadow: iced::Shadow::default(),
                    text_color: Color::WHITE,
                    ..button::Style::default()
                },
            )
            .into()
    };
    column![
        question,
        container(text(detail).size(14).color(p.muted)).padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        remove_actions(vec![
            yes,
            secondary_button(
                "Cancel",
                Message::RemoveCancelled,
                app.focus_target == Some(FocusTarget::RemoveCancel),
            ),
        ]),
    ]
    .width(Length::Fill)
    .into()
}

/// One `choiceRow` in the remove page: icon tile, title + blurb, and
/// the chevron (`.simple-action` metrics).
fn remove_choice(
    icon: svg::Svg<'static>,
    title: &'static str,
    desc: &'static str,
    mode: RemoveMode,
    focused: bool,
    first: bool,
    last: bool,
) -> Element<'static, Message> {
    let p = theme::palette();
    let icon_box = container(icon)
        .width(42.0)
        .height(42.0)
        .center_x(Length::Fixed(42.0))
        .center_y(Length::Fixed(42.0))
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(p.accent_soft)),
            border: iced::Border::default(),
            ..container::Style::default()
        });
    button(
        row![
            icon_box,
            column![
                text(title).size(16).color(p.fg),
                text(desc).size(13).line_height(1.45).color(p.muted),
            ]
            .spacing(4)
            .width(Length::Fill),
            chevron_icon(18.0),
        ]
        .spacing(18)
        .align_y(Alignment::Center)
        .padding(Padding {
            top: 16.0,
            right: 20.0,
            bottom: 16.0,
            left: 20.0,
        })
        .width(Length::Fill),
    )
    .width(Length::Fill)
    .on_press(Message::RemoveModeChosen(mode))
    .style(move |_theme: &iced::Theme, status: button::Status| {
        // `.simple-action:hover`: surface-hover fill; the glass
        // override's light border replaces the accent one.
        let hovered = is_hovered(status);
        button::Style {
            background: hovered.then_some(iced::Background::Color(p.surface_hover)),
            border: focus_ring(
                focused,
                iced::Border {
                    color: if hovered {
                        theme::white_blend_over(0.18, theme::window_bg())
                    } else {
                        Color::TRANSPARENT
                    },
                    width: if hovered { 1.0 } else { 0.0 },
                    radius: edge_radius(first, last, 12.0),
                },
            ),
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        }
    })
    .into()
}

/// `.simple-provider-actions`: the trailing button row.
pub(crate) fn remove_actions(actions: Vec<Element<'_, Message>>) -> Element<'_, Message> {
    let mut row = row![].spacing(10).padding(Padding {
        top: 24.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    });
    for action in actions {
        row = row.push(action);
    }
    row.into()
}

/// `.simple-secondary`: the quiet bordered button.
pub(crate) fn secondary_button(
    label: impl Into<String>,
    message: Message,
    focused: bool,
) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label.into()).size(14).align_y(Alignment::Center))
        .on_press(message)
        .padding(Padding {
            top: 6.0,
            right: 18.0,
            bottom: 6.0,
            left: 18.0,
        })
        .height(44.0)
        .style(move |_theme: &iced::Theme, status: button::Status| {
            // `.simple-secondary` glass: gradient fill + hairline
            // edge at rest; hover swaps in the surface-hover tint
            // and accent text (border stays the glass edge — the
            // later glass hover rule wins over the accent border).
            let hovered = is_hovered(status);
            button::Style {
                background: Some(if hovered {
                    iced::Background::Color(p.surface_hover)
                } else {
                    theme::glass_fill()
                }),
                border: focus_ring(
                    focused,
                    iced::Border {
                        color: p.glass_edge,
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: if hovered { p.accent } else { p.fg },
                ..button::Style::default()
            }
        })
        .into()
}

#[cfg(test)]
mod tests {
    use crate::cover::cover_urls;
    use crate::state::{App, FocusTarget, Message, RemoveStage, Screen, SearchKind};
    use neomidra_core::library::InstalledInfo;
    use neomidra_core::remove::RemoveMode;
    use neomidra_core::settings::Settings;
    use neomidra_providers::steam_search::SearchResult;
    use std::path::{Path, PathBuf};
    use std::sync::Once;

    static MOCK_KEYRING: Once = Once::new();

    // `Settings::load` touches the secret store (OS keyring); swap in
    // keyring's in-memory mock so tests never touch the real credential
    // manager, mirroring the `state.rs` tests.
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
        // Keep the settings tempdir alive by leaking it into the test
        // process: `Settings` holds only the path, and each test dir is
        // unique, so no cleanup is needed for correctness.
        std::mem::forget(data_dir);
        let mut app = App::with_settings_for_test(settings, Some(steam_path));
        // Mirror the real boot sequence: the LumaCore check lands
        // (installed) before any search interaction, opening the gate.
        let _task = app.update(Message::LcStatusChecked(
            neomidra_core::lumacore::LcStatus {
                installed: Some("V37".to_string()),
                latest: Some("V37".to_string()),
                update_available: false,
                checked_at: 0.0,
                source: neomidra_core::lumacore::CheckSource::Cache,
            },
        ));
        app
    }

    fn result(app_id: &str, name: &str, drm: bool) -> SearchResult {
        SearchResult {
            app_id: app_id.to_string(),
            name: name.to_string(),
            drm,
        }
    }

    fn portal() -> SearchResult {
        result("400", "Portal", false)
    }

    #[test]
    fn stale_results_discarded_by_query() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);

        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let generation = app.home.search_generation;
        // A finish tagged for an older query is discarded, mirroring
        // `renderResults`' trimmed-query comparison in `simple.js`.
        let _task = app.update(Message::SearchFinished(
            generation,
            "porta".to_string(),
            vec![portal()],
        ));
        assert!(app.home.results.is_empty());

        let _task = app.update(Message::SearchFinished(
            generation,
            "portal".to_string(),
            vec![portal()],
        ));
        assert_eq!(app.home.results.len(), 1);
        assert_eq!(app.home.results[0].name, "Portal");

        // A finish from an older generation is discarded even when
        // the query text matches again (fix round 1: the generation
        // counter supersedes the trimmed-text check alone).
        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let _task = app.update(Message::SearchFinished(
            generation,
            "portal".to_string(),
            vec![result("570", "Dota 2", false)],
        ));
        assert_eq!(app.home.results[0].name, "Portal");

        // The comparison trims both sides, like Python's
        // `String(data.query || '').trim() !== input.value.trim()`.
        let _task = app.update(Message::SearchQueryChanged("  portal  ".to_string()));
        let _task = app.update(Message::SearchFinished(
            app.home.search_generation,
            "portal".to_string(),
            vec![result("570", "Dota 2", false)],
        ));
        assert_eq!(app.home.results[0].name, "Dota 2");

        // Clearing the query closes the dropdown and drops the rows,
        // mirroring `runSearch`'s empty-query branch.
        let _task = app.update(Message::SearchQueryChanged(String::new()));
        let _task = app.update(Message::SearchDebounceElapsed(
            app.home.search_generation,
            String::new(),
        ));
        assert!(app.home.results.is_empty());
        assert!(!app.home.searching);
        assert!(!app.home.dropdown_open);
    }

    #[test]
    fn numeric_query_uses_resolve_path() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);

        // All-digit, ≤10 chars: the resolve path is selected first
        // (recorded for this test), and the search starts.
        let _task = app.update(Message::SearchQueryChanged("400".to_string()));
        let _task = app.update(Message::SearchDebounceElapsed(
            app.home.search_generation,
            "400".to_string(),
        ));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Resolve));
        assert!(app.home.searching);
        assert!(app.home.search_deadline.is_some());

        // A held-over debounce for a superseded generation starts
        // nothing (generation 0 predates every keystroke).
        let _task = app.update(Message::SearchDebounceElapsed(0, "40".to_string()));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Resolve));
        assert!(app.home.searching);

        // Non-numeric queries go straight to suggestions.
        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let _task = app.update(Message::SearchDebounceElapsed(
            app.home.search_generation,
            "portal".to_string(),
        ));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Suggestions));

        // More than 10 digits, or digits mixed with letters: suggestions.
        for query in ["12345678901", "12a3"] {
            let _task = app.update(Message::SearchQueryChanged(query.to_string()));
            let _task = app.update(Message::SearchDebounceElapsed(
                app.home.search_generation,
                query.to_string(),
            ));
            assert_eq!(
                app.home.last_search_kind,
                Some(SearchKind::Suggestions),
                "query {query:?}"
            );
        }

        // Leading zeros still count as a numeric AppID (the bridge
        // normalizes via `str(int(query))` in `resolve_app_id`).
        let _task = app.update(Message::SearchQueryChanged("0400".to_string()));
        let _task = app.update(Message::SearchDebounceElapsed(
            app.home.search_generation,
            "0400".to_string(),
        ));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Resolve));
    }

    #[test]
    fn cover_url_chain_order() {
        assert_eq!(
            cover_urls("400")[0],
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/400/header.jpg"
        );
        assert!(cover_urls("400").iter().any(|u| u.contains("akamai")));
        // The full chain, in order: `simple.js setCover`'s three URLs,
        // then the `components.js _CDN` extras it appends (skipping the
        // `library_600x900` entry and duplicates). This supersedes the
        // brief sketch's "last is the akamai header.jpg" note — the
        // components extras come after it, per `simple.js` lines
        // 167-176, so the chain ends at the cloudflare header.
        assert_eq!(
            cover_urls("400"),
            vec![
                "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/400/header.jpg",
                "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/400/capsule_616x353.jpg",
                "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/400/header.jpg",
                "https://shared.steamstatic.com/store_item_assets/steam/apps/400/capsule_616x353.jpg",
                "https://cdn.cloudflare.steamstatic.com/steam/apps/400/header.jpg",
            ]
        );
    }

    #[test]
    fn remove_from_search_modes() {
        let (_steam_dir, steam_root) = valid_steam_root();
        let game_dir = steam_root.join("steamapps").join("common").join("Portal");
        std::fs::create_dir_all(&game_dir).unwrap();
        let game_file = game_dir.join("game.txt");
        std::fs::write(&game_file, "game").unwrap();
        let acf = steam_root.join("steamapps").join("appmanifest_400.acf");
        std::fs::write(&acf, "\"AppState\" { \"appid\" \"400\" }").unwrap();
        let lua_dir = steam_root.join("config").join("stplug-in");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let lua = lua_dir.join("400.lua");
        std::fs::write(&lua, "-- portal lua").unwrap();

        let mut app = home_app(steam_root.clone());
        app.home.results = vec![portal()];
        app.home.installed.insert(
            "400".to_string(),
            InstalledInfo {
                installed: true,
                managed: true,
                path: game_dir.clone(),
            },
        );

        // The row's Remove button opens the mode-choice page.
        let _task = app.update(Message::RemoveFromSearch("400".to_string()));
        assert_eq!(app.screen, Screen::ProviderFlow);
        let remove = app.home.remove.as_ref().expect("remove flow open");
        assert_eq!(remove.name, "Portal");
        assert_eq!(remove.stage, RemoveStage::ModeChoice);

        // Choosing AppList moves to the confirm page without deleting.
        let _task = app.update(Message::RemoveModeChosen(RemoveMode::AppList));
        assert_eq!(
            app.home.remove.as_ref().unwrap().stage,
            RemoveStage::Confirm(RemoveMode::AppList)
        );
        assert!(lua.exists(), "nothing deleted before confirmation");

        // Confirm-page Cancel returns to the mode page (Python's
        // `showRemoveConfirm` cancel re-renders `showRemovePage`).
        let _task = app.update(Message::RemoveCancelled);
        assert_eq!(
            app.home.remove.as_ref().unwrap().stage,
            RemoveStage::ModeChoice
        );
        assert_eq!(app.screen, Screen::ProviderFlow);

        // Confirming closes the flow and drops the installed entry
        // immediately, like `showRemoveConfirm`'s yes handler; the
        // deletion itself runs in the spawned task (driven directly
        // here, since the update task is dropped unexecuted).
        let _task = app.update(Message::RemoveModeChosen(RemoveMode::AppList));
        let _task = app.update(Message::RemoveConfirmed);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.home.remove.is_none());
        assert!(!app.home.installed.contains_key("400"));

        // AppList semantics on the temp tree: Lua gone, ACF and game
        // files untouched ("the files stay on disk").
        super::perform_delete(&steam_root, "400", &game_dir, RemoveMode::AppList);
        assert!(!lua.exists());
        assert!(acf.exists());
        assert!(game_file.exists());
    }

    #[test]
    fn result_clicked_sets_pending_and_opens_provider_flow() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let _task = app.update(Message::SearchDebounceElapsed(
            app.home.search_generation,
            "portal".to_string(),
        ));
        assert!(app.home.dropdown_open);

        let _task = app.update(Message::ResultClicked(portal()));
        assert_eq!(app.home.pending_search_result, Some(portal()));
        assert_eq!(app.screen, Screen::ProviderFlow);
        assert!(!app.home.dropdown_open);
    }

    #[test]
    fn search_timeout_and_escape_states() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let generation = app.home.search_generation;
        let _task = app.update(Message::SearchDebounceElapsed(
            generation,
            "portal".to_string(),
        ));
        assert!(app.home.searching);
        assert!(app.home.search_deadline.is_some());

        // A stale timeout (older generation or older query) changes
        // nothing.
        let _task = app.update(Message::SearchTimedOut(0, "portal".to_string()));
        let _task = app.update(Message::SearchTimedOut(generation, "porta".to_string()));
        assert!(app.home.searching);
        assert!(!app.home.timed_out);

        // The live timeout lands on "Steam did not respond. Try again."
        // (the `timed_out` flag drives that copy in the view).
        let _task = app.update(Message::SearchTimedOut(generation, "portal".to_string()));
        assert!(!app.home.searching);
        assert!(app.home.timed_out);
        assert!(app.home.search_deadline.is_none());

        // A late finish from an older generation is still dropped…
        let _task = app.update(Message::SearchFinished(
            0,
            "portal".to_string(),
            vec![portal()],
        ));
        assert!(app.home.results.is_empty());

        // …while the live generation's late finish applies and
        // clears the timeout, matching `renderResults` clearing
        // `_searchTimeout` on arrival.
        let _task = app.update(Message::SearchFinished(
            generation,
            "portal".to_string(),
            vec![portal()],
        ));
        assert_eq!(app.home.results.len(), 1);
        assert!(!app.home.timed_out);
        assert!(app.home.dropdown_open);

        // Esc closes the dropdown but keeps the results for next time.
        let _task = app.update(Message::EscapePressed);
        assert!(!app.home.dropdown_open);
        assert_eq!(app.home.results.len(), 1);

        // Cover loads land in the cache and clear their pending marks;
        // failures just clear the mark (the tile stays empty).
        app.covers_pending.insert("400".to_string());
        app.covers_pending.insert("570".to_string());
        let _task = app.update(Message::CoverLoaded(
            "400".to_string(),
            Ok(vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]),
        ));
        assert!(app.covers.contains_key("400"));
        assert!(!app.covers_pending.contains("400"));
        let _task = app.update(Message::CoverLoaded("570".to_string(), Err(())));
        assert!(!app.covers.contains_key("570"));
        assert!(!app.covers_pending.contains("570"));
    }

    #[test]
    fn installed_loaded_merges_and_drops() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        let info = |installed: bool, managed: bool| InstalledInfo {
            installed,
            managed,
            path: PathBuf::from("/games/x"),
        };
        app.home
            .installed
            .insert("400".to_string(), info(true, false));
        app.home
            .installed
            .insert("570".to_string(), info(true, true));
        app.home.installed_pending = true;

        // installed||managed entries are kept (and refreshed), the
        // rest are dropped — `refreshInstalledGames`' merge rule.
        let mut map = std::collections::HashMap::new();
        map.insert("400".to_string(), info(false, false));
        map.insert("570".to_string(), info(false, true));
        map.insert("620".to_string(), info(true, false));
        map.insert("730".to_string(), info(false, false));
        let _task = app.update(Message::InstalledLoaded(map));

        assert!(!app.home.installed_pending);
        assert!(!app.home.installed.contains_key("400"), "neither: dropped");
        assert_eq!(
            app.home.installed["570"],
            info(false, true),
            "managed: kept"
        );
        assert_eq!(
            app.home.installed["620"],
            info(true, false),
            "installed: kept"
        );
        assert!(
            !app.home.installed.contains_key("730"),
            "neither: never added"
        );
    }

    #[test]
    fn hide_store_images_skips_cover_spawns() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(data_dir.path());
        settings.set_bool(neomidra_core::settings::keys::HIDE_STORE_IMAGES, true);
        std::mem::forget(data_dir);
        let mut app = App::with_settings_for_test(settings, Some(valid_path));

        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let generation = app.home.search_generation;
        let _task = app.update(Message::SearchFinished(
            generation,
            "portal".to_string(),
            vec![portal()],
        ));
        assert_eq!(app.home.results.len(), 1);
        assert!(
            app.covers_pending.is_empty(),
            "no cover fetch spawns while store images are hidden"
        );
        assert!(app.covers.is_empty());
    }

    #[test]
    fn remove_name_fallback_is_app_id() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        // Empty stored name falls back to `App {id}`, like
        // `game.name || ('App ' + game.app_id)` in `simple.js`.
        app.home.results = vec![result("999", "", false)];
        let _task = app.update(Message::RemoveFromSearch("999".to_string()));
        assert_eq!(app.home.remove.as_ref().unwrap().name, "App 999");

        // An app id with no row at all gets the same fallback
        // instead of panicking.
        let _task = app.update(Message::RemoveBack);
        let _task = app.update(Message::RemoveFromSearch("12345".to_string()));
        assert_eq!(app.home.remove.as_ref().unwrap().name, "App 12345");
    }

    #[test]
    fn remove_confirm_without_steam_path_bails() {
        let (_steam_dir, _valid_path) = valid_steam_root();
        let data_dir = tempfile::tempdir().unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        // First-run state: no resolved Steam path, yet the remove
        // flow is driven anyway (defensive path).
        let mut app = App::with_settings_for_test(settings, None);
        app.home.results = vec![portal()];
        app.home.installed.insert(
            "400".to_string(),
            InstalledInfo {
                installed: true,
                managed: true,
                path: PathBuf::from("/games/Portal"),
            },
        );

        let _task = app.update(Message::RemoveFromSearch("400".to_string()));
        let _task = app.update(Message::RemoveModeChosen(RemoveMode::AppList));
        // Must bail with a warning, not delete against an empty
        // path — but still close the flow like the JS yes handler.
        let _task = app.update(Message::RemoveConfirmed);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.home.remove.is_none());
        assert!(!app.home.installed.contains_key("400"));
    }

    #[test]
    fn remove_back_closes_from_either_stage() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        app.home.results = vec![portal()];
        app.home.installed.insert(
            "400".to_string(),
            InstalledInfo {
                installed: true,
                managed: true,
                path: PathBuf::from("/games/Portal"),
            },
        );

        // Mode stage: Back closes the flow (unlike mode Cancel,
        // which is the same outcome here — the difference is the
        // confirm stage below).
        let _task = app.update(Message::RemoveFromSearch("400".to_string()));
        let _task = app.update(Message::RemoveBack);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.home.remove.is_none());

        // Confirm stage: Back also closes the whole flow, while
        // Cancel only stages back to the mode page.
        let _task = app.update(Message::RemoveFromSearch("400".to_string()));
        let _task = app.update(Message::RemoveModeChosen(RemoveMode::Full));
        let _task = app.update(Message::RemoveCancelled);
        assert_eq!(
            app.home.remove.as_ref().unwrap().stage,
            RemoveStage::ModeChoice
        );
        let _task = app.update(Message::RemoveModeChosen(RemoveMode::Full));
        let _task = app.update(Message::RemoveBack);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.home.remove.is_none());

        // Esc on the confirm stage is the Back button too — even
        // with the dropdown still open underneath the flow (ruling
        // 5 leaves it open; Esc must still close the flow first).
        let _task = app.update(Message::RemoveFromSearch("400".to_string()));
        let _task = app.update(Message::RemoveModeChosen(RemoveMode::AppList));
        app.home.dropdown_open = true;
        let _task = app.update(Message::EscapePressed);
        assert_eq!(app.screen, Screen::Home);
        assert!(app.home.remove.is_none());
        assert!(app.home.dropdown_open, "dropdown survives under the flow");
    }

    #[test]
    fn focus_ring_cycles_and_activates() {
        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        app.home.results = vec![portal()];
        app.home.installed.insert(
            "400".to_string(),
            InstalledInfo {
                installed: true,
                managed: true,
                path: PathBuf::from("/games/Portal"),
            },
        );
        app.home.dropdown_open = true;
        assert_eq!(app.focus_target, None);

        // Tab order: search input, row, its Remove pill, then the
        // corner buttons (DOM order).
        let _task = app.update(Message::FocusNext);
        assert_eq!(app.focus_target, Some(FocusTarget::SearchInput));
        let _task = app.update(Message::FocusNext);
        assert_eq!(
            app.focus_target,
            Some(FocusTarget::ResultRow("400".to_string()))
        );
        let _task = app.update(Message::FocusNext);
        assert_eq!(
            app.focus_target,
            Some(FocusTarget::SearchRemove("400".to_string()))
        );
        // Shift+Tab walks back.
        let _task = app.update(Message::FocusPrevious);
        assert_eq!(
            app.focus_target,
            Some(FocusTarget::ResultRow("400".to_string()))
        );

        // Enter on the ringed row runs the same path as a click.
        let _task = app.update(Message::ActivateFocused);
        assert_eq!(app.home.pending_search_result, Some(portal()));
        assert_eq!(app.screen, Screen::ProviderFlow);
        assert_eq!(app.focus_target, None);
    }

    /// Iced 0.14 keeps widget state (text-input focus/cursor) in a
    /// positional `Tree`: a widget whose ancestors change type or
    /// position between frames gets its state recreated — for the
    /// search box that meant losing keyboard focus the moment the
    /// dropdown opened (120 ms after the last keystroke, just as
    /// results were about to land). The input's path in the tree
    /// must therefore be identical with the dropdown closed,
    /// searching, showing results, and closed again.
    #[test]
    fn search_input_keeps_tree_position_across_dropdown_toggles() {
        use iced::advanced::widget::tree::Tag;
        use iced::advanced::widget::{Tree, Widget};

        fn text_input_path(tree: &Tree, tag: &Tag) -> Option<Vec<usize>> {
            fn walk(tree: &Tree, tag: &Tag, path: &mut Vec<usize>) -> Option<Vec<usize>> {
                if &tree.tag == tag {
                    return Some(path.clone());
                }
                for (index, child) in tree.children.iter().enumerate() {
                    path.push(index);
                    if let Some(found) = walk(child, tag, path) {
                        return Some(found);
                    }
                    path.pop();
                }
                None
            }
            walk(tree, tag, &mut Vec::new())
        }

        let (_steam_dir, valid_path) = valid_steam_root();
        let mut app = home_app(valid_path);
        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        assert!(app.search_input_focused);

        let probe = iced::widget::text_input::<Message, iced::Theme, iced::Renderer>("", "");
        let input_tag = probe.tag();

        // The tree owns its states, so each view element can drop
        // as soon as its diff is recorded (the elements borrow
        // `app`, which the updates below mutate).
        let mut tree = {
            let closed = super::view(&app);
            Tree::new(&closed)
        };
        let closed_path =
            text_input_path(&tree, &input_tag).expect("search input present, dropdown closed");

        // The debounce fires: dropdown opens on the loading row.
        let _task = app.update(Message::SearchDebounceElapsed(
            app.home.search_generation,
            "portal".to_string(),
        ));
        assert!(app.home.dropdown_open && app.home.searching);
        {
            let loading = super::view(&app);
            tree.diff(&loading);
        }

        assert_eq!(
            text_input_path(&tree, &input_tag).expect("search input present while searching"),
            closed_path,
            "opening the dropdown must not move the search input in the widget tree"
        );

        // Results land.
        let _task = app.update(Message::SearchFinished(
            app.home.search_generation,
            "portal".to_string(),
            vec![portal()],
        ));
        {
            let results = super::view(&app);
            tree.diff(&results);
        }
        assert_eq!(
            text_input_path(&tree, &input_tag).expect("search input present with results"),
            closed_path,
            "results landing must not move the search input in the widget tree"
        );

        // Esc closes the dropdown again.
        let _task = app.update(Message::EscapePressed);
        assert!(!app.home.dropdown_open);
        {
            let escaped = super::view(&app);
            tree.diff(&escaped);
        }
        assert_eq!(
            text_input_path(&tree, &input_tag).expect("search input present after Esc"),
            closed_path,
            "closing the dropdown must not move the search input in the widget tree"
        );
    }
}
