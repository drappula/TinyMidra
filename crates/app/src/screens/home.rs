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
//! native scrolling replaces the JS rAF wheel easing, the rotating
//! CSS spinners render as a static "…", the bottom-only row
//! separators are 1 px containers (iced borders are uniform), and
//! the dropdown flows under the field instead of overlapping its
//! bottom 16 px (a stack layer would clamp it to the field height).

use crate::cover;
use crate::state::{App, Message, Panel, RemoveFlow, RemoveStage, Screen, SearchKind};
use crate::theme;
use iced::widget::image::Handle as ImageHandle;
use iced::widget::{
    Space, button, column, container, image, row, scrollable, stack, svg, text, text_input,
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
const SHELL_WIDTH: f32 = 640.0;
/// Dropdown cap height (`max-height: min(52vh, 460px)`); the vh half
/// needs a window-size subscription, so the px cap is applied
/// whenever the rows would overflow it.
const DROPDOWN_MAX_HEIGHT: f32 = 460.0;
/// Discord corner button target (Python's `simple-discord` handler).
const DISCORD_URL: &str = "https://discord.gg/steamidra";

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
    Task::perform(
        async move {
            tokio::time::sleep(SEARCH_DEBOUNCE).await;
            value
        },
        Message::SearchDebounceElapsed,
    )
}

/// The debounce fired (`runSearch` in `simple.js`): empty queries
/// clear and close; otherwise the dropdown opens on the loading row,
/// the 30 s deadline arms, and the search + timeout tasks spawn.
pub(crate) fn debounce_elapsed(app: &mut App, tag: String) -> Task<Message> {
    if tag.trim() != app.home.query.trim() {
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

    let metadata = app.metadata.clone();
    let search_query = query.clone();
    let search_task = Task::perform(
        async move {
            let results = run_search_query(&search_query, metadata).await;
            (search_query, results)
        },
        |(query, results)| Message::SearchFinished(query, results),
    );
    let timeout_task = Task::perform(
        async move {
            tokio::time::sleep(SEARCH_TIMEOUT).await;
            query
        },
        Message::SearchTimedOut,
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
    tag: String,
    results: Vec<SearchResult>,
) -> Task<Message> {
    if tag.trim() != app.home.query.trim() || app.home.query.trim().is_empty() {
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
pub(crate) fn search_timed_out(app: &mut App, tag: String) -> Task<Message> {
    if tag.trim() != app.home.query.trim() || !app.home.searching {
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
/// provider flow starts (Task 23 consumes `pending_search_result`).
pub(crate) fn result_clicked(app: &mut App, result: SearchResult) -> Task<Message> {
    app.home.clicked_app_id = Some(result.app_id.clone());
    app.home.pending_search_result = Some(result);
    app.home.dropdown_open = false;
    app.screen = Screen::ProviderFlow;
    Task::none()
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
    app.home.dropdown_open = false;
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

/// Cancel buttons: on the confirm page, back to the mode page; on
/// the mode page, close the flow. Mirrors the two Cancel handlers in
/// `showRemoveConfirm`/`showRemovePage`.
pub(crate) fn remove_cancelled(app: &mut App) -> Task<Message> {
    match app.home.remove.as_ref().map(|flow| flow.stage) {
        Some(RemoveStage::Confirm(_)) => {
            if let Some(flow) = &mut app.home.remove {
                flow.stage = RemoveStage::ModeChoice;
            }
        }
        Some(RemoveStage::ModeChoice) => {
            app.home.remove = None;
            app.screen = Screen::Home;
        }
        None => {}
    }
    Task::none()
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
    app.screen = Screen::Home;
    let steam_root = app.steam_path.clone().unwrap_or_default();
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

/// Esc chain from `simple.js`: dropdown first, then the remove flow
/// (the provider Back button), then the open panel.
pub(crate) fn escape_pressed(app: &mut App) -> Task<Message> {
    if app.home.dropdown_open {
        app.home.dropdown_open = false;
        return Task::none();
    }
    if app.home.remove.is_some() {
        return remove_cancelled(app);
    }
    if app.panel != Panel::None {
        app.panel = Panel::None;
    }
    Task::none()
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
const LIBRARY_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M4 4v16M8 7v13M12 4v16M16 6l4 14'/></svg>";
const FIXES_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M14.7 6.3a1 1 0 000 1.4l1.6 1.6a1 1 0 001.4 0l3.77-3.77a6 6 0 01-7.94 7.94l-6.91 6.91a2.12 2.12 0 01-3-3l6.91-6.91a6 6 0 017.94-7.94l-3.76 3.76z'/></svg>";
const SETTINGS_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.5' stroke-linecap='round' stroke-linejoin='round'><circle cx='12' cy='12' r='3'/><path d='M19.4 15a1.65 1.65 0 00.33 1.82l.06.06a2 2 0 01-2.83 2.83l-.06-.06a1.65 1.65 0 00-1.82-.33 1.65 1.65 0 00-1 1.51V21a2 2 0 01-4 0v-.09A1.65 1.65 0 009 19.4a1.65 1.65 0 00-1.82.33l-.06.06a2 2 0 01-2.83-2.83l.06-.06A1.65 1.65 0 004.6 15a1.65 1.65 0 00-1.51-1H3a2 2 0 010-4h.09A1.65 1.65 0 004.6 9a1.65 1.65 0 00-.33-1.82l-.06-.06a2 2 0 012.83-2.83l.06.06A1.65 1.65 0 0019.4 9a1.65 1.65 0 001.51 1H21a2 2 0 010 4h-.09a1.65 1.65 0 00-1.51 1z'/></svg>";
const TRASH_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M4 7h16M9 7V4h6v3M6 7l1 14h10l1-14'/></svg>";
const LINK_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M10 13a5 5 0 007.54.54l3-3a5 5 0 00-7.07-7.07l-1.72 1.71'/><path d='M14 11a5 5 0 00-7.54-.54l-3 3a5 5 0 007.07 7.07l1.71-1.71'/></svg>";
const CHEVRON_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.7' stroke-linecap='round' stroke-linejoin='round'><path d='M9 6l6 6-6 6'/></svg>";
const BACK_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.8' stroke-linecap='round' stroke-linejoin='round'><path d='M15 18l-6-6 6-6'/></svg>";

fn svg_handle(source: &'static str, cache: &'static OnceLock<svg::Handle>) -> svg::Handle {
    cache
        .get_or_init(|| svg::Handle::from_memory(source.as_bytes().to_vec()))
        .clone()
}

fn icon(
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

fn trash_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(TRASH_SVG, &HANDLE, size)
}

fn link_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(LINK_SVG, &HANDLE, size)
}

fn chevron_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(CHEVRON_SVG, &HANDLE, size)
}

fn back_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    icon(BACK_SVG, &HANDLE, size)
}

/// A 1 px row separator (the CSS `border-bottom` on all but the last
/// row; iced borders are uniform, so the line is its own element).
fn separator() -> Element<'static, Message> {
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

fn bold() -> Font {
    Font {
        weight: iced::font::Weight::Bold,
        ..Font::default()
    }
}

// ── Home view ───────────────────────────────────────────────────────

/// The Simple shell: 640 px column (title, search field with its
/// dropdown), plus the corner buttons — Discord top-right, Library /
/// Fixes / Settings stacked bottom-right, in Python's DOM/CSS order.
pub fn view(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let shell = column![
        container(text("NeoMidra").size(34).color(p.accent))
            .width(Length::Fill)
            .align_x(Alignment::Center),
        search_field(app),
    ]
    .spacing(28)
    .width(SHELL_WIDTH)
    .align_x(Alignment::Center);
    let body = container(shell)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .padding(Padding {
            top: 140.0,
            right: 24.0,
            bottom: 88.0,
            left: 24.0,
        });
    // `.simple-ui` padding is clamp(72px, 18vh, 168px) top; 140 px is
    // that clamp at the default 780 px window height.
    stack![body, corner_buttons()].into()
}

/// The search field with its dropdown stacked below it (the CSS
/// dropdown is absolutely positioned at `top: calc(100% - 16px)`).
fn search_field(app: &App) -> Element<'_, Message> {
    let input = text_input("Search for a game", &app.home.query)
        .on_input(Message::SearchQueryChanged)
        .width(Length::Fill)
        .padding(Padding {
            top: 18.0,
            right: 18.0,
            bottom: 18.0,
            left: 52.0,
        })
        .style(move |_theme: &iced::Theme, status: text_input::Status| {
            let p = theme::palette();
            let border_color = match status {
                text_input::Status::Focused { .. } => p.accent,
                _ => p.border,
            };
            text_input::Style {
                background: iced::Background::Color(p.surface),
                border: iced::Border {
                    color: border_color,
                    width: 1.0,
                    radius: 12.0.into(),
                },
                icon: iced::Color::TRANSPARENT,
                placeholder: p.muted,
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
    let field = stack![input, icon_overlay].width(Length::Fill);
    if !app.home.dropdown_open {
        return field.into();
    }
    // The CSS dropdown is absolutely positioned overlapping the
    // field's bottom 16 px; a stack layer would clamp it to the
    // field's height, so it flows directly under the field here
    // (the 16 px tuck is the only casualty — see the task report).
    column![field, container(dropdown_content(app)).width(Length::Fill),]
        .spacing(0)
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
                    // Static "…": iced has no rotating spinner widget;
                    // the CSS border spinner's motion is the casualty.
                    text("…").color(p.accent).size(16),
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
            background: Some(iced::Background::Color(p.surface)),
            border: iced::Border {
                color: p.border,
                width: 1.0,
                radius: 12.0.into(),
            },
            ..container::Style::default()
        });
    // Cap tall result lists at the CSS max-height and scroll inside;
    // short content (loading/empty/few rows) keeps its natural height.
    if !home.searching && home.results.len() > 8 {
        scrollable(boxed)
            .height(Length::Fixed(DROPDOWN_MAX_HEIGHT))
            .width(Length::Fill)
            .into()
    } else {
        boxed.into()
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
                background: Some(iced::Background::Color(Color::from_rgba(
                    1.0, 1.0, 1.0, 0.05,
                ))),
                border: iced::Border {
                    color: Color::from_rgba(1.0, 1.0, 1.0, 0.10),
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
        text(name).size(13).font(bold()).color(p.fg),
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
            container(text("DRM").size(11).font(bold()).color(p.accent))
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
        trailing = trailing.push(
            button(text("Remove").size(12).font(bold()))
                .on_press(Message::RemoveFromSearch(result.app_id.clone()))
                .padding(Padding {
                    top: 7.0,
                    right: 12.0,
                    bottom: 7.0,
                    left: 12.0,
                })
                .style(
                    move |_theme: &iced::Theme, _status: button::Status| button::Style {
                        background: Some(iced::Background::Color(Color::from_rgba(
                            1.0,
                            77.0 / 255.0,
                            79.0 / 255.0,
                            0.12,
                        ))),
                        border: iced::Border {
                            color: p.danger,
                            width: 1.0,
                            radius: 999.0.into(),
                        },
                        shadow: iced::Shadow::default(),
                        text_color: p.danger,
                        ..button::Style::default()
                    },
                ),
        );
    }
    if app.home.clicked_app_id.as_deref() == Some(result.app_id.as_str()) {
        // The row spinner (`simple-result-spinner`), static as above.
        trailing = trailing.push(text("…").color(p.accent).size(16));
    }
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
    .into()
}

/// The corner buttons: Discord top-right; Library, Fixes, Settings
/// stacked bottom-right (`.simple-cog*` positions: bottoms 130/76/22
/// with 44 px circles, i.e. 10 px gaps). Discord opens its invite;
/// the others open their (still scaffolded) panels.
fn corner_buttons() -> Element<'static, Message> {
    let discord = corner_button(
        discord_icon(20.0),
        Message::OpenUrl(DISCORD_URL.to_string()),
    );
    let library = corner_button(library_icon(20.0), Message::OpenPanel(Panel::Library));
    let fixes = corner_button(fixes_icon(20.0), Message::OpenPanel(Panel::Fixes));
    let settings = corner_button(settings_icon(20.0), Message::OpenPanel(Panel::Settings));
    let bottom_stack = container(column![library, fixes, settings].spacing(10))
        .width(Length::Fill)
        .align_x(Alignment::End)
        .padding(Padding {
            top: 0.0,
            right: 28.0,
            bottom: 22.0,
            left: 0.0,
        });
    container(
        column![
            container(discord)
                .width(Length::Fill)
                .align_x(Alignment::End)
                .padding(Padding {
                    top: 22.0,
                    right: 28.0,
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

fn corner_button(icon: svg::Svg<'static>, message: Message) -> Element<'static, Message> {
    let p = theme::palette();
    button(icon)
        .width(44.0)
        .height(44.0)
        .on_press(message)
        .style(move |_theme: &iced::Theme, status: button::Status| {
            let background = if status == button::Status::Hovered {
                Color::from_rgba(1.0, 1.0, 1.0, 0.14)
            } else {
                Color::from_rgba(1.0, 1.0, 1.0, 0.08)
            };
            button::Style {
                background: Some(iced::Background::Color(background)),
                border: iced::Border {
                    color: p.border,
                    width: 1.0,
                    radius: 22.0.into(),
                },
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
        RemoveStage::ModeChoice => remove_mode_body(flow),
        RemoveStage::Confirm(mode) => remove_confirm_body(flow, mode),
    };
    let shell = column![remove_head(), body]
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

/// `providerHead('Remove game')`: Back button + title.
fn remove_head() -> Element<'static, Message> {
    let p = theme::palette();
    let back = button(
        row![back_icon(14.0), text("Back").size(13).color(p.muted)]
            .spacing(6)
            .align_y(Alignment::Center),
    )
    .on_press(Message::RemoveCancelled)
    .padding(Padding {
        top: 8.0,
        right: 10.0,
        bottom: 8.0,
        left: 10.0,
    })
    .style(
        move |_theme: &iced::Theme, _status: button::Status| button::Style {
            background: Some(iced::Background::Color(p.surface)),
            border: iced::Border {
                color: p.border,
                width: 1.0,
                radius: 8.0.into(),
            },
            shadow: iced::Shadow::default(),
            text_color: p.muted,
            ..button::Style::default()
        },
    );
    container(
        row![back, text("Remove game").size(22).font(bold()).color(p.fg)]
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
fn remove_mode_body(flow: &RemoveFlow) -> Element<'_, Message> {
    let p = theme::palette();
    let question = row![
        text("How do you want to remove ").size(14).color(p.muted),
        text(flow.name.clone()).size(14).font(bold()).color(p.fg),
        text("?").size(14).color(p.muted),
    ]
    .align_y(Alignment::Center);
    let full = remove_choice(
        trash_icon(22.0),
        "Remove all files",
        "Permanently deletes the game files and its library entry. Cannot be undone.",
        RemoveMode::Full,
    );
    let applist = remove_choice(
        link_icon(22.0),
        "Unregister from Steam",
        "Removes the game from your Steam library. The files stay on disk.",
        RemoveMode::AppList,
    );
    let choices = container(column![full, separator(), applist].spacing(0))
        .width(Length::Fill)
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
        question,
        container(choices).padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        remove_actions(vec![secondary_button("Cancel", Message::RemoveCancelled)]),
    ]
    .width(Length::Fill)
    .into()
}

/// `showRemoveConfirm`: question, the chosen mode's title + blurb,
/// and Yes/Cancel. Cancel returns to the mode page (the update
/// handler owns that staging).
fn remove_confirm_body(flow: &RemoveFlow, mode: RemoveMode) -> Element<'_, Message> {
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
        text(flow.name.clone()).size(14).font(bold()).color(p.fg),
        text("?").size(14).color(p.muted),
    ]
    .align_y(Alignment::Center);
    let detail = if desc.is_empty() {
        format!("{title}.")
    } else {
        format!("{title}. {desc}")
    };
    let yes: Element<'static, Message> = {
        let p = theme::palette();
        button(text("Yes, remove it").size(14))
            .on_press(Message::RemoveConfirmed)
            .padding(Padding {
                top: 6.0,
                right: 20.0,
                bottom: 6.0,
                left: 20.0,
            })
            .height(44.0)
            .style(
                move |_theme: &iced::Theme, _status: button::Status| button::Style {
                    background: Some(iced::Background::Color(p.danger)),
                    border: iced::Border {
                        color: p.danger,
                        width: 1.0,
                        radius: 10.0.into(),
                    },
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
            secondary_button("Cancel", Message::RemoveCancelled)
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
                text(desc).size(13).color(p.muted),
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
    .style(
        move |_theme: &iced::Theme, _status: button::Status| button::Style {
            background: None,
            border: iced::Border::default(),
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        },
    )
    .into()
}

/// `.simple-provider-actions`: the trailing button row.
fn remove_actions(actions: Vec<Element<'_, Message>>) -> Element<'_, Message> {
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
fn secondary_button(label: &'static str, message: Message) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label).size(14))
        .on_press(message)
        .padding(Padding {
            top: 6.0,
            right: 18.0,
            bottom: 6.0,
            left: 18.0,
        })
        .height(44.0)
        .style(
            move |_theme: &iced::Theme, _status: button::Status| button::Style {
                background: Some(iced::Background::Color(p.surface)),
                border: iced::Border {
                    color: p.border,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                shadow: iced::Shadow::default(),
                text_color: p.fg,
                ..button::Style::default()
            },
        )
        .into()
}

#[cfg(test)]
mod tests {
    use crate::cover::cover_urls;
    use crate::state::{App, Message, RemoveStage, Screen, SearchKind};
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
        App::with_settings_for_test(settings, Some(steam_path))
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
        // A finish tagged for an older query is discarded, mirroring
        // `renderResults`' trimmed-query comparison in `simple.js`.
        let _task = app.update(Message::SearchFinished("porta".to_string(), vec![portal()]));
        assert!(app.home.results.is_empty());

        let _task = app.update(Message::SearchFinished(
            "portal".to_string(),
            vec![portal()],
        ));
        assert_eq!(app.home.results.len(), 1);
        assert_eq!(app.home.results[0].name, "Portal");

        // The comparison trims both sides, like Python's
        // `String(data.query || '').trim() !== input.value.trim()`.
        let _task = app.update(Message::SearchQueryChanged("  portal  ".to_string()));
        let _task = app.update(Message::SearchFinished(
            "portal".to_string(),
            vec![result("570", "Dota 2", false)],
        ));
        assert_eq!(app.home.results[0].name, "Dota 2");

        // Clearing the query closes the dropdown and drops the rows,
        // mirroring `runSearch`'s empty-query branch.
        let _task = app.update(Message::SearchQueryChanged(String::new()));
        let _task = app.update(Message::SearchDebounceElapsed(String::new()));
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
        let _task = app.update(Message::SearchDebounceElapsed("400".to_string()));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Resolve));
        assert!(app.home.searching);
        assert!(app.home.search_deadline.is_some());

        // A held-over debounce for a superseded query starts nothing.
        let _task = app.update(Message::SearchDebounceElapsed("40".to_string()));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Resolve));

        // Non-numeric queries go straight to suggestions.
        let _task = app.update(Message::SearchQueryChanged("portal".to_string()));
        let _task = app.update(Message::SearchDebounceElapsed("portal".to_string()));
        assert_eq!(app.home.last_search_kind, Some(SearchKind::Suggestions));

        // More than 10 digits, or digits mixed with letters: suggestions.
        for query in ["12345678901", "12a3"] {
            let _task = app.update(Message::SearchQueryChanged(query.to_string()));
            let _task = app.update(Message::SearchDebounceElapsed(query.to_string()));
            assert_eq!(
                app.home.last_search_kind,
                Some(SearchKind::Suggestions),
                "query {query:?}"
            );
        }

        // Leading zeros still count as a numeric AppID (the bridge
        // normalizes via `str(int(query))` in `resolve_app_id`).
        let _task = app.update(Message::SearchQueryChanged("0400".to_string()));
        let _task = app.update(Message::SearchDebounceElapsed("0400".to_string()));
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
        let _task = app.update(Message::SearchDebounceElapsed("portal".to_string()));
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
        let _task = app.update(Message::SearchDebounceElapsed("portal".to_string()));
        assert!(app.home.searching);
        assert!(app.home.search_deadline.is_some());

        // A stale timeout (older query) changes nothing.
        let _task = app.update(Message::SearchTimedOut("porta".to_string()));
        assert!(app.home.searching);
        assert!(!app.home.timed_out);

        // The live timeout lands on "Steam did not respond. Try again."
        // (the `timed_out` flag drives that copy in the view).
        let _task = app.update(Message::SearchTimedOut("portal".to_string()));
        assert!(!app.home.searching);
        assert!(app.home.timed_out);
        assert!(app.home.search_deadline.is_none());

        // A late finish still applies and clears the timeout, matching
        // `renderResults` clearing `_searchTimeout` on arrival.
        let _task = app.update(Message::SearchFinished(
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
}
