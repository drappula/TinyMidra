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

//! Library panel: every game NeoMidra added, with what Steam is doing
//! with it. Transliteration of `library_simple.js` (rows, the Online
//! Fix Steam-close prompt, and the three-mode remove flow) over the
//! Task 6 `list_games` scan — row order comes from the scan
//! (ready, update-needed, busy, downloading, incomplete, not
//! downloaded; then name), never re-sorted here.
//!
//! Deviations from the JS, deliberate:
//! - Play/Install open `steam://` URLs through the app-wide
//!   `url_opener` seam (the Task 23 ready-screen path) instead of the
//!   `open` crate the brief lists; the observable handler call is the
//!   same.
//! - The muted (not-ready) row CSS filter (grayscale + dim) has no
//!   iced analogue; those rows dim their name text instead, like the
//!   CSS `.fixes-row-muted .simple-result-name` rule alone.
//! - Covers always load, as in `library_simple.js` (the hide-store-
//!   images setting gates the home search rows only).
//! - Delete outcomes toast with the Python bridge's message verbatim
//!   (the generic `app.js` task toast), on success and failure alike;
//!   the pending-match guard still gates the list reload.
//! - Steam-close kills via sysinfo (`Process::kill`, TerminateProcess
//!   on Windows) where Python runs `taskkill /F /IM steam.exe` with a
//!   psutil fallback; the 10 s poll and failure copy are mirrored.

use crate::cover;
use crate::screens::home;
use crate::screens::provider_flow::{self, success_color};
use crate::screens::settings_screen::panel_head;
use crate::state::{App, FocusTarget, Message, Panel, Toast};
use crate::theme;
use iced::futures::StreamExt;
use iced::widget::{
    Space, button, column, container, image, mouse_area, row, scrollable, svg, text,
};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_core::library::{LibraryGame, Reason, list_games, sort_rank};
use neomidra_core::online_fix;
use neomidra_core::remove::{RemoveError, RemoveMode, delete_game};
use neomidra_core::settings::data_dir;
use neomidra_core::steam_path;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// How long the toggle worker waits for Steam to actually exit after
/// killing it (the bridge's 10 s poll at 0.5 s steps).
const STEAM_CLOSE_WAIT: Duration = Duration::from_secs(10);

/// The prompt's first line (`showSteamClosePrompt` in
/// `library_simple.js`).
pub const STEAM_CLOSE_MESSAGE: &str = "Steam must be closed to proceed.";

/// The prompt's explanation paragraph, with the game name woven in
/// exactly where the JS interpolates it.
pub(crate) fn steam_close_explanation(name: &str) -> String {
    format!(
        "Steam keeps its per-game launch options in memory and rewrites them when it shuts down, \
         so the flag cannot be saved while it is running. Continuing closes Steam; {name} can be \
         started again right after."
    )
}

/// `REASON_LABEL` in `library_simple.js`.
pub fn reason_label(reason: Reason) -> &'static str {
    match reason {
        Reason::NotDownloaded => "Not downloaded",
        Reason::Downloading => "Downloading",
        Reason::UpdateRequired => "Update needed",
        Reason::Busy => "Steam busy",
        Reason::Incomplete => "Incomplete",
        Reason::Ready => "Ready",
    }
}

/// The chip text (`rowLabel` in `library_simple.js`): ready games read
/// "Ready" whatever their reason.
pub(crate) fn row_label(game: &LibraryGame) -> &'static str {
    if game.ready {
        "Ready"
    } else {
        reason_label(game.reason)
    }
}

/// Which action buttons a row carries (`render` in
/// `library_simple.js`): Online Fix and Play only when installed,
/// Install only when not; the trash button always shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowActions {
    pub online_fix: bool,
    pub install: bool,
    pub play: bool,
}

pub(crate) fn row_actions(game: &LibraryGame) -> RowActions {
    let needs_update = game.reason == Reason::UpdateRequired;
    RowActions {
        online_fix: game.installed && !needs_update,
        install: !game.installed || needs_update,
        play: game.installed && !needs_update,
    }
}

/// The remove mode page's choices, in page order, with the exact
/// titles/descriptions from `showRemovePage`.
pub(crate) fn remove_mode_defs() -> [(RemoveMode, &'static str, &'static str); 3] {
    [
        (
            RemoveMode::Full,
            "Remove everything",
            "Deletes the game files, its manifest files and its Steam entry.",
        ),
        (
            RemoveMode::Manifests,
            "Remove manifests only",
            "Removes the game from Steam and deletes its manifest files. The game files stay on disk.",
        ),
        (
            RemoveMode::Files,
            "Remove game files only",
            "Deletes the game folder and marks the game as not installed in Steam. Manifests are kept, so installing it again reuses them.",
        ),
    ]
}

/// Whether any `steam.exe` process is alive (Python's
/// `_is_steam_running`: a process-name match, case-insensitive).
pub fn steam_running() -> bool {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes();
    sys.processes()
        .values()
        .any(|proc| proc.name().eq_ignore_ascii_case("steam.exe"))
}

/// Force-kill every `steam.exe`, mirroring Python's
/// `SteamProcess.kill` (`taskkill /F /IM steam.exe`, psutil fallback).
pub(crate) fn kill_steam_processes() {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes();
    for proc in sys.processes().values() {
        if proc.name().eq_ignore_ascii_case("steam.exe") {
            proc.kill();
        }
    }
}

/// Which library sub-page is showing (`render` / `showSteamClosePrompt`
/// / `showRemovePage` / `showRemoveConfirm` in `library_simple.js`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LibraryScreen {
    #[default]
    List,
    OnlineFixPrompt,
    RemoveMode,
    RemoveConfirm(RemoveMode),
}

/// Library panel state: the scanned rows (`None` while loading, like
/// the JS `_games = null`) and the sub-page the panel is showing.
#[derive(Clone, Debug, Default)]
pub struct LibraryState {
    pub games: Option<Vec<LibraryGame>>,
    pub screen: LibraryScreen,
    /// The game the prompt / remove pages act on (the JS captured
    /// `game` / `_pendingRemoval`).
    pub pending: Option<LibraryGame>,
    /// App ids whose Online Fix toggle is in flight (the JS `is-busy`
    /// class); clicks on those rows are ignored.
    pub busy_online_fix: HashSet<String>,
    /// A remove confirmation has fired its deletion task; the confirm
    /// page stays up until the finish reloads the list.
    pub deleting: bool,
}

fn reset_focus(app: &mut App) {
    app.focus_target = None;
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    app.guide_key_focused = false;
}

fn steam_is_running(app: &App) -> bool {
    app.steam_running_override.unwrap_or_else(steam_running)
}

fn find_game(app: &App, app_id: &str) -> Option<LibraryGame> {
    app.library
        .games
        .as_ref()
        .and_then(|games| games.iter().find(|game| game.app_id == app_id).cloned())
}

fn push_toast(app: &mut App, text: String) {
    app.toasts.push(Toast {
        text,
        shown_at: std::time::Instant::now(),
    });
}

// ── Message handling ────────────────────────────────────────────────

/// `LibraryUI.open`: panel open, cached scan dropped, loading rows,
/// then the list task. Reopening always rescans.
pub(crate) fn opened(app: &mut App) -> Task<Message> {
    app.panel = Panel::Library;
    // A fresh open supersedes any toggle stream from a previous visit.
    app.library_generation.fetch_add(1, Ordering::SeqCst);
    app.library = LibraryState::default();
    reset_focus(app);
    if app.steam_path.is_none() {
        // Unreachable from the Home screen (which requires a path),
        // but the empty state beats a forever-loading panel.
        tracing::warn!("library opened with no Steam path resolved");
        app.library.games = Some(Vec::new());
        return Task::none();
    }
    load_task(app)
}

/// Spawn the `list_games` scan (the bridge's `library_list_games`),
/// tagged with the current library generation so a scan landing
/// after the panel closed/reopened is dropped as stale (the search
/// generation pattern).
fn load_task(app: &App) -> Task<Message> {
    let Some(root) = app.steam_path.clone() else {
        return Task::none();
    };
    let generation = app.library_generation.load(Ordering::SeqCst);
    Task::perform(
        async move {
            let paths = steam_path::libraries(&root);
            list_games(&paths)
        },
        move |games| Message::LibraryLoaded(generation, games),
    )
}

/// The scan landed: store the rows and kick off their covers (the JS
/// `bindRows` `setCover` walk), deduped against the cache. A stale
/// generation (panel closed/reopened since the scan spawned) drops
/// the rows instead of landing on a freshly opened panel whose own
/// reload is already in flight.
pub(crate) fn loaded(app: &mut App, generation: u64, mut games: Vec<LibraryGame>) -> Task<Message> {
    let current = app.library_generation.load(Ordering::SeqCst);
    if generation != current {
        tracing::debug!(
            "library: dropping stale scan (generation {generation} != current {current}, {} row(s) discarded)",
            games.len()
        );
        return Task::none();
    }
    // Python's `_resolve_name` puts the shared game-list (store)
    // name first, ahead of the ACF/lua-comment fallbacks the core
    // scan already applied — mirror that here, where the bundled
    // metadata is available, then re-sort by the resolved names.
    for game in &mut games {
        if let Ok(app_id) = game.app_id.parse::<u32>()
            && let Some(name) = app.metadata.app_name(app_id)
        {
            game.name = name;
        }
    }
    games.sort_by(|a, b| {
        sort_rank(a)
            .cmp(&sort_rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    let ids: Vec<String> = games.iter().map(|game| game.app_id.clone()).collect();
    app.library.games = Some(games);
    let mut tasks = Vec::new();
    for app_id in ids {
        if app.covers.contains_key(&app_id) || app.covers_pending.contains(&app_id) {
            continue;
        }
        app.covers_pending.insert(app_id.clone());
        tasks.push(Task::perform(
            async move {
                let bytes = cover::fetch_cover(&app_id).await;
                (app_id, bytes)
            },
            |(app_id, bytes)| Message::CoverLoaded(app_id, bytes),
        ));
    }
    Task::batch(tasks)
}

/// A row's Play button (`Bridge.call('open_url', 'steam://rungameid/…')`).
pub(crate) fn play_game(app: &mut App, app_id: &str) -> Task<Message> {
    let opener = app.url_opener.clone();
    opener(&format!("steam://rungameid/{app_id}"));
    Task::none()
}

/// A row's Install button (`open_steam_install`).
pub(crate) fn install_in_steam(app: &mut App, app_id: &str) -> Task<Message> {
    let opener = app.url_opener.clone();
    opener(&format!("steam://install/{app_id}"));
    Task::none()
}

/// A row's Online Fix button: busy clicks are ignored; with Steam
/// running the close prompt opens instead of toggling.
pub(crate) fn online_fix_clicked(app: &mut App, app_id: String) -> Task<Message> {
    if app.library.busy_online_fix.contains(&app_id) {
        return Task::none();
    }
    let Some(game) = find_game(app, &app_id) else {
        return Task::none();
    };
    if !game.installed {
        return Task::none();
    }
    if steam_is_running(app) {
        app.library.pending = Some(game);
        app.library.screen = LibraryScreen::OnlineFixPrompt;
        reset_focus(app);
        Task::none()
    } else {
        start_toggle(app, &game)
    }
}

/// The prompt's "Close Steam and continue": back to the cached list,
/// then the same toggle task as the direct path.
pub(crate) fn online_fix_steam_close_confirmed(app: &mut App, app_id: String) -> Task<Message> {
    let game = find_game(app, &app_id).or_else(|| {
        app.library
            .pending
            .clone()
            .filter(|game| game.app_id == app_id)
    });
    let Some(game) = game else {
        return Task::none();
    };
    app.library.pending = None;
    app.library.screen = LibraryScreen::List;
    reset_focus(app);
    start_toggle(app, &game)
}

/// Spawn the toggle worker on its own thread (it can spend seconds
/// waiting for Steam to exit), lazily on the stream's first poll, and
/// drop its result if the panel was closed/reopened meanwhile (the
/// reload on reopen re-reads the file, so nothing is lost).
fn start_toggle(app: &mut App, game: &LibraryGame) -> Task<Message> {
    let Some(root) = app.steam_path.clone() else {
        tracing::warn!(
            "online fix toggle for {} aborted: no Steam path",
            game.app_id
        );
        return Task::none();
    };
    app.library.busy_online_fix.insert(game.app_id.clone());
    let app_id = game.app_id.clone();
    let running_override = app.steam_running_override;
    let killer = app.steam_killer.clone();
    use iced::futures::channel::mpsc;
    let (sender, receiver) = mpsc::channel::<Message>(16);
    let mut receiver = Some(receiver);
    let stream =
        iced::futures::stream::once(iced::futures::future::ready(())).flat_map(move |()| {
            let receiver = receiver.take().expect("spawn stream polled once");
            let task_root = root.clone();
            let task_app_id = app_id.clone();
            let task_killer = killer.clone();
            let task_sender = sender.clone();
            std::thread::spawn(move || {
                let result = perform_toggle(
                    &task_root,
                    &task_app_id,
                    running_override,
                    &*task_killer,
                    STEAM_CLOSE_WAIT,
                );
                let message = match result {
                    Ok(enabled) => Message::OnlineFixToggled(task_app_id, enabled),
                    Err(text) => Message::OnlineFixToggleFailed(task_app_id, text),
                };
                let mut tx = task_sender;
                if let Err(send_err) = tx.try_send(message) {
                    tracing::debug!("library: online-fix toggle result dropped: {send_err}");
                }
            });
            receiver
        });
    let generation = app.library_generation.clone();
    let captured = generation.load(Ordering::SeqCst);
    Task::stream(provider_flow::generation_guard(
        stream, generation, captured,
    ))
}

/// The toggle itself: close Steam first when it is running (kill,
/// then poll up to `max_wait`), flip the `-onlinefix` token, and
/// report the re-read state — the Python bridge's `_bridge_toggle_
/// online_fix` + `toggle_online_fix` pair, copy verbatim. The file is
/// read fresh after the Steam-close wait (Python's `toggle_online_
/// fix` reads current launch options at toggle time), so a flag
/// changed behind the panel's back flips from the file, not from the
/// click-time row snapshot. The caller (production worker) passes the
/// real process probe and killer; the seams keep tests off the real
/// process table.
pub(crate) fn perform_toggle(
    steam_path: &Path,
    app_id: &str,
    running_override: Option<bool>,
    kill: &dyn Fn(),
    max_wait: Duration,
) -> Result<bool, String> {
    let is_running = || running_override.unwrap_or_else(steam_running);
    if is_running() {
        kill();
        let mut waited = Duration::ZERO;
        while is_running() && waited < max_wait {
            let step = Duration::from_millis(500).min(max_wait - waited);
            std::thread::sleep(step);
            waited += step;
        }
        if is_running() {
            return Err(
                "Steam did not close in time. Close it manually and try again.".to_string(),
            );
        }
    }
    let enabled = online_fix::is_enabled(steam_path, app_id);
    online_fix::set_enabled(steam_path, app_id, !enabled)
        .map_err(|_| "Failed to write localconfig.vdf — see log".to_string())?;
    Ok(online_fix::is_enabled(steam_path, app_id))
}

/// `applyRowState`: just this row's button flips (no rescan), busy
/// clears, and the bridge's success message toasts.
pub(crate) fn online_fix_toggled(app: &mut App, app_id: String, enabled: bool) -> Task<Message> {
    app.library.busy_online_fix.remove(&app_id);
    if let Some(games) = &mut app.library.games {
        for game in games.iter_mut() {
            if game.app_id == app_id {
                game.online_fix = enabled;
            }
        }
    }
    let state = if enabled { "enabled" } else { "disabled" };
    push_toast(
        app,
        format!("LC Online Fix {state} for App {app_id}. Start Steam to apply."),
    );
    Task::none()
}

/// `clearBusy`: the row keeps its state; the failure message toasts.
pub(crate) fn online_fix_toggle_failed(
    app: &mut App,
    app_id: String,
    text: String,
) -> Task<Message> {
    app.library.busy_online_fix.remove(&app_id);
    push_toast(app, text);
    Task::none()
}

/// A row's trash button (`showRemovePage`): capture the game, open
/// the mode page.
pub(crate) fn remove_from_library(app: &mut App, app_id: String) -> Task<Message> {
    let Some(game) = find_game(app, &app_id) else {
        return Task::none();
    };
    app.library.pending = Some(game);
    app.library.screen = LibraryScreen::RemoveMode;
    app.library.deleting = false;
    reset_focus(app);
    Task::none()
}

/// A mode choice clicked: advance to that mode's confirm page.
pub(crate) fn remove_mode_picked(app: &mut App, mode: RemoveMode) -> Task<Message> {
    if app.library.screen == LibraryScreen::RemoveMode && app.library.pending.is_some() {
        app.library.screen = LibraryScreen::RemoveConfirm(mode);
        app.focus_target = None;
    }
    Task::none()
}

/// Cancel buttons: the confirm page returns to the mode page; the
/// prompt and mode page return to the list (the JS re-renders).
pub(crate) fn cancel_pressed(app: &mut App) -> Task<Message> {
    match app.library.screen {
        LibraryScreen::RemoveConfirm(_) => {
            app.library.screen = LibraryScreen::RemoveMode;
        }
        LibraryScreen::OnlineFixPrompt | LibraryScreen::RemoveMode => {
            app.library.screen = LibraryScreen::List;
            app.library.pending = None;
        }
        LibraryScreen::List => {}
    }
    app.focus_target = None;
    Task::none()
}

/// "Yes, remove it": fire the deletion task and stay on the confirm
/// page until it reports (the JS yes handler never navigates).
pub(crate) fn remove_confirmed(app: &mut App) -> Task<Message> {
    let LibraryScreen::RemoveConfirm(mode) = app.library.screen else {
        return Task::none();
    };
    if app.library.deleting {
        return Task::none();
    }
    // A pending game that is gone from the rows (or no longer pending
    // at all) has nothing to confirm against: fall back to the list
    // instead of stranding the user on a dead prompt.
    let game = app
        .library
        .pending
        .clone()
        .filter(|game| find_game(app, &game.app_id).is_some());
    let Some(game) = game else {
        app.library.pending = None;
        app.library.screen = LibraryScreen::List;
        app.library.deleting = false;
        app.focus_target = None;
        return Task::none();
    };
    let Some(root) = app.steam_path.clone() else {
        tracing::warn!(
            "library remove for {} aborted: no Steam path resolved",
            game.app_id
        );
        return Task::none();
    };
    app.library.deleting = true;
    let app_id = game.app_id.clone();
    let task_app_id = app_id.clone();
    let generation = app.library_generation.load(Ordering::SeqCst);
    Task::perform(
        async move { perform_delete(&root, &task_app_id, &game.path, mode) },
        move |result| Message::LibraryRemoveFinished(generation, app_id.clone(), result),
    )
}

/// The deletion itself, shared by the confirm task and the tests.
/// Returns the Python bridge's `(success, message)` pair as
/// `Ok(message)` / `Err(message)` so the finish handler can toast it
/// verbatim like the generic `app.js` task toast. The pre-state the
/// per-mode success messages depend on (folder present, ACF present,
/// Python-glob manifest count) is sampled before the core delete.
pub(crate) fn perform_delete(
    steam_path: &Path,
    app_id: &str,
    game_path: &Path,
    mode: RemoveMode,
) -> Result<String, String> {
    let folder_existed = !game_path.as_os_str().is_empty() && game_path.is_dir();
    let acf_existed = steam_path::libraries(steam_path).iter().any(|lib| {
        lib.join("steamapps")
            .join(format!("appmanifest_{app_id}.acf"))
            .is_file()
    });
    let purged = python_purged_manifest_count(steam_path, app_id);
    delete_game(steam_path, app_id, game_path, mode).map_err(|err| match err {
        RemoveError::InvalidAppId(_) => "Invalid App ID".to_string(),
        RemoveError::NoGamePath => "No install folder is recorded for this game".to_string(),
        RemoveError::FolderRemovalFailed { source, .. } => {
            format!("Could not delete the game folder: {source}")
        }
        RemoveError::InvalidSteamPath(path) => format!("invalid Steam path: {}", path.display()),
    })?;
    Ok(match mode {
        RemoveMode::Files => {
            if folder_existed {
                "Game files deleted and Steam now lists the game as not installed. \
                 Manifests are kept, so installing it again reuses them."
                    .to_string()
            } else {
                "Game files were already gone; manifests and the Steam entry are untouched."
                    .to_string()
            }
        }
        RemoveMode::Manifests => format!(
            "Removed from Steam and deleted {purged} manifest file(s). \
             The game files are still on disk."
        ),
        RemoveMode::Full => {
            if acf_existed || folder_existed {
                "Game removed and deleted from disk. \
                 Restart Steam if it still shows in the library."
                    .to_string()
            } else {
                "Removed from library (game folder not found or already gone). \
                 Restart Steam if it still shows in the library."
                    .to_string()
            }
        }
        // Not offered on the library page; the bridge's applist-ok
        // copy (its Lua removal succeeded) for completeness.
        RemoveMode::AppList => {
            "Removed from library. If the game still shows in Steam, restart Steam \
             (or run Auto LC Setup if you haven't yet)."
                .to_string()
        }
    })
}

/// Every `addappid(<id>)` number in Lua `text` (Python's
/// `parse_lua_contents` depot list, approximated by the raw scan).
fn addappid_ids(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C);
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("addappid") {
        let mut i = pos + rel + "addappid".len();
        while i < bytes.len() && is_ws(bytes[i]) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            pos = i;
            continue;
        }
        i += 1;
        while i < bytes.len() && is_ws(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if start < i {
            out.push(text[start..i].to_string());
        }
        pos = i;
    }
    out
}

/// The manifests-mode success message's count: `<depot>_*.manifest`
/// files across the staging dir, `depotcache`, and `config/depotcache`
/// for the app and the depots named in the cwd `saved_lua` copy —
/// Python's purge glob, sampled before the core delete runs.
fn python_purged_manifest_count(steam_path: &Path, app_id: &str) -> usize {
    let mut depots = vec![app_id.to_string()];
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(text) =
            std::fs::read_to_string(cwd.join("saved_lua").join(format!("{app_id}.lua")))
    {
        for id in addappid_ids(&text) {
            if !depots.contains(&id) {
                depots.push(id);
            }
        }
    }
    let dirs = [
        data_dir().join("manifests"),
        steam_path.join("depotcache"),
        steam_path.join("config").join("depotcache"),
    ];
    let mut count = 0;
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if depots
                .iter()
                .any(|depot| name.starts_with(&format!("{depot}_")) && name.ends_with(".manifest"))
            {
                count += 1;
            }
        }
    }
    count
}

/// The delete task's finish, in two layers like Python: the bridge
/// message always toasts (the generic `app.js` task toast, success
/// and failure alike), and only the pending game's finish reloads
/// the list (`onTask`'s delete_game branch — pending clears, rows
/// drop to loading, reload runs). Other finishes don't reload.
pub(crate) fn remove_finished(
    app: &mut App,
    generation: u64,
    app_id: String,
    result: Result<String, String>,
) -> Task<Message> {
    match &result {
        Ok(message) => push_toast(app, message.clone()),
        Err(message) => {
            tracing::warn!("library remove failed for {app_id}: {message}");
            push_toast(app, message.clone());
        }
    }
    let current = app.library_generation.load(Ordering::SeqCst);
    if generation != current {
        tracing::debug!(
            "library: dropping stale remove finish for app {app_id} (generation {generation} != current {current})"
        );
        return Task::none();
    }
    let is_pending = app
        .library
        .pending
        .as_ref()
        .is_some_and(|game| game.app_id == app_id);
    if !is_pending {
        return Task::none();
    }
    app.library.pending = None;
    app.library.deleting = false;
    app.library.screen = LibraryScreen::List;
    app.library.games = None;
    app.focus_target = None;
    load_task(app)
}

/// The panel closed (Back button / Esc / focus activation): suspend
/// the toggle generation so a late result cannot land on the next
/// visit. The worker thread itself runs to completion either way,
/// like the Python bridge task.
pub(crate) fn panel_closed(app: &mut App) {
    app.library_generation.fetch_add(1, Ordering::SeqCst);
}

/// Tab order on the library panel (DOM order): head Back first, then
/// the current sub-page's controls.
pub(crate) fn focus_targets(app: &App) -> Vec<FocusTarget> {
    let mut targets = vec![FocusTarget::PanelClose];
    match app.library.screen {
        LibraryScreen::List => {
            if let Some(games) = &app.library.games {
                for game in games {
                    let actions = row_actions(game);
                    if actions.online_fix {
                        targets.push(FocusTarget::LibraryOnlineFix(game.app_id.clone()));
                    }
                    if actions.install {
                        targets.push(FocusTarget::LibraryInstall(game.app_id.clone()));
                    }
                    if actions.play {
                        targets.push(FocusTarget::LibraryPlay(game.app_id.clone()));
                    }
                    targets.push(FocusTarget::LibraryRemove(game.app_id.clone()));
                }
            }
        }
        LibraryScreen::OnlineFixPrompt => {
            targets.push(FocusTarget::LibraryCancel);
            targets.push(FocusTarget::LibraryOnlineFixConfirm);
        }
        LibraryScreen::RemoveMode => {
            for (mode, _, _) in remove_mode_defs() {
                targets.push(FocusTarget::LibraryRemoveChoice(mode));
            }
            targets.push(FocusTarget::LibraryCancel);
        }
        LibraryScreen::RemoveConfirm(_) => {
            targets.push(FocusTarget::LibraryCancel);
            targets.push(FocusTarget::LibraryRemoveYes);
        }
    }
    targets
}

// ── Views ───────────────────────────────────────────────────────────

pub fn view(app: &App) -> Element<'_, Message> {
    let title = match app.library.screen {
        LibraryScreen::List => "Library".to_string(),
        LibraryScreen::OnlineFixPrompt => "Online Fix".to_string(),
        LibraryScreen::RemoveMode | LibraryScreen::RemoveConfirm(_) => match &app.library.pending {
            Some(game) => format!("Remove {}", game.name),
            None => "Remove game".to_string(),
        },
    };
    let head = panel_head(
        &title,
        Message::ClosePanel,
        false,
        app.focus_target == Some(FocusTarget::PanelClose),
    );
    let body = match app.library.screen {
        LibraryScreen::List => list_body(app),
        LibraryScreen::OnlineFixPrompt => prompt_body(app),
        LibraryScreen::RemoveMode => remove_mode_body(app),
        LibraryScreen::RemoveConfirm(mode) => remove_confirm_body(app, mode),
    };
    let shell = column![head, body]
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
            .id("library-scroll")
            .on_scroll(|vp| home::scroll_bounds_message("library-scroll", vp))
            .direction(home::slim_scrollbars())
            .style(home::slim_scrollbar_style)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_scroll(|delta| home::wheel_pending_message("library-scroll", delta))
    .into()
}

/// The list page: loading copy, empty copy, or the row card.
fn list_body(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let Some(games) = &app.library.games else {
        return row![
            home::spinner(18.0),
            text("Reading your library…").color(p.fg).size(14),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into();
    };
    if games.is_empty() {
        return text(
            "No games added through NeoMidra yet. \
             Search for a game on the home screen to add one.",
        )
        .size(14)
        .color(p.muted)
        .into();
    }
    let mut rows = column![].spacing(0);
    for (index, game) in games.iter().enumerate() {
        if index > 0 {
            rows = rows.push(home::separator());
        }
        rows = rows.push(library_row(app, game));
    }
    let card = container(rows)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0));
    // `.fixes-list { margin-top: 12px }`.
    container(card)
        .width(Length::Fill)
        .padding(Padding {
            top: 12.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .into()
}

/// One library row: cover tile, name + status chip, then the Online
/// Fix toggle / Install / Play / trash controls the JS renders.
fn library_row<'a>(app: &'a App, game: &'a LibraryGame) -> Element<'a, Message> {
    let p = theme::palette();
    let tile: Element<'_, Message> = if let Some(handle) = app.covers.get(&game.app_id) {
        image(handle.clone())
            .width(53.0)
            .height(35.0)
            .content_fit(iced::ContentFit::Cover)
            .border_radius(4.0)
            .into()
    } else {
        container(Space::new()).width(53.0).height(35.0).into()
    };
    let cover_box =
        container(tile)
            .width(53.0)
            .height(35.0)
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
    // Muted rows dim the name (the CSS grayscale filter has no iced
    // analogue — see the module docs).
    let name_color = if game.ready { p.fg } else { p.muted };
    let text_column = column![
        text(game.name.clone())
            .size(14)
            .font(home::semibold())
            .color(name_color),
        status_chip(game),
    ]
    .spacing(3)
    .width(Length::Fill);
    let mut trailing = row![].spacing(11).align_y(Alignment::Center);
    let actions = row_actions(game);
    if actions.online_fix {
        trailing = trailing.push(online_fix_button(app, game));
    }
    if actions.install {
        trailing = trailing.push(row_icon_button(
            download_icon(16.0),
            Message::InstallInSteam(game.app_id.clone()),
            app.focus_target == Some(FocusTarget::LibraryInstall(game.app_id.clone())),
            p.muted,
            p.accent,
            Some(p.accent_soft),
        ));
    }
    if actions.play {
        // `.simple-play` rests at the success color already.
        trailing = trailing.push(row_icon_button(
            play_icon(16.0),
            Message::PlayGame(game.app_id.clone()),
            app.focus_target == Some(FocusTarget::LibraryPlay(game.app_id.clone())),
            success_color(),
            success_color(),
            Some(success_soft()),
        ));
    }
    trailing = trailing.push(row_icon_button(
        trash_icon(16.0),
        Message::RemoveFromLibrary(game.app_id.clone()),
        app.focus_target == Some(FocusTarget::LibraryRemove(game.app_id.clone())),
        p.muted,
        p.danger,
        Some(danger_soft()),
    ));
    container(
        row![cover_box, text_column, trailing]
            .spacing(13)
            .align_y(Alignment::Center)
            .padding(Padding {
                top: 8.0,
                right: 13.0,
                bottom: 8.0,
                left: 13.0,
            })
            .width(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fixed(59.0))
    .center_y(Length::Fixed(59.0))
    .into()
}

fn success_soft() -> Color {
    theme::palette().success_soft
}

/// Yellow used by the update-needed and busy status chips.
fn warning_color() -> Color {
    Color::from_rgb8(0xf5, 0xc5, 0x42)
}

/// Animated yellow/black hazard bar for the busy chip: 16 pre-baked SVG
/// frames shifting the diagonal stripes left to right, advanced by the
/// frame-tick subscription (like the loading spinner).
fn busy_marker() -> Element<'static, Message> {
    static FRAMES: OnceLock<Vec<svg::Handle>> = OnceLock::new();
    let frames = FRAMES.get_or_init(|| {
        const FRAMES_COUNT: usize = 16;
        const STRIPE_PERIOD: f32 = 8.0;
        (0..FRAMES_COUNT)
            .map(|frame| {
                let phase = frame as f32 * STRIPE_PERIOD / FRAMES_COUNT as f32;
                let mut stripes = String::new();
                let mut x = -16.0 + phase - STRIPE_PERIOD;
                while x < 32.0 {
                    stripes.push_str(&format!(
                        "<polygon points='{:.2},8 {:.2},8 {:.2},0 {:.2},0' fill='#f5c542'/>",
                        x,
                        x + 4.0,
                        x + 12.0,
                        x + 8.0
                    ));
                    x += STRIPE_PERIOD;
                }
                let svg = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 28 8'>\
                     <defs><clipPath id='c'><rect width='28' height='8' rx='2'/></clipPath></defs>\
                     <g clip-path='url(#c)'><rect width='28' height='8' fill='#14120c'/>{stripes}</g></svg>"
                );
                svg::Handle::from_memory(svg.into_bytes())
            })
            .collect::<Vec<_>>()
    });
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let idx = ((now_ms / 33) % frames.len() as u128) as usize;
    svg::Svg::new(frames[idx].clone())
        .width(28.0)
        .height(8.0)
        .into()
}

fn danger_soft() -> Color {
    theme::palette().danger_soft
}

/// Ghosting via alpha, compensated for wgpu linear blending over the
/// card backdrop these rows sit on (all callers are library rows).
fn with_alpha(color: Color, alpha: f32) -> Color {
    theme::blend_over(
        Color::from_rgba(color.r, color.g, color.b, alpha),
        theme::card_bg(),
    )
}

/// The `.fixes-chip`: ready games get a check, not-downloaded an ×,
/// busy an animated yellow/black construction bar, everything else the
/// CSS dot (`currentColor`). Update-needed and busy chips are yellow.
fn status_chip(game: &LibraryGame) -> Element<'static, Message> {
    let p = theme::palette();
    let is_busy = game.reason == Reason::Busy;
    let is_yellow = matches!(game.reason, Reason::UpdateRequired | Reason::Busy);
    let (fg, bg, border) = if game.ready {
        (
            success_color(),
            iced::Background::Color(success_soft()),
            theme::blend_over(
                Color::from_rgba(95.0 / 255.0, 208.0 / 255.0, 138.0 / 255.0, 0.35),
                theme::card_bg(),
            ),
        )
    } else if is_yellow {
        let yellow = warning_color();
        (
            yellow,
            iced::Background::Color(theme::blend_over(
                Color::from_rgba(yellow.r, yellow.g, yellow.b, 0.12),
                theme::card_bg(),
            )),
            theme::blend_over(
                Color::from_rgba(yellow.r, yellow.g, yellow.b, 0.35),
                theme::card_bg(),
            ),
        )
    } else {
        (
            p.muted,
            iced::Background::Color(theme::white_blend_over(0.045, theme::card_bg())),
            theme::white_blend_over(0.10, theme::card_bg()),
        )
    };
    let marker: Element<'static, Message> = if game.ready {
        check_icon(11.0).into()
    } else if game.reason == Reason::NotDownloaded {
        x_icon(11.0).into()
    } else if is_busy {
        busy_marker()
    } else {
        container(Space::new())
            .width(5.5)
            .height(5.5)
            .style(move |_theme: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(fg)),
                border: iced::Border {
                    radius: 3.0.into(),
                    ..iced::Border::default()
                },
                ..container::Style::default()
            })
            .into()
    };
    container(
        row![
            marker,
            text(row_label(game))
                .size(12)
                .font(home::semibold())
                .color(fg)
        ]
        .spacing(7)
        .align_y(Alignment::Center),
    )
    .padding(Padding {
        top: 2.0,
        right: 10.0,
        bottom: 2.0,
        left: 10.0,
    })
    .style(move |_theme: &iced::Theme| container::Style {
        background: Some(bg),
        border: iced::Border {
            color: border,
            width: 1.0,
            radius: 999.0.into(),
        },
        ..container::Style::default()
    })
    .into()
}

/// `.simple-onlinefix`: the pressed (`is-on`) state is the only
/// legend; `is-busy` dims everything to 55%.
fn online_fix_button(app: &App, game: &LibraryGame) -> Element<'static, Message> {
    let p = theme::palette();
    let on = game.online_fix;
    let busy = app.library.busy_online_fix.contains(&game.app_id);
    let focused = app.focus_target == Some(FocusTarget::LibraryOnlineFix(game.app_id.clone()));
    let (mut text_color, mut background, mut border_color) = if on {
        (
            p.accent,
            Some(iced::Background::Color(p.accent_soft)),
            p.accent,
        )
    } else {
        (p.muted, None, p.border)
    };
    if busy {
        text_color = with_alpha(text_color, 0.55);
        border_color = with_alpha(border_color, 0.55);
        background = background.map(|bg| match bg {
            iced::Background::Color(color) => iced::Background::Color(with_alpha(color, 0.55)),
            other => other,
        });
    }
    button(text("Online Fix").size(13).font(home::semibold()))
        .on_press(Message::OnlineFixClicked(game.app_id.clone()))
        .padding(Padding {
            top: 7.0,
            right: 11.0,
            bottom: 7.0,
            left: 11.0,
        })
        .style(move |_theme: &iced::Theme, status: button::Status| {
            let hovered = home::is_hovered(status) && !busy;
            button::Style {
                background,
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: if hovered && !on {
                            p.muted
                        } else {
                            border_color
                        },
                        width: 1.0,
                        radius: 9.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: if hovered && !on {
                    with_alpha(p.fg, if busy { 0.55 } else { 1.0 })
                } else {
                    text_color
                },
                ..button::Style::default()
            }
        })
        .into()
}

/// The 31×31 transparent row icon buttons (`.simple-trash` /
/// `.simple-install` / `.simple-play`). The baked-color SVG cannot
/// shift on hover like the CSS `currentColor` does; the text color
/// and hover wash still track it.
fn row_icon_button(
    icon: svg::Svg<'static>,
    message: Message,
    focused: bool,
    fg: Color,
    hover_fg: Color,
    hover_bg: Option<Color>,
) -> Element<'static, Message> {
    button(icon)
        .width(31.0)
        .height(31.0)
        .padding(7.0)
        .on_press(message)
        .style(move |_theme: &iced::Theme, status: button::Status| {
            let hovered = home::is_hovered(status);
            button::Style {
                background: if hovered {
                    hover_bg.map(iced::Background::Color)
                } else {
                    None
                },
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: Color::TRANSPARENT,
                        width: 1.0,
                        radius: 9.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color: if hovered { hover_fg } else { fg },
                ..button::Style::default()
            }
        })
        .into()
}

/// A `.simple-primary` button (accent fill, or danger for the remove
/// confirmation's `is-danger`).
fn primary_button(
    label: &str,
    message: Message,
    focused: bool,
    fill: Color,
    hover_fill: Color,
    border_color: Color,
    text_color: Color,
) -> Element<'static, Message> {
    let p = theme::palette();
    let accent_fill = fill == p.accent;
    button(text(label.to_string()).size(14).align_y(Alignment::Center))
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
                // Accent primaries take the sheen gradient + warm
                // glow (`.simple-primary`); danger keeps its flat
                // fill with the same glow shadow.
                background: Some(if accent_fill {
                    theme::primary_fill(home::is_hovered(status))
                } else {
                    iced::Background::Color(if home::is_hovered(status) {
                        hover_fill
                    } else {
                        fill
                    })
                }),
                border: home::focus_ring(
                    focused,
                    iced::Border {
                        color: if accent_fill {
                            theme::white_blend_over(0.18, theme::palette().accent)
                        } else {
                            border_color
                        },
                        width: 1.0,
                        radius: 10.0.into(),
                    },
                ),
                shadow: iced::Shadow::default(),
                text_color,
                ..button::Style::default()
            },
        )
        .into()
}

/// The Online Fix prompt body (both paragraphs + Cancel / confirm).
fn prompt_body(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let pending = app.library.pending.clone();
    let name = pending
        .as_ref()
        .map(|game| game.name.clone())
        .unwrap_or_default();
    let app_id = pending
        .as_ref()
        .map(|game| game.app_id.clone())
        .unwrap_or_default();
    column![
        text(STEAM_CLOSE_MESSAGE)
            .size(14)
            .line_height(1.6)
            .color(p.muted),
        container(
            text(steam_close_explanation(&name))
                .size(14)
                .line_height(1.6)
                .color(p.muted),
        )
        .padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        home::remove_actions(vec![
            home::secondary_button(
                "Cancel",
                Message::LibraryCancelPressed,
                app.focus_target == Some(FocusTarget::LibraryCancel),
            ),
            primary_button(
                "Close Steam and continue",
                Message::OnlineFixSteamCloseConfirmed(app_id),
                app.focus_target == Some(FocusTarget::LibraryOnlineFixConfirm),
                p.accent,
                Color::from_rgb8(0xe4, 0xc7, 0x85),
                p.accent,
                p.on_accent,
            ),
        ]),
    ]
    .width(Length::Fill)
    .into()
}

/// The remove mode page body (`showRemovePage`): prompt line, the
/// three choices in a card, Cancel.
fn remove_mode_body(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let mut choices = column![].spacing(0);
    let defs = remove_mode_defs();
    let defs_len = defs.len();
    for (index, (mode, title, desc)) in defs.into_iter().enumerate() {
        if index > 0 {
            choices = choices.push(home::separator());
        }
        let icon = match mode {
            RemoveMode::Full => trash_icon(22.0),
            RemoveMode::Manifests => folder_manifest_icon(22.0),
            RemoveMode::Files => folder_files_icon(22.0),
            RemoveMode::AppList => trash_icon(22.0),
        };
        choices = choices.push(remove_choice(
            icon,
            title,
            desc,
            mode,
            app.focus_target == Some(FocusTarget::LibraryRemoveChoice(mode)),
            index == 0,
            index + 1 == defs_len,
        ));
    }
    let card = container(choices)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0));
    column![
        text("Pick how far the removal should go.")
            .size(14)
            .color(p.muted),
        container(card).padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
        home::remove_actions(vec![home::secondary_button(
            "Cancel",
            Message::LibraryCancelPressed,
            app.focus_target == Some(FocusTarget::LibraryCancel),
        )]),
    ]
    .width(Length::Fill)
    .into()
}

/// One remove-mode choice row (`.simple-action.provider-choice`).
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
            home::chevron_icon(18.0),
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
    .on_press(Message::RemoveModePicked(mode))
    .style(move |_theme: &iced::Theme, status: button::Status| {
        let hovered = home::is_hovered(status);
        button::Style {
            background: hovered.then_some(iced::Background::Color(p.surface_hover)),
            border: home::focus_ring(
                focused,
                iced::Border {
                    color: if hovered {
                        theme::white_blend_over(0.18, theme::card_bg())
                    } else {
                        Color::TRANSPARENT
                    },
                    width: if hovered { 1.0 } else { 0.0 },
                    radius: home::edge_radius(first, last, 12.0),
                },
            ),
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        }
    })
    .into()
}

/// The remove confirm body (`showRemoveConfirm`): the question, the
/// chosen mode's title + blurb, the irreversible warning for the
/// full/files modes, and Cancel / "Yes, remove it".
fn remove_confirm_body(app: &App, mode: RemoveMode) -> Element<'_, Message> {
    let p = theme::palette();
    let pending = app.library.pending.clone();
    let name = pending
        .as_ref()
        .map(|game| game.name.clone())
        .unwrap_or_default();
    let (title, desc) = remove_mode_defs()
        .into_iter()
        .find(|(candidate, _, _)| *candidate == mode)
        .map(|(_, title, desc)| (title, desc))
        .unwrap_or(("Remove game", ""));
    let question = row![
        text("Are you sure you want to remove ")
            .size(14)
            .color(p.muted),
        text(name).size(14).font(home::semibold()).color(p.fg),
        text("?").size(14).color(p.muted),
    ]
    .align_y(Alignment::Center);
    // `<strong>{title}.</strong> {desc}` — semibold title run, then
    // the regular description (the question line's styling).
    let detail = row![
        text(format!("{title}."))
            .size(14)
            .font(home::semibold())
            .color(p.fg),
        text(desc.to_string())
            .size(14)
            .color(p.muted)
            .width(Length::Fill),
    ]
    .spacing(4)
    .align_y(Alignment::Start);
    let mut body = column![
        question,
        container(detail).padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
    ]
    .width(Length::Fill);
    if matches!(mode, RemoveMode::Full | RemoveMode::Files) {
        body = body.push(
            container(text("This cannot be undone.").size(14).color(p.muted)).padding(Padding {
                top: 18.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
        );
    }
    body = body.push(home::remove_actions(vec![
        home::secondary_button(
            "Cancel",
            Message::LibraryCancelPressed,
            app.focus_target == Some(FocusTarget::LibraryCancel),
        ),
        primary_button(
            "Yes, remove it",
            Message::RemoveFromLibraryConfirmed,
            app.focus_target == Some(FocusTarget::LibraryRemoveYes),
            p.danger,
            Color::from_rgb8(255, 83, 85),
            p.danger,
            Color::WHITE,
        ),
    ]));
    body.into()
}

// ── Icons ───────────────────────────────────────────────────────────
// Stroke colours are baked in (the iced svg widget has no per-instance
// tint in this build), like the home screen icons.

const CHECK_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#5fd08a' stroke-width='3' stroke-linecap='round' stroke-linejoin='round'><path d='M4.5 12.5L9.5 17.5L19.5 7.5'/></svg>";
const X_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='3' stroke-linecap='round'><path d='M6 6l12 12M18 6L6 18'/></svg>";
const DOWNLOAD_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M12 3v12m0 0l-4.5-4.5M12 15l4.5-4.5M4 17v2a2 2 0 002 2h12a2 2 0 002-2v-2'/></svg>";
const PLAY_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='#5fd08a' stroke='none'><path d='M8 5v14l11-7z'/></svg>";
const TRASH_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M4 7h16M9 7V4h6v3M6 7l1 14h10l1-14'/></svg>";
const FOLDER_MANIFEST_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M4 5h9l2 3h5v11H4z'/><path d='M9 13l6 0'/></svg>";
const FOLDER_FILES_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'><path d='M3 7h6l2 3h10v9H3z'/><path d='M8 14l6 0'/></svg>";

fn check_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(CHECK_SVG, &HANDLE, size)
}

fn x_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(X_SVG, &HANDLE, size)
}

fn download_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(DOWNLOAD_SVG, &HANDLE, size)
}

fn play_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(PLAY_SVG, &HANDLE, size)
}

fn trash_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(TRASH_SVG, &HANDLE, size)
}

fn folder_manifest_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(FOLDER_MANIFEST_SVG, &HANDLE, size)
}

fn folder_files_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(FOLDER_FILES_SVG, &HANDLE, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{App, Message, Panel};
    use neomidra_core::library::{LibraryGame, Reason};
    use neomidra_core::remove::RemoveMode;
    use neomidra_core::settings::Settings;
    use std::path::{Path, PathBuf};
    use std::sync::Once;
    use std::sync::atomic::{AtomicUsize, Ordering};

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

    fn steam_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("steamapps")).unwrap();
        let root = dir.path().to_path_buf();
        (dir, root)
    }

    fn make_app() -> App {
        let data_dir = tempfile::tempdir().unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        let (_dir, root) = steam_root();
        std::mem::forget(_dir);
        App::with_settings_for_test(settings, Some(root))
    }

    fn game(
        app_id: &str,
        name: &str,
        installed: bool,
        ready: bool,
        reason: Reason,
        online_fix: bool,
    ) -> LibraryGame {
        LibraryGame {
            app_id: app_id.to_string(),
            name: name.to_string(),
            path: if installed {
                PathBuf::from(format!("C:\\games\\{app_id}"))
            } else {
                PathBuf::new()
            },
            installed,
            ready,
            reason,
            online_fix,
        }
    }

    fn loaded_app(games: Vec<LibraryGame>) -> App {
        let mut app = make_app();
        let _task = app.update(Message::LibraryOpened);
        let generation = app.library_generation.load(Ordering::SeqCst);
        let _task = app.update(Message::LibraryLoaded(generation, games));
        app
    }

    fn current_library_generation(app: &App) -> u64 {
        app.library_generation.load(Ordering::SeqCst)
    }

    #[test]
    fn stale_library_load_is_dropped() {
        // A scan landing after the panel reopened (generation bumped)
        // must not overwrite the fresh panel's loading state; the
        // fresh scan's rows land normally.
        let mut app = make_app();
        let _task = app.update(Message::LibraryOpened);
        let stale_generation = current_library_generation(&app);

        let _task = app.update(Message::LibraryOpened);
        let _task = app.update(Message::LibraryLoaded(
            stale_generation,
            vec![game("400", "Portal", true, true, Reason::Ready, false)],
        ));
        assert!(
            app.library.games.is_none(),
            "stale scan must be dropped, leaving the fresh loading state"
        );

        let fresh_generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryLoaded(
            fresh_generation,
            vec![game("400", "Portal", true, true, Reason::Ready, false)],
        ));
        assert_eq!(
            app.library.games.as_ref().map(Vec::len),
            Some(1),
            "current-generation scan lands"
        );
    }

    #[test]
    fn stale_remove_finish_does_not_clear_new_removal() {
        let mut app = loaded_app(vec![game(
            "400",
            "Portal",
            true,
            true,
            Reason::Ready,
            false,
        )]);
        let _task = app.update(Message::RemoveFromLibrary("400".to_string()));
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Files));
        let _task = app.update(Message::RemoveFromLibraryConfirmed);
        let old_generation = current_library_generation(&app);
        assert!(app.library.deleting);

        let _task = app.update(Message::ClosePanel);
        let _task = app.update(Message::OpenPanel(Panel::Library));
        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryLoaded(
            generation,
            vec![game("400", "Portal", true, true, Reason::Ready, false)],
        ));
        let _task = app.update(Message::RemoveFromLibrary("400".to_string()));
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Files));
        let _task = app.update(Message::RemoveFromLibraryConfirmed);
        assert!(app.library.deleting);

        let _task = app.update(Message::LibraryRemoveFinished(
            old_generation,
            "400".to_string(),
            Ok("old removal finished".to_string()),
        ));

        assert!(
            app.toasts.iter().any(|t| t.text == "old removal finished"),
            "stale finish still toasts"
        );
        assert!(app.library.deleting, "new removal remains active");
        assert!(app.library.pending.is_some());
        assert_eq!(
            app.library.screen,
            LibraryScreen::RemoveConfirm(RemoveMode::Files)
        );
    }

    #[test]
    fn library_rows_carry_chips_and_actions() {
        // `REASON_LABEL` copy verbatim from `library_simple.js`.
        assert_eq!(reason_label(Reason::NotDownloaded), "Not downloaded");
        assert_eq!(reason_label(Reason::Downloading), "Downloading");
        assert_eq!(reason_label(Reason::UpdateRequired), "Update needed");
        assert_eq!(reason_label(Reason::Busy), "Steam busy");
        assert_eq!(reason_label(Reason::Incomplete), "Incomplete");
        assert_eq!(reason_label(Reason::Ready), "Ready");

        // Opening the panel resets to the loading list (JS `open()`:
        // `_games = null` then `refresh()`).
        let mut app = make_app();
        app.library.games = Some(vec![game("999", "Stale", true, true, Reason::Ready, false)]);
        app.library.screen = LibraryScreen::RemoveConfirm(RemoveMode::Full);
        let _task = app.update(Message::LibraryOpened);
        assert_eq!(app.panel, Panel::Library);
        assert!(app.library.games.is_none(), "loading until the scan lands");
        assert_eq!(app.library.screen, LibraryScreen::List);

        let ready = game("400", "Portal", true, true, Reason::Ready, true);
        let not_downloaded = game(
            "401",
            "Half-Life",
            false,
            false,
            Reason::NotDownloaded,
            false,
        );
        let busy = game("402", "Busy Game", true, false, Reason::Busy, false);
        let app = loaded_app(vec![ready.clone(), not_downloaded.clone(), busy.clone()]);

        // Chips: ready games read "Ready" regardless of the reason enum;
        // the rest use their reason label.
        assert_eq!(row_label(&ready), "Ready");
        assert_eq!(row_label(&not_downloaded), "Not downloaded");
        assert_eq!(row_label(&busy), "Steam busy");

        // Actions mirror the JS row builder: Online Fix + Play only when
        // installed, Install only when not.
        let ready_actions = row_actions(&ready);
        assert!(ready_actions.online_fix && ready_actions.play && !ready_actions.install);
        let install_actions = row_actions(&not_downloaded);
        assert!(install_actions.install && !install_actions.online_fix && !install_actions.play);
        let busy_actions = row_actions(&busy);
        assert!(busy_actions.online_fix && busy_actions.play && !busy_actions.install);

        // The update-needed row gets the download button, no Play, no
        // Online Fix.
        let needs_update = game(
            "403",
            "Update Game",
            true,
            false,
            Reason::UpdateRequired,
            false,
        );
        let update_actions = row_actions(&needs_update);
        assert!(update_actions.install && !update_actions.online_fix && !update_actions.play);

        // The loaded rows keep their online-fix state from the scan.
        let games = app.library.games.as_ref().expect("loaded");
        assert!(games[0].online_fix);
        assert_eq!(games.len(), 3);
        drop(app.view());
    }

    #[test]
    fn library_rows_sort_by_readiness_bucket() {
        let games = vec![
            game("1", "Zeta", false, false, Reason::NotDownloaded, false),
            game("2", "Alpha", true, false, Reason::Incomplete, false),
            game("3", "Beta", true, false, Reason::Downloading, false),
            game("4", "Gamma", true, false, Reason::Busy, false),
            game("5", "Delta", true, false, Reason::UpdateRequired, false),
            game("6", "Zulu", true, true, Reason::Ready, false),
            game("7", "Beta", false, false, Reason::NotDownloaded, false),
        ];
        let app = loaded_app(games);
        let order: Vec<&str> = app
            .library
            .games
            .as_ref()
            .expect("loaded")
            .iter()
            .map(|g| g.name.as_str())
            .collect();
        assert_eq!(
            order,
            vec!["Zulu", "Delta", "Gamma", "Beta", "Alpha", "Beta", "Zeta"]
        );
    }

    #[test]
    fn online_fix_prompts_when_steam_running() {
        let installed = game("400", "Portal", true, true, Reason::Ready, false);
        let mut app = loaded_app(vec![installed]);
        app.steam_running_override = Some(true);

        // Click with Steam running: confirm screen, no toggle started.
        let _task = app.update(Message::OnlineFixClicked("400".to_string()));
        assert_eq!(app.library.screen, LibraryScreen::OnlineFixPrompt);
        assert_eq!(
            app.library.pending.as_ref().map(|g| g.app_id.as_str()),
            Some("400")
        );
        assert!(
            !app.library.busy_online_fix.contains("400"),
            "no toggle runs before the prompt is confirmed"
        );
        assert_eq!(STEAM_CLOSE_MESSAGE, "Steam must be closed to proceed.");
        let explanation = steam_close_explanation("Portal");
        assert!(
            explanation.contains("Portal"),
            "explanation names the game: {explanation}"
        );
        assert!(explanation.contains("cannot be saved while it is running"));

        // Cancel returns to the cached list untouched.
        let _task = app.update(Message::LibraryCancelPressed);
        assert_eq!(app.library.screen, LibraryScreen::List);

        // Confirm: back to the list with the toggle running (busy). The
        // spawned task is dropped unexecuted here, so no real Steam
        // process is touched.
        let _task = app.update(Message::OnlineFixClicked("400".to_string()));
        assert_eq!(app.library.screen, LibraryScreen::OnlineFixPrompt);
        let _task = app.update(Message::OnlineFixSteamCloseConfirmed("400".to_string()));
        assert_eq!(app.library.screen, LibraryScreen::List);
        assert!(app.library.busy_online_fix.contains("400"));

        // A click while busy is ignored (the JS `is-busy` guard), even
        // with Steam running — no prompt reopens.
        let _task = app.update(Message::OnlineFixClicked("400".to_string()));
        assert_eq!(app.library.screen, LibraryScreen::List);

        // The toggle result flips only that row (no rescan) and clears
        // busy, with the Python bridge's success copy as the toast.
        let _task = app.update(Message::OnlineFixToggled("400".to_string(), true));
        assert!(!app.library.busy_online_fix.contains("400"));
        let games = app.library.games.as_ref().unwrap();
        assert!(games[0].online_fix);
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text == "LC Online Fix enabled for App 400. Start Steam to apply."),
            "toasts: {:?}",
            app.toasts
        );

        // Failure clears busy, keeps the row state, and toasts the reason.
        app.steam_running_override = Some(false);
        let _task = app.update(Message::OnlineFixClicked("400".to_string()));
        assert!(app.library.busy_online_fix.contains("400"));
        let _task = app.update(Message::OnlineFixToggleFailed(
            "400".to_string(),
            "Steam did not close in time. Close it manually and try again.".to_string(),
        ));
        assert!(!app.library.busy_online_fix.contains("400"));
        assert!(app.library.games.as_ref().unwrap()[0].online_fix);
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text == "Steam did not close in time. Close it manually and try again.")
        );

        // The toggle itself, against a temp Steam tree: flips the
        // -onlinefix token, kills Steam first only when it is running,
        // and fails with the bridge's copy when Steam stays up.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        let cfg_dir = root.join("userdata/1111/config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("localconfig.vdf"),
            "\"UserLocalConfigStore\"\n{\n\t\"Software\"\n\t{\n\t\t\"Valve\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"apps\"\n\t\t\t\t{\n\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid\"\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n",
        )
        .unwrap();
        let kills = std::sync::Arc::new(AtomicUsize::new(0));
        let kill_count = kills.clone();
        let kill = move || {
            kill_count.fetch_add(1, Ordering::SeqCst);
        };
        assert_eq!(
            perform_toggle(&root, "400", Some(false), &kill, Duration::ZERO),
            Ok(true)
        );
        assert!(neomidra_core::online_fix::is_enabled(&root, "400"));
        assert_eq!(
            kills.load(Ordering::SeqCst),
            0,
            "no kill when Steam is down"
        );
        assert_eq!(
            perform_toggle(&root, "400", Some(false), &kill, Duration::ZERO),
            Ok(false)
        );
        assert!(!neomidra_core::online_fix::is_enabled(&root, "400"));
        // Fresh read: the file is flipped behind the panel's back, and
        // the toggle must negate the file's current state, not any
        // click-time snapshot (there is none anymore).
        neomidra_core::online_fix::set_enabled(&root, "400", true).unwrap();
        assert_eq!(
            perform_toggle(&root, "400", Some(false), &kill, Duration::ZERO),
            Ok(false)
        );
        assert!(!neomidra_core::online_fix::is_enabled(&root, "400"));
        assert_eq!(
            perform_toggle(&root, "400", Some(true), &kill, Duration::ZERO),
            Err("Steam did not close in time. Close it manually and try again.".to_string())
        );
        assert_eq!(kills.load(Ordering::SeqCst), 1, "kill attempted once");
        assert!(!neomidra_core::online_fix::is_enabled(&root, "400"));
    }

    #[test]
    fn remove_flow_modes() {
        // Exact titles/descriptions from `showRemovePage` in
        // `library_simple.js`, in page order.
        let defs = remove_mode_defs();
        assert_eq!(
            defs,
            [
                (
                    RemoveMode::Full,
                    "Remove everything",
                    "Deletes the game files, its manifest files and its Steam entry."
                ),
                (
                    RemoveMode::Manifests,
                    "Remove manifests only",
                    "Removes the game from Steam and deletes its manifest files. The game files stay on disk."
                ),
                (
                    RemoveMode::Files,
                    "Remove game files only",
                    "Deletes the game folder and marks the game as not installed in Steam. Manifests are kept, so installing it again reuses them."
                ),
            ]
        );

        // Temp Steam tree the deletion runs against.
        let (_dir, root) = steam_root();
        let game_dir = root.join("steamapps/common/Game400");
        std::fs::create_dir_all(&game_dir).unwrap();
        let game_file = game_dir.join("game.dat");
        std::fs::write(&game_file, "payload").unwrap();
        let acf = root.join("steamapps/appmanifest_400.acf");
        std::fs::write(&acf, "\"AppState\"\n{\n\t\"appid\"\t\t\"400\"\n}\n").unwrap();
        let lua_dir = root.join("config/stplug-in");
        std::fs::create_dir_all(&lua_dir).unwrap();
        let lua = lua_dir.join("400.lua");
        std::fs::write(&lua, "addappid(400)\n").unwrap();
        std::fs::create_dir_all(root.join("depotcache")).unwrap();
        let manifest = root.join("depotcache/400.manifest");
        std::fs::write(&manifest, "m").unwrap();
        // Python-glob form (`<depot>_*.manifest`): the bridge's
        // manifests-mode message counts these, so exactly one lands.
        let depot_manifest = root.join("depotcache/400_999.manifest");
        std::fs::write(&depot_manifest, "m").unwrap();

        let mut app = loaded_app(vec![game(
            "400",
            "Portal",
            true,
            true,
            Reason::Ready,
            false,
        )]);
        // Point the loaded row at the temp tree's game folder.
        app.library.games.as_mut().unwrap()[0].path = game_dir.clone();
        assert_eq!(app.panel, Panel::Library);

        // Trash button: mode page for that game.
        let _task = app.update(Message::RemoveFromLibrary("400".to_string()));
        assert_eq!(app.library.screen, LibraryScreen::RemoveMode);
        assert_eq!(
            app.library.pending.as_ref().map(|g| g.app_id.as_str()),
            Some("400")
        );

        // Pick Full, then Cancel back to the mode page (JS stages).
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Full));
        assert_eq!(
            app.library.screen,
            LibraryScreen::RemoveConfirm(RemoveMode::Full)
        );
        // Confirm-page tab order matches the visual/DOM order: Cancel
        // renders before Yes.
        assert_eq!(
            focus_targets(&app),
            vec![
                FocusTarget::PanelClose,
                FocusTarget::LibraryCancel,
                FocusTarget::LibraryRemoveYes,
            ]
        );
        let _task = app.update(Message::LibraryCancelPressed);
        assert_eq!(app.library.screen, LibraryScreen::RemoveMode);

        // Pick Manifests and confirm: the JS yes handler stays on the
        // confirm page while the deletion task runs.
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Manifests));
        let _task = app.update(Message::RemoveFromLibraryConfirmed);
        assert_eq!(
            app.library.screen,
            LibraryScreen::RemoveConfirm(RemoveMode::Manifests)
        );
        assert!(app.library.deleting);

        // A finish for another game does not reload (JS pending-removal
        // check), though its message still toasts like Python's
        // generic task toast.
        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryRemoveFinished(
            generation,
            "999".to_string(),
            Ok("stale finish".to_string()),
        ));
        assert_eq!(
            app.library.screen,
            LibraryScreen::RemoveConfirm(RemoveMode::Manifests)
        );
        assert!(app.library.deleting);

        // The deletion itself (the spawned task is dropped in tests, so
        // drive the same function it runs): manifests mode removes the
        // Lua, ACF, and manifests but keeps the game files, and reports
        // the bridge's success copy with the Python-glob count (1).
        let manifests_message =
            "Removed from Steam and deleted 1 manifest file(s). The game files are still on disk.";
        assert_eq!(
            perform_delete(&root, "400", &game_dir, RemoveMode::Manifests),
            Ok(manifests_message.to_string())
        );
        assert!(!lua.exists());
        assert!(!acf.exists());
        assert!(!manifest.exists());
        assert!(!depot_manifest.exists());
        assert!(game_file.exists(), "files stay in manifests mode");

        // Finish for the pending game: toast the bridge message, back
        // to the list in its loading state while the reload runs
        // (JS `refresh()`).
        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryRemoveFinished(
            generation,
            "400".to_string(),
            Ok(manifests_message.to_string()),
        ));
        assert!(
            app.toasts.iter().any(|t| t.text == manifests_message),
            "toasts: {:?}",
            app.toasts
        );
        assert_eq!(app.library.screen, LibraryScreen::List);
        assert!(app.library.pending.is_none());
        assert!(!app.library.deleting);
        assert!(app.library.games.is_none(), "reloading after removal");

        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryLoaded(generation, Vec::new()));
        assert_eq!(app.library.games, Some(Vec::new()));
        drop(app.view());

        // Confirm with the pending game gone from the rows falls back
        // to the list instead of stranding a dead prompt.
        let mut app = loaded_app(vec![game(
            "400",
            "Portal",
            true,
            true,
            Reason::Ready,
            false,
        )]);
        let _task = app.update(Message::RemoveFromLibrary("400".to_string()));
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Full));
        assert_eq!(
            app.library.screen,
            LibraryScreen::RemoveConfirm(RemoveMode::Full)
        );
        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryLoaded(generation, Vec::new()));
        let _task = app.update(Message::RemoveFromLibraryConfirmed);
        assert_eq!(app.library.screen, LibraryScreen::List);
        assert!(app.library.pending.is_none());
        assert!(!app.library.deleting);
    }

    #[test]
    fn remove_finish_toasts_both_outcomes() {
        // Failure copy: files mode with no recorded install folder.
        let (_dir, root) = steam_root();
        let failure = perform_delete(&root, "400", Path::new(""), RemoveMode::Files);
        assert_eq!(
            failure,
            Err("No install folder is recorded for this game".to_string())
        );

        let mut app = loaded_app(vec![game(
            "400",
            "Portal",
            true,
            true,
            Reason::Ready,
            false,
        )]);
        let _task = app.update(Message::RemoveFromLibrary("400".to_string()));
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Files));
        let _task = app.update(Message::RemoveFromLibraryConfirmed);
        assert!(app.library.deleting);
        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryRemoveFinished(
            generation,
            "400".to_string(),
            failure,
        ));
        assert!(
            app.toasts
                .iter()
                .any(|t| t.text == "No install folder is recorded for this game"),
            "failure toasts the reason: {:?}",
            app.toasts
        );
        assert_eq!(app.library.screen, LibraryScreen::List);
        assert!(app.library.games.is_none(), "reload still runs on failure");

        // Success copy: files mode against a real folder.
        let (_dir2, root2) = steam_root();
        let game_dir = root2.join("steamapps/common/Game400");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("game.dat"), "payload").unwrap();
        assert_eq!(
            perform_delete(&root2, "400", &game_dir, RemoveMode::Files),
            Ok(
                "Game files deleted and Steam now lists the game as not installed. \
                 Manifests are kept, so installing it again reuses them."
                    .to_string()
            )
        );
        assert!(!game_dir.exists(), "files mode deleted the folder");

        // The handler toasts a success message verbatim.
        let mut app = loaded_app(vec![game(
            "400",
            "Portal",
            true,
            true,
            Reason::Ready,
            false,
        )]);
        let _task = app.update(Message::RemoveFromLibrary("400".to_string()));
        let _task = app.update(Message::RemoveModePicked(RemoveMode::Full));
        let _task = app.update(Message::RemoveFromLibraryConfirmed);
        let success =
            "Game removed and deleted from disk. Restart Steam if it still shows in the library.";
        let generation = current_library_generation(&app);
        let _task = app.update(Message::LibraryRemoveFinished(
            generation,
            "400".to_string(),
            Ok(success.to_string()),
        ));
        assert!(
            app.toasts.iter().any(|t| t.text == success),
            "success toasts the bridge copy: {:?}",
            app.toasts
        );
        assert_eq!(app.library.screen, LibraryScreen::List);
    }
}
