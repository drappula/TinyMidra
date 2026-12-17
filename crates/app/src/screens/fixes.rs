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

//! Fixes panel: the community-fix list and the staged apply flow.
//! Transliteration of `webui/js/fixes.js` over the Task 11 core
//! engine (`core::fixes`): list rendering, `stageStep`, `flowButtons`,
//! `_messageForStage` and the downloading speed smoothing are the
//! JS functions with Rust names; the flow body, chips and buttons
//! follow `css/simple.css` metrics via the shared home/library
//! widgets.
//!
//! Deviations from the JS/Python, deliberate:
//! - The Python bridge's `_fixes_list_games_data` returns only
//!   indexed games with `has_fix` always true (the Rust core mirrors
//!   this exactly), so the JS `statusLine` "No fix yet" case is
//!   unreachable through either data source. The branch is kept for
//!   parity; no merge is invented to feed it.
//! - Steam/browser links open through the app-wide `url_opener`
//!   seam (the Task 23/25 ready-screen and library paths) instead of
//!   the `open` crate; the observable handler call is the same.
//! - "Download in Steam" mirrors `_bridge_fixes_open_download`:
//!   `steam://validate/{id}` when an ACF exists for the game in any
//!   library folder, `steam://install/{id}` (`steam_install_uri`)
//!   only when it is new. (Fix round 1 corrected the original
//!   brief's install-always instruction to Python parity.) The
//!   validate URI is built panel-side (`steam_validate_uri`).
//! - The file picker filters to zip only (the brief's zip-only
//!   decision, matching the core engine's unsupported-format error
//!   for `.rar`/`.7z`); Python's archive dialog also allowed those.
//!   Accepted (controller ruling, fix round 1).
//! - Core stages carry the bridge's `_message` strings (Task 11b):
//!   `stage_message` prefers a non-empty carried message and keeps
//!   the JS `_messageForStage` fallbacks for empty ones (the
//!   panel-synthesized initial `Start`, and tests) — except
//!   `download_required` and `manual_download`, which show the JS
//!   constants ("Waiting for the game download" / "Waiting for the
//!   fix file", fixes.js:282,285) exactly, ignoring the carried
//!   bridge text (fix round 1). Downloading keeps its byte/speed
//!   suffixes on the carried base text, as JS `_downloadingText`
//!   does.
//! - The step-2 `manual_reason_manifests` flag is armed by the
//!   `Manifests` stage: in the differ flow the manifests
//!   `download_required` and the manifests-pending wait follow it,
//!   and the flag puts both at step 2 like JS
//!   `_manual.reason === 'manifests'`.
//! - The muted (not-ready) row CSS filter (grayscale + dim) has no
//!   iced analogue; those rows dim their name text instead, like
//!   the library rows (Task 25).

use crate::cover;
use crate::screens::DISCORD_URL;
use crate::screens::home;
use crate::screens::library::reason_label;
use crate::screens::provider_flow::{self, success_color};
use crate::screens::settings_screen::panel_head;
use crate::state::{App, FocusTarget, Message, Panel};
use crate::theme;
use iced::futures::StreamExt;
use iced::widget::{
    Space, button, column, container, image, mouse_area, row, scrollable, svg, text,
};
use iced::{Alignment, Color, Element, Length, Padding, Task};
use neomidra_core::fixes::{
    FixGameRow, FixStage, FixesCtx, apply_fix, list_games, steam_install_uri,
};
use neomidra_core::library::Reason;
use neomidra_core::settings::data_dir;
use neomidra_core::steam_path;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tokio_util::sync::CancellationToken;

/// The list footer's explanatory line (`renderList` in `fixes.js`).
const LIST_INTRO: &str = "Fixes replace files inside a game you already downloaded. \
    Games that still need downloading come last.";

/// The empty list's copy (`renderList`'s no-games branch).
const EMPTY_MESSAGE: &str = "There are no fixes for the games you have installed. \
    If you're having trouble running a game, join the Discord server to have it resolved.";

/// `statusLine` in `fixes.js`: not ready games read their reason
/// label, ready games read "Available" (or "No fix yet" — see the
/// module docs on why that case cannot occur today).
pub fn status_line(game: &FixGameRow) -> &'static str {
    if !game.ready {
        return reason_label(game.reason);
    }
    if !game.has_fix {
        "No fix yet"
    } else {
        "Available"
    }
}

/// `stageStep` in `fixes.js`: the 1-based active step for a stage.
/// `manual_reason_manifests` is the JS `_manual.reason === 'manifests'`
/// check (see the module docs for how the panel arms it).
pub fn stage_step(stage: &FixStage, manual_reason_manifests: bool) -> u8 {
    match stage {
        FixStage::Manifests { .. } => 2,
        FixStage::DownloadRequired { .. } | FixStage::WaitingDownload { .. } => {
            if manual_reason_manifests {
                2
            } else {
                1
            }
        }
        FixStage::Downloading { .. }
        | FixStage::ManualDownload { .. }
        | FixStage::WaitingFile { .. } => 3,
        FixStage::Extracting { .. } | FixStage::Done { .. } => 4,
        _ => 1,
    }
}

/// The downloading speed blend from `fixes.js`'s `_downloadingText`
/// path: `_dlSpeed ? (_dlSpeed * 0.7 + instant * 0.3) : instant` —
/// a zero previous speed (including "no sample yet") takes the
/// instant sample wholesale.
pub fn smooth_speed(prev: f64, instant: f64) -> f64 {
    if prev == 0.0 {
        instant
    } else {
        prev * 0.7 + instant * 0.3
    }
}

/// `_fmtMB` in `fixes.js`: mebibytes with one decimal (`toFixed(1)`).
pub fn format_mb(bytes: f64) -> String {
    format!("{:.1}", bytes.max(0.0) / 1_048_576.0)
}

/// One button in the flow screen's action row (`flowButtons`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixButton {
    OpenSteam,
    OpenDownloadPage,
    PickFile,
    Cancel,
    StartGame,
    Back,
    BackToGames,
}

impl FixButton {
    /// The JS button label.
    pub fn label(self) -> &'static str {
        match self {
            FixButton::OpenSteam => "Download in Steam",
            FixButton::OpenDownloadPage => "Open download page",
            FixButton::PickFile => "I have the file",
            FixButton::Cancel => "Cancel",
            FixButton::StartGame => "Start game",
            FixButton::Back => "Back",
            FixButton::BackToGames => "Back to games",
        }
    }

    /// Whether the JS renders it `.simple-primary`.
    fn primary(self) -> bool {
        matches!(
            self,
            FixButton::OpenSteam
                | FixButton::OpenDownloadPage
                | FixButton::StartGame
                | FixButton::BackToGames
        )
    }
}

/// `flowButtons` in `fixes.js`, in render order.
pub fn flow_buttons(stage: &FixStage) -> Vec<FixButton> {
    match stage {
        FixStage::DownloadRequired { .. } | FixStage::WaitingDownload { .. } => {
            vec![FixButton::OpenSteam, FixButton::Cancel]
        }
        FixStage::ManualDownload { .. } | FixStage::WaitingFile { .. } => {
            vec![
                FixButton::OpenDownloadPage,
                FixButton::PickFile,
                FixButton::Cancel,
            ]
        }
        FixStage::Done { .. } => vec![FixButton::StartGame, FixButton::Back],
        FixStage::Error { .. } | FixStage::Cancelled { .. } => vec![FixButton::BackToGames],
        _ => vec![FixButton::Cancel],
    }
}

/// The manual-download target (`_manual` in `fixes.js`): the page to
/// open and the file name the browser download is saved under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualFix {
    pub url: String,
    pub name: String,
}

/// Fixes panel state: the loaded rows (`None` while loading, like
/// the JS `_games = null`), the active game and stage (`_active` /
/// `_stage`), the progress percentage (`_progress`), the manual
/// target, and the downloading byte/speed counters (`_dlBytes`,
/// `_dlTotal`, `_dlSpeed` and their sampling inputs).
#[derive(Clone, Debug, Default)]
pub struct FixesState {
    pub games: Option<Vec<FixGameRow>>,
    pub active: Option<FixGameRow>,
    pub stage: Option<FixStage>,
    pub progress: f32,
    pub manual: Option<ManualFix>,
    /// `_manual.reason === 'manifests'` (see `stage_step`).
    pub manual_reason_manifests: bool,
    /// "Download in Steam" was clicked; the button then reads
    /// "Steam is open" and is disabled (the JS DOM mutation, kept
    /// as state here).
    pub steam_opened: bool,
    pub dl_bytes: u64,
    pub dl_total: u64,
    /// Smoothed bytes/second (`_dlSpeed`).
    pub dl_speed: f64,
    pub dl_last_bytes: u64,
    pub dl_last_at: Option<Instant>,
    /// Cancellation token for the running flow (the bridge's
    /// per-app cancel event).
    pub cancel: Option<CancellationToken>,
    /// Sender into the core flow's manual-file supply channel
    /// (`fixes_supply_file` in the bridge).
    pub supply: Option<tokio::sync::mpsc::Sender<PathBuf>>,
    /// The archive picker is open; a second click is ignored.
    pub picker_open: bool,
}

/// `_REASON_TEXT` in `fixes_bridge.py`, verbatim. Retained for
/// parity: since Task 11b the core carries these texts on
/// `WaitingDownload` itself, and `stage_message` shows the JS
/// constant for `DownloadRequired` (fixes.js:282) — this table is
/// no longer routed through. `Ready` never rides a wait.
pub fn reason_status_text(reason: Reason) -> &'static str {
    match reason {
        Reason::NotDownloaded => "Waiting for Steam to start the download",
        Reason::Downloading => "Steam is downloading the game",
        Reason::UpdateRequired => "Steam needs to update the game",
        Reason::Busy => "Steam is working on the game files",
        Reason::Incomplete => "The game files are incomplete",
        Reason::Ready => "Waiting for the game download",
    }
}

/// The carried bridge message when non-empty, else the JS
/// `_messageForStage` fallback (Task 11b preference rule).
fn carried(message: &str, fallback: &str) -> String {
    if message.is_empty() {
        fallback.to_string()
    } else {
        message.to_string()
    }
}

/// `_messageForStage` in `fixes.js`, over the panel state, with the
/// Task 11b preference: a stage's carried bridge message wins when
/// non-empty; the JS fallbacks (and `_REASON_TEXT` for a
/// message-less `DownloadRequired`) stand otherwise.
fn stage_message(state: &FixesState) -> String {
    let Some(stage) = &state.stage else {
        return "Working…".to_string();
    };
    match stage {
        // JS constants win here, exactly as `_messageForStage`
        // (fixes.js:282,285) ignores the bridge `_message`.
        FixStage::DownloadRequired { .. } => "Waiting for the game download".to_string(),
        FixStage::WaitingDownload { message, .. } => carried(message, "Waiting for Steam"),
        FixStage::Manifests { message } => carried(message, "Preparing manifests"),
        FixStage::ManualDownload { .. } => "Waiting for the fix file".to_string(),
        FixStage::WaitingFile { message } => carried(message, "Waiting for the fix file"),
        FixStage::Downloading { message, .. } => {
            let mut text = carried(message, "Downloading the fix");
            if state.dl_total > 0 {
                text += &format!(
                    " — {} MB / {} MB",
                    format_mb(state.dl_bytes as f64),
                    format_mb(state.dl_total as f64)
                );
            }
            if state.dl_speed > 0.0 {
                text += &format!(" - {} MB/s", format_mb(state.dl_speed));
            }
            text
        }
        FixStage::Extracting { message } => carried(message, "Extracting the fix"),
        FixStage::Done { message } => carried(message, "Fix applied"),
        FixStage::Error { message } => {
            if message.is_empty() {
                "Something went wrong".to_string()
            } else {
                message.clone()
            }
        }
        FixStage::Cancelled { message } => carried(message, "Cancelled"),
        FixStage::Start { message } => carried(message, "Working…"),
    }
}

/// A stage's discriminant, for the "stage changed" comparisons the
/// JS makes against its `_stage` string.
fn stage_kind(stage: &FixStage) -> u8 {
    match stage {
        FixStage::Start { .. } => 0,
        FixStage::Manifests { .. } => 1,
        FixStage::DownloadRequired { .. } => 2,
        FixStage::WaitingDownload { .. } => 3,
        FixStage::ManualDownload { .. } => 4,
        FixStage::WaitingFile { .. } => 5,
        FixStage::Downloading { .. } => 6,
        FixStage::Extracting { .. } => 7,
        FixStage::Done { .. } => 8,
        FixStage::Error { .. } => 9,
        FixStage::Cancelled { .. } => 10,
    }
}

fn reset_focus(app: &mut App) {
    app.focus_target = None;
    app.search_input_focused = false;
    app.provider_key_focused = false;
    app.settings_key_focused = None;
    app.guide_key_focused = false;
}

/// Clear every per-flow field (the JS `startGame` resets, minus the
/// freshly spawned flow plumbing the caller installs itself).
fn reset_flow(state: &mut FixesState) {
    state.active = None;
    state.stage = None;
    state.progress = 0.0;
    state.manual = None;
    state.manual_reason_manifests = false;
    state.steam_opened = false;
    state.dl_bytes = 0;
    state.dl_total = 0;
    state.dl_speed = 0.0;
    state.dl_last_bytes = 0;
    state.dl_last_at = None;
    state.cancel = None;
    state.supply = None;
    state.picker_open = false;
}

fn finished(state: &FixesState) -> bool {
    matches!(
        state.stage,
        Some(FixStage::Done { .. } | FixStage::Error { .. } | FixStage::Cancelled { .. })
    )
}

// ── Message handling ────────────────────────────────────────────────

/// `FixesUI.open`: panel open, then `refresh()` — the cached scan
/// renders immediately (stale rows) and the reload lands when it
/// lands; only a never-loaded list shows the loading rows (the JS
/// `_games` is null only until the first `fixes_list` arrives, and
/// again after a terminal stage). Reopening always rescans; a
/// still-running flow from a previous visit is cancelled first so
/// its writes do not continue behind the new panel.
pub(crate) fn opened(app: &mut App) -> Task<Message> {
    if let Some(token) = app.fixes.cancel.take() {
        token.cancel();
    }
    app.fixes_generation.fetch_add(1, Ordering::SeqCst);
    let cached_games = app.fixes.games.take();
    app.fixes = FixesState::default();
    app.fixes.games = cached_games;
    app.panel = Panel::Fixes;
    reset_focus(app);
    if app.steam_path.is_none() {
        // Unreachable from the Home screen (which requires a path),
        // but the empty state beats a forever-loading panel.
        tracing::warn!("fixes opened with no Steam path resolved");
        app.fixes.games = Some(Vec::new());
        return Task::none();
    }
    load_task(app)
}

/// Spawn the `fixes::list_games` scan (the bridge's
/// `fixes_list_games`).
fn load_task(app: &App) -> Task<Message> {
    let Some(root) = app.steam_path.clone() else {
        return Task::none();
    };
    let generation = app.fixes_generation.load(Ordering::SeqCst);
    Task::perform(
        async move {
            let ctx = FixesCtx::new(steam_path::libraries(&root), data_dir());
            list_games(&ctx).await
        },
        move |games| Message::FixesListLoaded(generation, games),
    )
}

/// The scan landed: store the rows and kick off their covers (the
/// JS `bindRows` `setCover` walk), deduped against the cache.
pub(crate) fn loaded(app: &mut App, generation: u64, mut games: Vec<FixGameRow>) -> Task<Message> {
    let current = app.fixes_generation.load(Ordering::SeqCst);
    if generation != current {
        tracing::debug!(
            "fixes: dropping stale list scan (generation {generation} != current {current}, {} row(s) discarded)",
            games.len()
        );
        return Task::none();
    }
    // Store-name resolution first, as in the library list
    // (Python's `_resolve_name` over the shared game-list cache).
    for game in &mut games {
        if let Ok(app_id) = game.app_id.parse::<u32>()
            && let Some(name) = app.metadata.app_name(app_id)
        {
            game.name = name;
        }
    }
    games.sort_by(|a, b| {
        b.ready
            .cmp(&a.ready)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let ids: Vec<String> = games.iter().map(|game| game.app_id.clone()).collect();
    app.fixes.games = Some(games);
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

/// A list row clicked (`startGame`): capture the game at the
/// `start` stage and spawn the core apply flow feeding stage
/// messages back. The spawn is lazy (first stream poll), so tests
/// dropping the returned task never run the flow.
pub(crate) fn game_clicked(app: &mut App, app_id: String) -> Task<Message> {
    if app.fixes.active.is_some() {
        return Task::none();
    }
    let game = app
        .fixes
        .games
        .as_ref()
        .and_then(|games| games.iter().find(|game| game.app_id == app_id).cloned());
    let Some(game) = game else {
        return Task::none();
    };
    let Some(root) = app.steam_path.clone() else {
        tracing::warn!("fixes flow for {app_id} aborted: no Steam path resolved");
        return Task::none();
    };
    let cancel = CancellationToken::new();
    let (supply_tx, supply_rx) = tokio::sync::mpsc::channel::<PathBuf>(16);
    reset_flow(&mut app.fixes);
    app.fixes.active = Some(game.clone());
    app.fixes.stage = Some(FixStage::Start {
        message: String::new(),
    });
    app.fixes.cancel = Some(cancel.clone());
    app.fixes.supply = Some(supply_tx);
    reset_focus(app);
    spawn_apply_task(app, root, game.app_id, cancel, supply_rx)
}

/// Spawn the core `apply_fix` run on a worker thread (it can wait
/// hours on Steam), forwarding every stage as `FixStageReceived`.
/// The generation guard drops the stream's messages once the panel
/// was closed/reopened or the flow was left via Back, so stale
/// stage events can never land on the list or a new flow.
fn spawn_apply_task(
    app: &App,
    root: PathBuf,
    app_id: String,
    cancel: CancellationToken,
    supply_rx: tokio::sync::mpsc::Receiver<PathBuf>,
) -> Task<Message> {
    use iced::futures::channel::mpsc;
    let (sender, receiver) = mpsc::channel::<Message>(16);
    let mut receiver = Some(receiver);
    let mut supply_rx = Some(supply_rx);
    let stream =
        iced::futures::stream::once(iced::futures::future::ready(())).flat_map(move |()| {
            let receiver = receiver.take().expect("spawn stream polled once");
            let supply_rx = supply_rx.take().expect("spawn stream polled once");
            spawn_apply_thread(
                sender.clone(),
                root.clone(),
                app_id.clone(),
                cancel.clone(),
                supply_rx,
            );
            receiver
        });
    let generation = app.fixes_generation.clone();
    let captured = generation.load(Ordering::SeqCst);
    Task::stream(provider_flow::generation_guard(
        stream, generation, captured,
    ))
}

fn spawn_apply_thread(
    sender: iced::futures::channel::mpsc::Sender<Message>,
    root: PathBuf,
    app_id: String,
    cancel: CancellationToken,
    supply_rx: tokio::sync::mpsc::Receiver<PathBuf>,
) {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let mut tx = sender;
                if let Err(send_err) = tx.try_send(Message::FixStageReceived(FixStage::Error {
                    message: format!("Fix failed: task runtime: {err}"),
                })) {
                    tracing::debug!("fixes: runtime-failure notice dropped: {send_err}");
                }
                return;
            }
        };
        runtime.block_on(async move {
            use iced::futures::SinkExt;
            let ctx = FixesCtx::new(steam_path::libraries(&root), data_dir());
            let (events_tx, mut events_rx) = tokio::sync::mpsc::channel::<FixStage>(256);
            let forward_sender = sender.clone();
            let forward = tokio::spawn(async move {
                let mut tx = forward_sender;
                while let Some(stage) = events_rx.recv().await {
                    if tx.send(Message::FixStageReceived(stage)).await.is_err() {
                        tracing::debug!("fixes: stage forwarding stopped (receiver gone)");
                        break;
                    }
                }
            });
            let result = apply_fix(&ctx, &app_id, cancel, supply_rx, events_tx).await;
            if let Err(err) = &result {
                tracing::debug!("fixes: apply flow for app {app_id} ended: {err}");
            }
            if let Err(err) = forward.await {
                tracing::debug!("fixes: stage forwarder failed: {err}");
            }
        });
    });
}

/// `onProgress` in `fixes.js`. In-place label/bar updates without a
/// page rebuild per chunk map to plain state mutation here: each
/// `FixStageReceived` updates the counters the status line and bar
/// render from, and iced only repaints the dirty regions.
// The JS drops events whose app id is not the active game's; the
// core stages carry no app id, so the active check plus the spawn
// generation guard carry that role.
pub(crate) fn stage_received(app: &mut App, stage: FixStage) -> Task<Message> {
    if app.fixes.active.is_none() {
        tracing::debug!(
            "fixes: dropping stage {} with no active flow",
            stage_kind(&stage)
        );
        return Task::none();
    }
    let prev_kind = app.fixes.stage.as_ref().map(stage_kind);
    let new_kind = stage_kind(&stage);
    if prev_kind != Some(new_kind) {
        // A stage change re-renders the button row in the JS, which
        // resets the "Steam is open" disabled state with it.
        app.fixes.steam_opened = false;
    }
    match &stage {
        FixStage::ManualDownload { url, name, .. } => {
            app.fixes.manual = Some(ManualFix {
                url: url.clone(),
                name: name.clone(),
            });
        }
        FixStage::Manifests { .. } => {
            app.fixes.manual_reason_manifests = true;
        }
        FixStage::Downloading {
            bytes_done,
            bytes_total,
            ..
        } => {
            if prev_kind
                != Some(stage_kind(&FixStage::Downloading {
                    bytes_done: 0,
                    bytes_total: 0,
                    message: String::new(),
                }))
            {
                // First chunk of a download: the JS resets its
                // counters before sampling (`_stage !== 'downloading'`).
                app.fixes.dl_bytes = 0;
                app.fixes.dl_total = 0;
                app.fixes.dl_speed = 0.0;
                app.fixes.dl_last_bytes = 0;
                app.fixes.dl_last_at = None;
            }
            // The core's synthetic `Downloading{0, 0}` prelude marker
            // (emitted before each direct-link attempt) must not
            // become the sampling baseline: Python's JS never
            // samples on its pct=0 emit (no byte fields ride it), so
            // the first real chunk takes no speed sample either.
            // Only the reset above applies to the marker.
            if *bytes_done > 0 || *bytes_total > 0 {
                let now = Instant::now();
                if let Some(last_at) = app.fixes.dl_last_at
                    && *bytes_done >= app.fixes.dl_last_bytes
                    && now > last_at
                {
                    let instant = (*bytes_done - app.fixes.dl_last_bytes) as f64
                        / (now - last_at).as_secs_f64();
                    app.fixes.dl_speed = smooth_speed(app.fixes.dl_speed, instant);
                } else if *bytes_done < app.fixes.dl_last_bytes {
                    app.fixes.dl_speed = 0.0;
                }
                app.fixes.dl_last_at = Some(now);
                app.fixes.dl_last_bytes = *bytes_done;
                app.fixes.dl_bytes = *bytes_done;
                app.fixes.dl_total = *bytes_total;
                app.fixes.progress = download_pct(*bytes_done, *bytes_total);
            }
        }
        FixStage::WaitingDownload { pct, .. } => {
            app.fixes.progress = pct.clamp(0.0, 100.0);
        }
        _ => {}
    }
    if matches!(
        stage,
        FixStage::Done { .. } | FixStage::Error { .. } | FixStage::Cancelled { .. }
    ) {
        // `_games = null` on terminal stages: the list reloads when
        // the flow screen is left.
        app.fixes.games = None;
    }
    app.fixes.stage = Some(stage);
    Task::none()
}

/// `done * 100 / total` clamped to `0..=100` (Python's `_percent`).
fn download_pct(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f32 * 100.0 / total as f32).clamp(0.0, 100.0)
    }
}

/// `steam://validate/{id}` — built panel-side (fix round 1): the
/// core exposes only `steam_install_uri`, and the validate verb is
/// a one-line `steam://` construction like the rungame URI below.
pub fn steam_validate_uri(app_id: &str) -> String {
    format!("steam://validate/{app_id}")
}

/// Whether any library folder holds an `appmanifest_<id>.acf` for
/// the game (the bridge's `_read_acf` existence half of
/// `_bridge_fixes_open_download`).
fn acf_exists(app: &App, app_id: &str) -> bool {
    let Some(root) = &app.steam_path else {
        return false;
    };
    let file = format!("appmanifest_{app_id}.acf");
    steam_path::libraries(root)
        .iter()
        .any(|lib| lib.join("steamapps").join(&file).is_file())
}

/// "Download in Steam" (`fixes_open_download`): validate when an
/// ACF already exists for the game, install when it is new; then
/// the button disables itself as "Steam is open".
pub(crate) fn open_steam_clicked(app: &mut App) -> Task<Message> {
    let Some(active) = app.fixes.active.clone() else {
        return Task::none();
    };
    if app.fixes.steam_opened {
        return Task::none();
    }
    let uri = if acf_exists(app, &active.app_id) {
        steam_validate_uri(&active.app_id)
    } else {
        steam_install_uri(&active.app_id)
    };
    let opener = app.url_opener.clone();
    opener(&uri);
    app.fixes.steam_opened = true;
    Task::none()
}

/// "Open download page" (`open_url` on the manual target).
pub(crate) fn open_page_clicked(app: &mut App) -> Task<Message> {
    if let Some(manual) = &app.fixes.manual
        && !manual.url.is_empty()
    {
        let opener = app.url_opener.clone();
        let url = manual.url.clone();
        opener(&url);
    }
    Task::none()
}

/// "I have the file" (`open_archive_dialog`): spawn the zip picker;
/// its choice returns as `FixFileSupplied`, tagged with the current
/// fixes generation so a result landing after the panel was
/// closed/reopened or the flow was left via Back is dropped by
/// `file_supplied` instead of feeding a newer flow.
pub(crate) fn pick_file_clicked(app: &mut App) -> Task<Message> {
    if app.fixes.picker_open || app.fixes.active.is_none() {
        return Task::none();
    }
    app.fixes.picker_open = true;
    let generation = app.fixes_generation.load(Ordering::SeqCst);
    Task::perform(pick_fix_file(), move |path| {
        Message::FixFileSupplied(generation, path)
    })
}

/// The archive picker (blocking dialog on the task worker, like the
/// Steam-folder picker in `state.rs`); cancelled yields an empty
/// path. Zip only — see the module docs.
async fn pick_fix_file() -> PathBuf {
    rfd::FileDialog::new()
        .set_title("Select Archive")
        .add_filter("Archives", &["zip"])
        .pick_file()
        .unwrap_or_default()
}

/// The picker's choice (`fixes_supply_file`): forward the path into
/// the running flow's supply channel, gated on every side: the
/// pick must belong to the current fixes generation (a stale dialog
/// result after Back/close/reopen is dropped without touching the
/// current picker's guard), a flow must be active, and its stage
/// must still be waiting for the file (`ManualDownload` /
/// `WaitingFile` — the only stages whose button opens the picker).
/// An empty path is the cancelled-picker case and is ignored (the
/// core wait also drops non-file paths and keeps waiting, like the
/// bridge).
pub(crate) fn file_supplied(app: &mut App, generation: u64, path: PathBuf) -> Task<Message> {
    let current_generation = app.fixes_generation.load(Ordering::SeqCst);
    if generation != current_generation {
        tracing::debug!(
            "fixes: dropping picked file from stale generation {generation} (current {current_generation})"
        );
        return Task::none();
    }
    app.fixes.picker_open = false;
    if path.as_os_str().is_empty() {
        tracing::debug!("fixes: file picker cancelled (empty path); ignoring");
        return Task::none();
    }
    if app.fixes.active.is_none() {
        tracing::debug!(
            "fixes: dropping picked file {} with no active flow",
            path.display()
        );
        return Task::none();
    }
    if !matches!(
        app.fixes.stage,
        Some(FixStage::ManualDownload { .. } | FixStage::WaitingFile { .. })
    ) {
        tracing::debug!("fixes: ignoring supplied file outside manual-download wait");
        return Task::none();
    }
    match &app.fixes.supply {
        Some(supply) => match supply.try_send(path) {
            Ok(()) => {}
            Err(err) => {
                tracing::warn!("fixes: could not supply picked file to the flow: {err}");
            }
        },
        None => {
            tracing::warn!(
                "fixes: picked file {} dropped: no supply channel for the active flow",
                path.display()
            );
        }
    }
    Task::none()
}

/// The flow's Cancel button (`fixes_cancel`): fire the token and
/// stay on the flow screen; the core flow emits `Cancelled`.
pub(crate) fn cancel_clicked(app: &mut App) -> Task<Message> {
    if let Some(token) = &app.fixes.cancel {
        token.cancel();
    }
    Task::none()
}

/// The Done stage's "Start game" button
/// (`steam://rungameid/{id}`).
pub(crate) fn start_game_clicked(app: &mut App) -> Task<Message> {
    let Some(active) = app.fixes.active.clone() else {
        return Task::none();
    };
    let opener = app.url_opener.clone();
    opener(&format!("steam://rungameid/{}", active.app_id));
    Task::none()
}

/// The head Back button and the flow's Back / Back to games buttons
/// (`bindBack`, `fixes-back`, `fixes-close`): mid-flow, cancel the
/// unfinished flow first, then clear it and reload the list; on the
/// plain list, close the panel.
pub(crate) fn back_pressed(app: &mut App) -> Task<Message> {
    if app.fixes.active.is_none() {
        app.panel = Panel::None;
        panel_closed(app);
        return Task::none();
    }
    if !finished(&app.fixes)
        && let Some(token) = &app.fixes.cancel
    {
        token.cancel();
    }
    // Orphan the spawn stream: its late stages drop at the guard.
    app.fixes_generation.fetch_add(1, Ordering::SeqCst);
    reset_flow(&mut app.fixes);
    // `refresh()` in the JS: the cached rows stay rendered while
    // the reload runs. Only a terminal stage (which already set
    // `games` to None) leaves the list in its loading state.
    reset_focus(app);
    load_task(app)
}

/// The panel closed by other means (generic ClosePanel): suspend
/// the generation and cancel any running flow so its late stages
/// cannot resurrect the flow screen on the next visit.
pub(crate) fn panel_closed(app: &mut App) {
    app.fixes_generation.fetch_add(1, Ordering::SeqCst);
    if let Some(token) = &app.fixes.cancel {
        token.cancel();
    }
}

/// Tab order on the fixes panel (DOM order): head Back first, then
/// the list rows / Discord button, or the flow stage's buttons.
pub(crate) fn focus_targets(app: &App) -> Vec<FocusTarget> {
    let mut targets = vec![FocusTarget::PanelClose];
    if app.fixes.active.is_none() {
        match &app.fixes.games {
            None => {}
            Some(games) if games.is_empty() => targets.push(FocusTarget::FixesDiscord),
            Some(games) => {
                for game in games {
                    targets.push(FocusTarget::FixesRow(game.app_id.clone()));
                }
            }
        }
        return targets;
    }
    let start = FixStage::Start {
        message: String::new(),
    };
    let stage = app.fixes.stage.as_ref().unwrap_or(&start);
    for button in flow_buttons(stage) {
        match button {
            FixButton::OpenSteam => {
                if !app.fixes.steam_opened {
                    targets.push(FocusTarget::FixesOpenSteam);
                }
            }
            FixButton::OpenDownloadPage => targets.push(FocusTarget::FixesOpenPage),
            FixButton::PickFile => targets.push(FocusTarget::FixesPickFile),
            FixButton::Cancel => targets.push(FocusTarget::FixesCancel),
            FixButton::StartGame => targets.push(FocusTarget::FixesStartGame),
            FixButton::Back | FixButton::BackToGames => targets.push(FocusTarget::FixesBackToGames),
        }
    }
    targets
}

// ── Views ───────────────────────────────────────────────────────────

pub fn view(app: &App) -> Element<'_, Message> {
    let title = match &app.fixes.active {
        Some(game) if !game.name.is_empty() => game.name.clone(),
        Some(_) => "Fix".to_string(),
        None => "Fixes".to_string(),
    };
    let head = panel_head(
        &title,
        Message::FixBackToGames,
        false,
        app.focus_target == Some(FocusTarget::PanelClose),
    );
    let body = if app.fixes.active.is_some() {
        flow_body(app)
    } else {
        list_body(app)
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
            .id("fixes-scroll")
            .on_scroll(|vp| home::scroll_bounds_message("fixes-scroll", vp))
            .direction(home::slim_scrollbars())
            .style(home::slim_scrollbar_style)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_scroll(|delta| home::wheel_pending_message("fixes-scroll", delta))
    .into()
}

/// The list page: loading copy, empty copy, or the row card.
fn list_body(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let Some(games) = &app.fixes.games else {
        return row![
            home::spinner(18.0),
            text("Reading your library…").color(p.fg).size(14),
        ]
        .spacing(12)
        .align_y(Alignment::Center)
        .into();
    };
    if games.is_empty() {
        return column![
            text(EMPTY_MESSAGE)
                .size(14)
                .color(p.muted)
                .width(Length::Fill),
            home::remove_actions(vec![primary_button(
                "Join the Discord server",
                Message::OpenUrl(DISCORD_URL.to_string()),
                app.focus_target == Some(FocusTarget::FixesDiscord),
            )]),
        ]
        .width(Length::Fill)
        .into();
    }
    let mut rows = column![].spacing(0);
    for (index, game) in games.iter().enumerate() {
        if index > 0 {
            rows = rows.push(home::separator());
        }
        rows = rows.push(fixes_row(app, game, index == 0, index + 1 == games.len()));
    }
    let card = container(rows)
        .width(Length::Fill)
        .clip(true)
        .style(move |_theme: &iced::Theme| theme::card_style(12.0));
    column![
        text(LIST_INTRO)
            .size(14)
            .line_height(1.6)
            .color(p.muted)
            .width(Length::Fill),
        // `.fixes-list { margin-top: 12px }`.
        container(card).padding(Padding {
            top: 12.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }),
    ]
    .width(Length::Fill)
    .into()
}

/// One fixes list row: the whole row is the click target (the JS
/// `role="button"` div), cover tile, name + status chip, chevron.
/// Muted rows (not ready) dim their name (see the module docs).
fn fixes_row<'a>(
    app: &'a App,
    game: &'a FixGameRow,
    first: bool,
    last: bool,
) -> Element<'a, Message> {
    let p = theme::palette();
    let tile: Element<'_, Message> = if let Some(handle) = app.covers.get(&game.app_id) {
        image(handle.clone())
            .width(53.0)
            .height(35.0)
            .content_fit(iced::ContentFit::Cover)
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
    let focused = app.focus_target == Some(FocusTarget::FixesRow(game.app_id.clone()));
    let widget = button(
        row![cover_box, text_column, home::chevron_icon(18.0)]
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
    // The row inside already carries its own padding; the button's
    // default padding would squeeze the fixed-height row's contents
    // (chip text clipped at small heights).
    .padding(0.0)
    .on_press(Message::FixGameClicked(game.app_id.clone()))
    .style(move |_theme: &iced::Theme, status: button::Status| {
        // `.simple-result:hover` (glass override): a faint white wash.
        let hovered = home::is_hovered(status);
        button::Style {
            background: hovered.then_some(iced::Background::Color(theme::white_blend_over(
                0.06,
                theme::card_bg(),
            ))),
            border: home::focus_ring(
                focused,
                iced::Border {
                    color: Color::TRANSPARENT,
                    width: 0.0,
                    radius: home::edge_radius(first, last, 12.0),
                },
            ),
            shadow: iced::Shadow::default(),
            text_color: p.fg,
            ..button::Style::default()
        }
    });
    // `.simple-result` rows are a fixed 59px (1.1× the CSS 54px)
    // with centered content;
    // the button's auto height hugged its content and cramped the
    // cover/name/chip against the card edges.
    container(widget)
        .width(Length::Fill)
        .height(Length::Fixed(59.0))
        .center_y(Length::Fixed(59.0))
        .into()
}

/// The `.fixes-chip`: ready games get a check, not-downloaded an ×,
/// everything else the CSS dot (`currentColor`).
fn status_chip(game: &FixGameRow) -> Element<'static, Message> {
    let p = theme::palette();
    let (fg, bg, border) = if game.ready {
        (
            success_color(),
            iced::Background::Color(p.success_soft),
            theme::blend_over(
                Color::from_rgba(95.0 / 255.0, 208.0 / 255.0, 138.0 / 255.0, 0.35),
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
    } else if game.reason == neomidra_core::library::Reason::NotDownloaded {
        x_icon(11.0).into()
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
            text(status_line(game))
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

/// The flow page (`renderFlow`): steps, status line, optional
/// progress bar and detail paragraph, then the stage's buttons.
fn flow_body(app: &App) -> Element<'_, Message> {
    let p = theme::palette();
    let state = &app.fixes;
    let stage = state.stage.clone().unwrap_or(FixStage::Start {
        message: String::new(),
    });
    let mut body = column![
        // `stepsMarkup` over the provider flow's shared card
        // chrome (fix round 1): Full download / Manifests /
        // Apply fix rows, `active` > 3 marks every row done.
        provider_flow::steps_card(
            stage_step(&stage, state.manual_reason_manifests),
            ["Full download", "Manifests", "Apply fix"],
        ),
        // `.fixes-status { margin-top: 18px }`.
        container(
            text(stage_message(state))
                .size(14)
                .color(p.fg)
                .width(Length::Fill),
        )
        .padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill),
    ]
    .width(Length::Fill);
    // The bar exists only for the download waits, above zero
    // (`renderFlow`'s `percent > 0` gate).
    if state.progress > 0.0
        && matches!(
            stage,
            FixStage::WaitingDownload { .. } | FixStage::Downloading { .. }
        )
    {
        body = body.push(
            container(progress_bar(app, state.progress)).padding(Padding {
                top: 10.0,
                right: 0.0,
                bottom: 0.0,
                left: 0.0,
            }),
        );
    }
    if let Some(detail) = flow_detail(state, &stage) {
        body = body.push(container(detail).padding(Padding {
            top: 18.0,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        }));
    }
    body = body.push(home::remove_actions(flow_button_widgets(app, &stage)));
    body.into()
}

/// The flow detail paragraph (`renderFlow`'s `detail`), when the
/// stage carries one.
fn flow_detail(state: &FixesState, stage: &FixStage) -> Option<Element<'static, Message>> {
    let p = theme::palette();
    match stage {
        FixStage::DownloadRequired { .. } => {
            let detail = if state.manual_reason_manifests {
                "Steam has to download the game again so its files match this fix."
            } else {
                "This game is not fully downloaded yet. Steam has to finish it before a fix can be applied."
            };
            Some(
                text(detail.to_string())
                    .size(14)
                    .color(p.muted)
                    .width(Length::Fill)
                    .into(),
            )
        }
        FixStage::ManualDownload { .. } | FixStage::WaitingFile { .. } => {
            // One wrapping paragraph (`renderFlow`'s detail markup):
            // a `text::Rich` span list so the semibold
            // `<strong>{name}</strong>` run flows with the muted
            // text instead of sitting in a non-wrapping row.
            let name = state
                .manual
                .as_ref()
                .map(|manual| manual.name.clone())
                .unwrap_or_default();
            let paragraph = text::Rich::with_spans(manual_detail_spans(&name))
                .size(14)
                .width(Length::Fill)
                .on_link_click(iced::never);
            Some(container(paragraph).width(Length::Fill).into())
        }
        FixStage::Done { .. } => Some(
            text("Start the game from Steam to check that it runs.")
                .size(14)
                .color(p.muted)
                .width(Length::Fill)
                .into(),
        ),
        _ => None,
    }
}

/// The manual detail paragraph's spans, copy verbatim from
/// `renderFlow` (including the `<strong>{name}</strong>` emphasis,
/// rendered as a semibold run): base sentence, optional
/// " as {name}", then the pick-yourself tail.
fn manual_detail_spans(name: &str) -> Vec<text::Span<'static, std::convert::Infallible>> {
    let p = theme::palette();
    let mut spans = vec![
        text::Span::new(
            "The fix file has to be downloaded in your browser. \
         Save it to your Downloads folder",
        )
        .color(p.muted),
    ];
    if !name.is_empty() {
        spans.push(text::Span::new(" as ").color(p.muted));
        spans.push(
            text::Span::new(name.to_string())
                .font(home::semibold())
                .color(p.fg),
        );
    }
    spans.push(text::Span::new(", or pick it yourself once it is ready.").color(p.muted));
    spans
}

/// `.fixes-progress`: 4 px track, accent fill at the percentage.
fn progress_bar(app: &App, pct: f32) -> Element<'static, Message> {
    let p = theme::palette();
    let fill_width = home::shell_width(app) * pct.clamp(0.0, 100.0) / 100.0;
    let fill = container(Space::new())
        .width(Length::Fixed(fill_width))
        .height(4.0)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(p.accent)),
            ..container::Style::default()
        });
    container(fill)
        .width(Length::Fill)
        .height(4.0)
        .clip(true)
        .style(move |_theme: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(p.border)),
            border: iced::Border {
                radius: 999.0.into(),
                ..iced::Border::default()
            },
            ..container::Style::default()
        })
        .into()
}

/// The stage's action-row widgets (`flowButtons` + `bindFlowButtons`).
fn flow_button_widgets(app: &App, stage: &FixStage) -> Vec<Element<'static, Message>> {
    let mut widgets = Vec::new();
    for button_kind in flow_buttons(stage) {
        let widget = match button_kind {
            FixButton::OpenSteam if app.fixes.steam_opened => disabled_primary("Steam is open"),
            FixButton::OpenSteam => primary_button(
                button_kind.label(),
                Message::FixOpenSteamClicked,
                app.focus_target == Some(FocusTarget::FixesOpenSteam),
            ),
            FixButton::OpenDownloadPage => primary_button(
                button_kind.label(),
                Message::FixOpenPageClicked,
                app.focus_target == Some(FocusTarget::FixesOpenPage),
            ),
            FixButton::PickFile => home::secondary_button(
                button_kind.label(),
                Message::FixPickFileClicked,
                app.focus_target == Some(FocusTarget::FixesPickFile),
            ),
            FixButton::Cancel => home::secondary_button(
                button_kind.label(),
                Message::FixCancelClicked,
                app.focus_target == Some(FocusTarget::FixesCancel),
            ),
            FixButton::StartGame => primary_button(
                button_kind.label(),
                Message::FixStartGameClicked,
                app.focus_target == Some(FocusTarget::FixesStartGame),
            ),
            FixButton::Back | FixButton::BackToGames => {
                if button_kind.primary() {
                    primary_button(
                        button_kind.label(),
                        Message::FixBackToGames,
                        app.focus_target == Some(FocusTarget::FixesBackToGames),
                    )
                } else {
                    home::secondary_button(
                        button_kind.label(),
                        Message::FixBackToGames,
                        app.focus_target == Some(FocusTarget::FixesBackToGames),
                    )
                }
            }
        };
        widgets.push(widget);
    }
    widgets
}

/// A `.simple-primary` button (accent fill).
fn primary_button(label: &str, message: Message, focused: bool) -> Element<'static, Message> {
    let p = theme::palette();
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
            },
        )
        .into()
}

/// The disabled "Steam is open" primary button: no press target.
fn disabled_primary(label: &str) -> Element<'static, Message> {
    let p = theme::palette();
    button(text(label.to_string()).size(14).align_y(Alignment::Center))
        .padding(Padding {
            top: 6.0,
            right: 20.0,
            bottom: 6.0,
            left: 20.0,
        })
        .height(44.0)
        .style(
            move |_theme: &iced::Theme, _status: button::Status| button::Style {
                background: Some(iced::Background::Color(p.accent_soft)),
                border: iced::Border {
                    color: p.border,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                shadow: iced::Shadow::default(),
                text_color: p.muted,
                ..button::Style::default()
            },
        )
        .into()
}

// ── Icons ───────────────────────────────────────────────────────────
// Stroke colours are baked in (the iced svg widget has no per-instance
// tint in this build), like the library chip icons.

const CHECK_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#5fd08a' stroke-width='3' stroke-linecap='round' stroke-linejoin='round'><path d='M4.5 12.5L9.5 17.5L19.5 7.5'/></svg>";
const X_SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='#98a4ac' stroke-width='3' stroke-linecap='round'><path d='M6 6l12 12M18 6L6 18'/></svg>";

fn check_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(CHECK_SVG, &HANDLE, size)
}

fn x_icon(size: f32) -> svg::Svg<'static> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    home::icon(X_SVG, &HANDLE, size)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{App, FocusTarget, Message, Panel};
    use neomidra_core::fixes::FixGameRow;
    use neomidra_core::library::Reason;
    use neomidra_core::settings::Settings;
    use std::path::{Path, PathBuf};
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

    fn make_app() -> App {
        let data_dir = tempfile::tempdir().unwrap();
        let settings = test_settings(data_dir.path());
        std::mem::forget(data_dir);
        let steam_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(steam_dir.path().join("steamapps")).unwrap();
        let root = steam_dir.path().to_path_buf();
        std::mem::forget(steam_dir);
        App::with_settings_for_test(settings, Some(root))
    }

    /// An app whose URL opener records instead of launching a browser.
    fn recorder_app() -> (App, Arc<Mutex<Vec<String>>>) {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let recorded = opened.clone();
        let mut app = make_app();
        app.url_opener = Arc::new(move |url: &str| recorded.lock().unwrap().push(url.to_string()));
        (app, opened)
    }

    fn row(app_id: &str, name: &str, ready: bool, reason: Reason, has_fix: bool) -> FixGameRow {
        FixGameRow {
            app_id: app_id.to_string(),
            name: name.to_string(),
            ready,
            reason,
            has_fix,
        }
    }

    fn current_fixes_generation(app: &App) -> u64 {
        app.fixes_generation.load(Ordering::SeqCst)
    }

    fn load_rows(app: &mut App, rows: Vec<FixGameRow>) {
        let generation = current_fixes_generation(app);
        let _task = app.update(Message::FixesListLoaded(generation, rows));
    }

    fn loaded_app(rows: Vec<FixGameRow>) -> App {
        let mut app = make_app();
        let _task = app.update(Message::FixesOpened);
        let generation = current_fixes_generation(&app);
        let _task = app.update(Message::FixesListLoaded(generation, rows));
        app
    }

    fn button_labels(stage: &FixStage) -> Vec<&'static str> {
        flow_buttons(stage).iter().map(|b| b.label()).collect()
    }

    #[test]
    fn stale_list_load_from_previous_open_is_ignored() {
        let mut app = make_app();
        let _task = app.update(Message::FixesOpened);
        let stale = current_fixes_generation(&app);
        let _task = app.update(Message::FixesOpened);
        let fresh = current_fixes_generation(&app);
        assert_ne!(stale, fresh);

        let _task = app.update(Message::FixesListLoaded(
            stale,
            vec![row("999", "Stale", true, Reason::Ready, true)],
        ));
        assert!(
            app.fixes.games.is_none(),
            "stale list scan must not land on the fresh panel"
        );

        let _task = app.update(Message::FixesListLoaded(
            fresh,
            vec![row("400", "Portal", true, Reason::Ready, true)],
        ));
        let games = app.fixes.games.as_ref().expect("fresh scan landed");
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].app_id, "400");
    }

    #[test]
    fn stage_step_mapping() {
        assert_eq!(
            stage_step(
                &FixStage::Manifests {
                    message: String::new()
                },
                false
            ),
            2
        );
        assert_eq!(
            stage_step(
                &FixStage::Downloading {
                    bytes_done: 0,
                    bytes_total: 1,
                    message: String::new()
                },
                false
            ),
            3
        );
        assert_eq!(
            stage_step(
                &FixStage::Extracting {
                    message: String::new()
                },
                false
            ),
            4
        );
        assert_eq!(
            stage_step(
                &FixStage::DownloadRequired {
                    reason: Reason::NotDownloaded,
                    message: String::new()
                },
                true
            ),
            2
        );
        // The rest of the `stageStep()` table (`fixes.js`).
        assert_eq!(
            stage_step(
                &FixStage::Start {
                    message: String::new()
                },
                false
            ),
            1
        );
        assert_eq!(
            stage_step(
                &FixStage::DownloadRequired {
                    reason: Reason::Busy,
                    message: String::new()
                },
                false
            ),
            1
        );
        assert_eq!(
            stage_step(
                &FixStage::WaitingDownload {
                    pct: 10.0,
                    message: String::new()
                },
                false
            ),
            1
        );
        assert_eq!(
            stage_step(
                &FixStage::WaitingDownload {
                    pct: 10.0,
                    message: String::new()
                },
                true
            ),
            2
        );
        assert_eq!(
            stage_step(
                &FixStage::ManualDownload {
                    url: "https://example.invalid/f.zip".to_string(),
                    name: "x".to_string(),
                    message: String::new()
                },
                false
            ),
            3
        );
        assert_eq!(
            stage_step(
                &FixStage::WaitingFile {
                    message: String::new()
                },
                false
            ),
            3
        );
        assert_eq!(
            stage_step(
                &FixStage::Done {
                    message: String::new()
                },
                false
            ),
            4
        );
        assert_eq!(
            stage_step(
                &FixStage::Error {
                    message: "boom".to_string()
                },
                false
            ),
            1
        );
        assert_eq!(
            stage_step(
                &FixStage::Cancelled {
                    message: String::new()
                },
                false
            ),
            1
        );
    }

    #[test]
    fn speed_smoothing_and_format() {
        // `_dlSpeed = _dlSpeed ? (_dlSpeed * 0.7 + instant * 0.3) : instant`.
        assert!((smooth_speed(0.0, 10.0) - 10.0).abs() < f64::EPSILON);
        assert!((smooth_speed(10.0, 20.0) - 13.0).abs() < 1e-9);
        assert!((smooth_speed(10.0, 0.0) - 7.0).abs() < 1e-9);

        // `_fmtMB`: one decimal place, mebibytes.
        assert_eq!(format_mb(0.0), "0.0");
        assert_eq!(format_mb(1_048_576.0), "1.0");
        assert_eq!(format_mb(1_572_864.0), "1.5");

        // `_downloadingText` assembly (base text plus MB/MB/s suffixes).
        let mut state = FixesState {
            stage: Some(FixStage::Downloading {
                bytes_done: 1_048_576,
                bytes_total: 2_097_152,
                message: "Downloading the fix".to_string(),
            }),
            dl_bytes: 1_048_576,
            dl_total: 2_097_152,
            ..Default::default()
        };
        assert_eq!(
            stage_message(&state),
            "Downloading the fix — 1.0 MB / 2.0 MB"
        );
        state.dl_speed = 1_572_864.0;
        assert_eq!(
            stage_message(&state),
            "Downloading the fix — 1.0 MB / 2.0 MB - 1.5 MB/s"
        );
    }

    #[test]
    fn fix_buttons_per_stage() {
        assert_eq!(
            button_labels(&FixStage::DownloadRequired {
                reason: Reason::NotDownloaded,
                message: String::new()
            }),
            vec!["Download in Steam", "Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::WaitingDownload {
                pct: 0.0,
                message: String::new()
            }),
            vec!["Download in Steam", "Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::ManualDownload {
                url: "https://example.invalid/f.zip".to_string(),
                name: "x".to_string(),
                message: String::new()
            }),
            vec!["Open download page", "I have the file", "Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::WaitingFile {
                message: String::new()
            }),
            vec!["Open download page", "I have the file", "Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::Done {
                message: String::new()
            }),
            vec!["Start game", "Back"]
        );
        assert_eq!(
            button_labels(&FixStage::Error {
                message: "boom".to_string()
            }),
            vec!["Back to games"]
        );
        assert_eq!(
            button_labels(&FixStage::Cancelled {
                message: String::new()
            }),
            vec!["Back to games"]
        );
        // Every other stage falls through to the lone Cancel button.
        assert_eq!(
            button_labels(&FixStage::Start {
                message: String::new()
            }),
            vec!["Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::Manifests {
                message: String::new()
            }),
            vec!["Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::Downloading {
                bytes_done: 0,
                bytes_total: 0,
                message: String::new()
            }),
            vec!["Cancel"]
        );
        assert_eq!(
            button_labels(&FixStage::Extracting {
                message: String::new()
            }),
            vec!["Cancel"]
        );
    }

    #[test]
    fn stage_message_prefers_carried_bridge_text() {
        // Task 11b: a non-empty carried message wins over the JS
        // fallback; an empty one keeps the fallback.
        let mut state = FixesState {
            stage: Some(FixStage::WaitingDownload {
                pct: 10.0,
                message: "Steam is working on the game files".to_string(),
            }),
            ..Default::default()
        };
        assert_eq!(stage_message(&state), "Steam is working on the game files");
        // The two JS-constant stages ignore carried bridge text.
        state.stage = Some(FixStage::DownloadRequired {
            reason: Reason::Busy,
            message: "Download the game in Steam before applying a fix".to_string(),
        });
        assert_eq!(stage_message(&state), "Waiting for the game download");
        state.stage = Some(FixStage::ManualDownload {
            url: "https://example.invalid/fix.zip".to_string(),
            name: "x".to_string(),
            message: "Download the fix in your browser".to_string(),
        });
        assert_eq!(stage_message(&state), "Waiting for the fix file");
        state.stage = Some(FixStage::WaitingFile {
            message: "Waiting for the fix file to finish downloading".to_string(),
        });
        assert_eq!(
            stage_message(&state),
            "Waiting for the fix file to finish downloading"
        );
        state.stage = Some(FixStage::WaitingDownload {
            pct: 10.0,
            message: String::new(),
        });
        assert_eq!(stage_message(&state), "Waiting for Steam");
        state.stage = Some(FixStage::Manifests {
            message: "Installing the manifests this fix needs".to_string(),
        });
        assert_eq!(
            stage_message(&state),
            "Installing the manifests this fix needs"
        );
        state.stage = Some(FixStage::Extracting {
            message: "Extracting the fix into Game400".to_string(),
        });
        assert_eq!(stage_message(&state), "Extracting the fix into Game400");
        state.stage = Some(FixStage::Done {
            message: "Fix applied to 2 file(s). Start the game from Steam.".to_string(),
        });
        assert_eq!(
            stage_message(&state),
            "Fix applied to 2 file(s). Start the game from Steam."
        );
        // Downloading keeps its byte suffixes on the carried base.
        state.stage = Some(FixStage::Downloading {
            bytes_done: 1_048_576,
            bytes_total: 2_097_152,
            message: "Downloading the fix".to_string(),
        });
        state.dl_bytes = 1_048_576;
        state.dl_total = 2_097_152;
        assert_eq!(
            stage_message(&state),
            "Downloading the fix — 1.0 MB / 2.0 MB"
        );
    }

    #[test]
    fn status_lines_match_js() {
        // `statusLine` in `fixes.js`: not ready -> reason label; ready
        // with no fix -> "No fix yet"; ready with a fix -> "Available".
        // (The middle case is unreachable through the Python/core
        // bridge, which filters to indexed games — kept for parity.)
        assert_eq!(
            status_line(&row("400", "Portal", true, Reason::Ready, true)),
            "Available"
        );
        assert_eq!(
            status_line(&row("400", "Portal", true, Reason::Ready, false)),
            "No fix yet"
        );
        assert_eq!(
            status_line(&row("401", "Half-Life", false, Reason::NotDownloaded, true)),
            "Not downloaded"
        );
        assert_eq!(
            status_line(&row("402", "Busy Game", false, Reason::Busy, true)),
            "Steam busy"
        );
        assert_eq!(
            status_line(&row("403", "Updating", false, Reason::UpdateRequired, true)),
            "Update needed"
        );
    }

    #[test]
    fn list_open_and_click_starts_flow() {
        let mut app = make_app();
        app.fixes.games = Some(vec![row("999", "Stale", true, Reason::Ready, true)]);

        // Opening preserves the cached rows for immediate render
        // (`open()` → `refresh()` renders `_games`, then reloads;
        // fix round 1). Only a never-loaded list is in loading state.
        let _task = app.update(Message::FixesOpened);
        assert_eq!(app.panel, Panel::Fixes);
        assert_eq!(
            app.fixes.games.as_ref().map(|games| games.len()),
            Some(1),
            "cached rows stay rendered across reopen"
        );
        assert_eq!(app.fixes.games.as_ref().unwrap()[0].app_id, "999");
        assert!(app.fixes.active.is_none());
        drop(app.view());

        let ready = row("400", "Portal", true, Reason::Ready, true);
        let busy = row("401", "Half-Life", false, Reason::Busy, true);
        load_rows(&mut app, vec![ready, busy]);
        assert_eq!(app.fixes.games.as_ref().unwrap().len(), 2);
        drop(app.view());

        // Clicking a row starts its flow at the `start` stage with a
        // fresh cancellation token (the spawn stream is lazy, so the
        // returned task dropped here never runs the core flow).
        let _task = app.update(Message::FixGameClicked("400".to_string()));
        let active = app.fixes.active.as_ref().expect("active game");
        assert_eq!(active.app_id, "400");
        assert_eq!(active.name, "Portal");
        assert_eq!(
            app.fixes.stage,
            Some(FixStage::Start {
                message: String::new()
            })
        );
        assert_eq!(app.fixes.progress, 0.0);
        let token = app.fixes.cancel.clone().expect("cancel token");
        assert!(!token.is_cancelled());
        drop(app.view());

        // A click for a game not in the list is ignored (after Back).
        let _task = app.update(Message::FixBackToGames);
        assert!(app.fixes.active.is_none());
        let _task = app.update(Message::FixGameClicked("999".to_string()));
        assert!(app.fixes.active.is_none());
    }

    #[test]
    fn stage_updates_progress_speed_and_terminal() {
        let mut app = loaded_app(vec![row("400", "Portal", true, Reason::Ready, true)]);
        let _task = app.update(Message::FixGameClicked("400".to_string()));

        // First download chunk: counters reset, progress from bytes.
        let _task = app.update(Message::FixStageReceived(FixStage::Downloading {
            bytes_done: 1_048_576,
            bytes_total: 2_097_152,
            message: "Downloading the fix".to_string(),
        }));
        assert_eq!(app.fixes.progress, 50.0);
        assert_eq!(app.fixes.dl_bytes, 1_048_576);
        assert_eq!(app.fixes.dl_total, 2_097_152);
        assert_eq!(
            app.fixes.dl_speed, 0.0,
            "no speed sample on the first chunk"
        );
        assert_eq!(
            stage_message(&app.fixes),
            "Downloading the fix — 1.0 MB / 2.0 MB"
        );

        // Same byte count again: the instant sample is zero, so the
        // smoothed speed decays to 70% of the preset value.
        app.fixes.dl_speed = 10_485_760.0;
        app.fixes.dl_last_bytes = 1_048_576;
        app.fixes.dl_last_at = Some(Instant::now());
        let _task = app.update(Message::FixStageReceived(FixStage::Downloading {
            bytes_done: 1_048_576,
            bytes_total: 2_097_152,
            message: "Downloading the fix".to_string(),
        }));
        assert!((app.fixes.dl_speed - 7_340_032.0).abs() < 1.0);
        assert_eq!(
            stage_message(&app.fixes),
            "Downloading the fix — 1.0 MB / 2.0 MB - 7.0 MB/s"
        );

        // Waiting polls carry their own percentage (bar source).
        let _task = app.update(Message::FixStageReceived(FixStage::WaitingDownload {
            pct: 25.0,
            message: String::new(),
        }));
        assert_eq!(app.fixes.progress, 25.0);

        // The manifests stage arms the step-2 flag for the re-download
        // wait that follows it in the differ flow.
        let _task = app.update(Message::FixStageReceived(FixStage::Manifests {
            message: "Downloading manifests".to_string(),
        }));
        assert!(app.fixes.manual_reason_manifests);
        assert_eq!(
            stage_step(
                &FixStage::WaitingDownload {
                    pct: 0.0,
                    message: String::new()
                },
                app.fixes.manual_reason_manifests
            ),
            2
        );

        // Terminal stages drop the cached list (`_games = null` in the
        // JS) so returning to the list reloads it.
        let _task = app.update(Message::FixStageReceived(FixStage::Done {
            message: "Fix applied to 2 file(s). Start the game from Steam.".to_string(),
        }));
        assert!(app.fixes.games.is_none());
        assert_eq!(
            stage_message(&app.fixes),
            "Fix applied to 2 file(s). Start the game from Steam."
        );
        drop(app.view());

        // Back from a finished flow does not cancel its token (the JS
        // `fixes-back` handler never calls `fixes_cancel`).
        let token = app.fixes.cancel.clone().expect("cancel token");
        let _task = app.update(Message::FixBackToGames);
        assert!(!token.is_cancelled());
        assert!(app.fixes.active.is_none());
        assert_eq!(app.panel, Panel::Fixes, "back returns to the list, not out");
        assert!(app.fixes.games.is_none(), "list reloads on return");
    }

    #[test]
    fn back_cancels_unfinished_flow_and_drops_stale_stages() {
        let mut app = loaded_app(vec![row("400", "Portal", true, Reason::Ready, true)]);
        let _task = app.update(Message::FixGameClicked("400".to_string()));
        let token = app.fixes.cancel.clone().expect("cancel token");

        // Head Back mid-flow cancels (`bindBack`'s `fixes_cancel`).
        let _task = app.update(Message::FixBackToGames);
        assert!(token.is_cancelled(), "unfinished flow is cancelled on Back");
        assert!(app.fixes.active.is_none());
        assert!(app.fixes.stage.is_none());
        // …but the cached rows stay rendered while the reload runs
        // (`refresh()` renders `_games` first; fix round 1).
        assert_eq!(
            app.fixes.games.as_ref().map(|games| games.len()),
            Some(1),
            "unfinished Back preserves the cached list"
        );

        // A late stage from the orphaned stream is dropped.
        let _task = app.update(Message::FixStageReceived(FixStage::Done {
            message: String::new(),
        }));
        assert!(app.fixes.stage.is_none());
        assert!(app.fixes.active.is_none());

        // Closing the panel outright also cancels a running flow.
        load_rows(
            &mut app,
            vec![row("400", "Portal", true, Reason::Ready, true)],
        );
        let _task = app.update(Message::FixGameClicked("400".to_string()));
        let token = app.fixes.cancel.clone().expect("cancel token");
        let _task = app.update(Message::ClosePanel);
        assert_eq!(app.panel, Panel::None);
        assert!(token.is_cancelled(), "panel close cancels the flow token");

        // Back on the plain list closes the panel (`bindBack` else arm).
        let mut app = loaded_app(vec![row("400", "Portal", true, Reason::Ready, true)]);
        let _task = app.update(Message::FixBackToGames);
        assert_eq!(app.panel, Panel::None);
    }

    #[test]
    fn flow_button_clicks_are_wired() {
        let (mut app, opened) = recorder_app();
        let _task = app.update(Message::FixesOpened);
        load_rows(
            &mut app,
            vec![row("400", "Portal", true, Reason::Ready, true)],
        );
        let _task = app.update(Message::FixGameClicked("400".to_string()));

        // Download in Steam opens the install URI once (no ACF in
        // the temp root — the validate branch has its own test),
        // then the button disables itself as "Steam is open".
        let _task = app.update(Message::FixStageReceived(FixStage::DownloadRequired {
            reason: Reason::NotDownloaded,
            message: "Download the game in Steam before applying a fix".to_string(),
        }));
        let _task = app.update(Message::FixOpenSteamClicked);
        assert_eq!(opened.lock().unwrap().as_slice(), ["steam://install/400"]);
        assert!(app.fixes.steam_opened);
        let _task = app.update(Message::FixOpenSteamClicked);
        assert_eq!(opened.lock().unwrap().len(), 1, "disabled button is inert");
        drop(app.view());

        // The manual stage stores the page target and re-enables the
        // fresh button row; Open download page uses it.
        let _task = app.update(Message::FixStageReceived(FixStage::ManualDownload {
            url: "https://example.invalid/fix.zip".to_string(),
            name: "Portal Fix".to_string(),
            message: "Download the fix in your browser".to_string(),
        }));
        assert!(
            !app.fixes.steam_opened,
            "stage change re-renders the buttons"
        );
        let manual = app.fixes.manual.as_ref().expect("manual target");
        assert_eq!(manual.url, "https://example.invalid/fix.zip");
        assert_eq!(manual.name, "Portal Fix");
        let _task = app.update(Message::FixOpenPageClicked);
        assert_eq!(
            opened.lock().unwrap().last().unwrap(),
            "https://example.invalid/fix.zip"
        );
        drop(app.view());

        // Picking a file spawns the dialog (task dropped unexecuted);
        // the supplied path is forwarded into the core supply
        // channel. A stale-generation supply (a picker result from
        // before a Back/close/reopen) is dropped without touching
        // the current picker's guard (fix round 1).
        let _task = app.update(Message::FixPickFileClicked);
        assert!(app.fixes.picker_open);
        let generation = app.fixes_generation.load(Ordering::SeqCst);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<PathBuf>(4);
        app.fixes.supply = Some(tx);
        let supplied = PathBuf::from("C:\\Downloads\\fix.zip");
        let _task = app.update(Message::FixFileSupplied(
            generation.wrapping_add(99),
            supplied.clone(),
        ));
        assert!(
            app.fixes.picker_open,
            "stale supply leaves the picker guard"
        );
        assert!(rx.try_recv().is_err(), "stale supply is not forwarded");
        let _task = app.update(Message::FixFileSupplied(generation, supplied.clone()));
        assert!(!app.fixes.picker_open);
        assert_eq!(rx.try_recv().unwrap(), supplied);

        // A supply outside the manual wait is gated even with the
        // current generation (the picker button only exists there).
        let _task = app.update(Message::FixStageReceived(FixStage::Downloading {
            bytes_done: 1,
            bytes_total: 2,
            message: "Downloading the fix".to_string(),
        }));
        app.fixes.picker_open = true;
        let _task = app.update(Message::FixFileSupplied(generation, supplied.clone()));
        assert!(!app.fixes.picker_open);
        assert!(
            rx.try_recv().is_err(),
            "out-of-stage supply is not forwarded"
        );

        // Cancel fires the token and stays on the flow screen.
        let token = app.fixes.cancel.clone().expect("cancel token");
        let _task = app.update(Message::FixCancelClicked);
        assert!(token.is_cancelled());
        assert!(app.fixes.active.is_some());

        // Start game on the done screen opens the rungame URI.
        let (mut app, opened) = recorder_app();
        let _task = app.update(Message::FixesOpened);
        load_rows(
            &mut app,
            vec![row("400", "Portal", true, Reason::Ready, true)],
        );
        let _task = app.update(Message::FixGameClicked("400".to_string()));
        let _task = app.update(Message::FixStageReceived(FixStage::Done {
            message: String::new(),
        }));
        let _task = app.update(Message::FixStartGameClicked);
        assert_eq!(opened.lock().unwrap().as_slice(), ["steam://rungameid/400"]);
    }

    #[test]
    fn focus_targets_match_dom_order() {
        // List: head Back, then one stop per row; the empty state has
        // the Discord button; loading only the head Back.
        // Recorder opener: the open-Steam click below must not
        // launch the real Steam from the test suite.
        let (mut app, opened) = recorder_app();
        let _task = app.update(Message::FixesOpened);
        load_rows(
            &mut app,
            vec![
                row("400", "Portal", true, Reason::Ready, true),
                row("401", "Half-Life", false, Reason::Busy, true),
            ],
        );
        assert_eq!(
            focus_targets(&app),
            vec![
                FocusTarget::PanelClose,
                FocusTarget::FixesRow("400".to_string()),
                FocusTarget::FixesRow("401".to_string()),
            ]
        );

        let empty = loaded_app(Vec::new());
        assert_eq!(
            focus_targets(&empty),
            vec![FocusTarget::PanelClose, FocusTarget::FixesDiscord]
        );
        drop(empty.view());

        let mut loading = make_app();
        let _task = loading.update(Message::FixesOpened);
        assert_eq!(focus_targets(&loading), vec![FocusTarget::PanelClose]);
        drop(loading.view());

        // Flow: head Back, then the stage's buttons in render order.
        let _task = app.update(Message::FixGameClicked("400".to_string()));
        let _task = app.update(Message::FixStageReceived(FixStage::DownloadRequired {
            reason: Reason::NotDownloaded,
            message: "Download the game in Steam before applying a fix".to_string(),
        }));
        assert_eq!(
            focus_targets(&app),
            vec![
                FocusTarget::PanelClose,
                FocusTarget::FixesOpenSteam,
                FocusTarget::FixesCancel,
            ]
        );
        // Once Steam is open its button is disabled and leaves the order.
        let _task = app.update(Message::FixOpenSteamClicked);
        assert_eq!(opened.lock().unwrap().as_slice(), ["steam://install/400"]);
        assert_eq!(
            focus_targets(&app),
            vec![FocusTarget::PanelClose, FocusTarget::FixesCancel]
        );

        let _task = app.update(Message::FixStageReceived(FixStage::ManualDownload {
            url: "https://example.invalid/fix.zip".to_string(),
            name: "Portal Fix".to_string(),
            message: "Download the fix in your browser".to_string(),
        }));
        assert_eq!(
            focus_targets(&app),
            vec![
                FocusTarget::PanelClose,
                FocusTarget::FixesOpenPage,
                FocusTarget::FixesPickFile,
                FocusTarget::FixesCancel,
            ]
        );

        let _task = app.update(Message::FixStageReceived(FixStage::Done {
            message: String::new(),
        }));
        assert_eq!(
            focus_targets(&app),
            vec![
                FocusTarget::PanelClose,
                FocusTarget::FixesStartGame,
                FocusTarget::FixesBackToGames,
            ]
        );

        let _task = app.update(Message::FixStageReceived(FixStage::Error {
            message: "boom".to_string(),
        }));
        assert_eq!(
            focus_targets(&app),
            vec![FocusTarget::PanelClose, FocusTarget::FixesBackToGames]
        );
    }

    #[test]
    fn reason_status_text_matches_bridge() {
        // `_REASON_TEXT` in `fixes_bridge.py`, verbatim.
        assert_eq!(
            reason_status_text(Reason::NotDownloaded),
            "Waiting for Steam to start the download"
        );
        assert_eq!(
            reason_status_text(Reason::Downloading),
            "Steam is downloading the game"
        );
        assert_eq!(
            reason_status_text(Reason::UpdateRequired),
            "Steam needs to update the game"
        );
        assert_eq!(
            reason_status_text(Reason::Busy),
            "Steam is working on the game files"
        );
        assert_eq!(
            reason_status_text(Reason::Incomplete),
            "The game files are incomplete"
        );
        // `Ready` never rides a DownloadRequired; the JS fallback
        // wording stands for it.
        assert_eq!(
            reason_status_text(Reason::Ready),
            "Waiting for the game download"
        );

        // DownloadRequired always shows the JS constant
        // (`_messageForStage`, fixes.js:282), whatever reason or
        // carried message it rides.
        let state = FixesState {
            stage: Some(FixStage::DownloadRequired {
                reason: Reason::Busy,
                message: "Download the game in Steam before applying a fix".to_string(),
            }),
            ..Default::default()
        };
        assert_eq!(stage_message(&state), "Waiting for the game download");
        // A message-less WaitingDownload keeps its JS fallback;
        // core stages normally carry the bridge reason text (11b).
        let state = FixesState {
            stage: Some(FixStage::WaitingDownload {
                pct: 40.0,
                message: String::new(),
            }),
            ..Default::default()
        };
        assert_eq!(stage_message(&state), "Waiting for Steam");
    }

    #[test]
    fn open_steam_selects_validate_when_acf_exists() {
        assert_eq!(steam_validate_uri("400"), "steam://validate/400");

        // ACF present under the Steam root → validate (Python's
        // `_bridge_fixes_open_download` verb selection).
        let (mut app, opened) = recorder_app();
        let _task = app.update(Message::FixesOpened);
        load_rows(
            &mut app,
            vec![row("400", "Portal", true, Reason::Ready, true)],
        );
        let _task = app.update(Message::FixGameClicked("400".to_string()));
        let _task = app.update(Message::FixStageReceived(FixStage::DownloadRequired {
            reason: Reason::Busy,
            message: "Download the game in Steam before applying a fix".to_string(),
        }));
        let root = app.steam_path.clone().expect("steam root");
        std::fs::write(
            root.join("steamapps/appmanifest_400.acf"),
            "\"AppState\"\n{\n}\n",
        )
        .unwrap();
        let _task = app.update(Message::FixOpenSteamClicked);
        assert_eq!(
            opened.lock().unwrap().as_slice(),
            ["steam://validate/400"],
            "an existing ACF selects validate, not install"
        );
        assert!(app.fixes.steam_opened);
        drop(app.view());
    }

    #[test]
    fn synthetic_zero_download_prelude_does_not_seed_speed_baseline() {
        let mut app = loaded_app(vec![row("400", "Portal", true, Reason::Ready, true)]);
        let _task = app.update(Message::FixGameClicked("400".to_string()));

        // The core's synthetic Downloading{0, 0} marker before a
        // direct-link attempt: no baseline sample is taken from it,
        // so the first real chunk computes no bogus instant speed.
        let _task = app.update(Message::FixStageReceived(FixStage::Downloading {
            bytes_done: 0,
            bytes_total: 0,
            message: "Downloading the fix".to_string(),
        }));
        assert_eq!(app.fixes.dl_speed, 0.0);
        assert!(app.fixes.dl_last_at.is_none(), "prelude sets no baseline");
        assert_eq!(app.fixes.dl_last_bytes, 0);

        let _task = app.update(Message::FixStageReceived(FixStage::Downloading {
            bytes_done: 1_048_576,
            bytes_total: 2_097_152,
            message: "Downloading the fix".to_string(),
        }));
        assert_eq!(app.fixes.dl_speed, 0.0, "first real chunk takes no sample");
        assert!(
            app.fixes.dl_last_at.is_some(),
            "real chunk seeds the baseline"
        );
        assert_eq!(app.fixes.progress, 50.0);

        // The next chunk samples against that baseline.
        let _task = app.update(Message::FixStageReceived(FixStage::Downloading {
            bytes_done: 2_097_152,
            bytes_total: 2_097_152,
            message: "Downloading the fix".to_string(),
        }));
        assert!(app.fixes.dl_speed > 0.0, "second real chunk samples speed");
    }

    #[test]
    fn manual_detail_spans_form_one_wrapping_paragraph() {
        // With a name: base + " as " + semibold name + tail, one
        // span list for a single wrapping Rich paragraph.
        let with_name = manual_detail_spans("Portal Fix");
        assert_eq!(with_name.len(), 4);
        assert!(
            with_name[0].font.is_none(),
            "base run is regular muted text"
        );
        assert!(
            with_name[2].font.is_some(),
            "name run is the <strong> emphasis"
        );
        let joined = with_name
            .iter()
            .map(|span| format!("{span:?}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("Downloads folder"), "spans: {joined}");
        assert!(joined.contains("Portal Fix"), "spans: {joined}");
        assert!(joined.contains("pick it yourself"), "spans: {joined}");

        // Without a name the emphasis and its lead-in are omitted
        // (the JS conditional), leaving base + tail.
        let without = manual_detail_spans("");
        assert_eq!(without.len(), 2);
        let joined = without
            .iter()
            .map(|span| format!("{span:?}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!joined.contains(" as "), "spans: {joined}");
    }
}
