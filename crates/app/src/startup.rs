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

//! Boot-time background work, mirroring the startup wiring in
//! `Main_gui.py` + `sff/gui/web_bridge.py`:
//!
//! * the tray icon (created on `WindowOpened`, retried every 3 s for
//!   up to 5 min when creation fails, like `sff/ui/tray_icon.py`);
//! * the old-format LetUpdate override migration (unconditional,
//!   failures swallowed like Python's try/except-pass around
//!   `migrate_old_format`) and the bridge's Steam-dirs/helper ensure
//!   (the helper install alone gated on `let_update_helper_disabled`);
//! * the manifest preserver watcher (`manifest_preserve`, default ON);
//! * the LumaCore version check (drives the home gate), the 3 s-delayed
//!   provider key probe, the 8 s-delayed pattern-cache prewarm, the
//!   Steam search warmup, the self-update check (gated on
//!   `auto_update_check`, default ON), and the store-metadata cache
//!   overlay load (background, skipped when no cache files exist;
//!   packed embedded metadata is live from the first frame);
//! * always launching maximized, and saving window geometry on
//!   close (the Rust `window_geometry` value is this app's own
//!   `x,y,w,h` encoding; it is recorded for compatibility but not
//!   restored as a size — restoring it would un-maximize the window).
//!
//! Every settings-touching job loads a fresh `Settings` from the data
//! dir inside its task (the bridge pattern: Python reads the global
//! store per call), never borrowing `App`'s instance across an await.
//! The resolved Steam path is written into that fresh instance first,
//! because `lumacore::check_update_forced` reads it from settings.

use crate::cover;
use crate::state::{App, Message, MetadataSwap};
use crate::tray::Tray;
use iced::{Point, Size, Task, window};
use neomidra_core::lumacore::{check_update_forced, prewarm_pattern_cache};
use neomidra_core::preserver;
use neomidra_core::settings::{Settings, data_dir, keys};
use neomidra_core::update_pins::{ensure_helper_installed, migrate_override_format};
use neomidra_providers::datasets;
use neomidra_providers::hubcap::HubcapClient;
use neomidra_providers::probe::probe_keys;
use neomidra_providers::ryuu::RyuuClient;
use neomidra_providers::steam_search;
use std::time::{Duration, Instant};

/// Tray creation retry cadence in `TrayPoll` ticks: the poll runs
/// every 200 ms (`state::TRAY_POLL_INTERVAL`), so 15 ticks = Python's
/// 3 s retry interval (`tray_icon.py` `_RETRY_INTERVAL_MS`).
pub(crate) const TRAY_RETRY_POLLS: u32 = 15;
/// Tray creation attempts after the initial one: 100 × 3 s = Python's
/// 5 min retry budget (`_RETRY_TIMEOUT_MS`).
pub(crate) const TRAY_RETRY_MAX_ATTEMPTS: u32 = 100;
/// Provider key probe delay after launch (`QTimer.singleShot(3000,
/// ...)` in the bridge).
const PROBE_DELAY: Duration = Duration::from_secs(3);
/// Pattern prewarm delay after launch (`QTimer.singleShot(8000, ...)`
/// in `Main_gui.py`).
const PREWARM_DELAY: Duration = Duration::from_secs(8);
/// Self-update check endpoint. Python's `Updater._LATEST_URL` points
/// at the Python repo; the Rust port checks its own releases (brief).
const SELF_UPDATE_URL: &str = "https://api.github.com/repos/drappula/NeoMidra-rs/releases/latest";
/// Human-facing releases page: the fallback notice target and the
/// only link prefix accepted from the API's `html_url`.
const RELEASES_URL: &str = "https://github.com/drappula/NeoMidra-rs/releases/latest";
const UPDATE_URL_PREFIX: &str = "https://github.com/drappula/NeoMidra-rs/";
/// Self-update request budget; the shared client has no global timeout.
const SELF_UPDATE_TIMEOUT: Duration = Duration::from_secs(15);

/// A newer NeoMidra release found by the startup self-update check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateNotice {
    pub tag: String,
    pub url: String,
}

/// A close (hide-to-tray or quit) waiting for the window position
/// fetch that precedes the geometry save — see [`close_requested`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingClose {
    Hide(window::Id),
    Quit,
}

// ── Version comparison ──────────────────────────────────────────────

/// `sff/updater.py` `_parse_version`: strip whitespace, strip leading
/// v/V characters, split on `.`/`-`, and take the leading run of
/// integer parts (the first non-numeric part ends the version).
/// Python ints are unbounded, so an all-digit part that overflows
/// `i64` saturates at `i64::MAX` and parsing continues, instead of
/// ending the version early (absurd tags only).
fn parse_version(tag: &str) -> Vec<i64> {
    let stripped = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = Vec::new();
    for part in stripped.split(['.', '-']) {
        match part.parse::<i64>() {
            Ok(value) => parts.push(value),
            Err(_) if is_saturating_digits(part) => parts.push(i64::MAX),
            Err(_) => break,
        }
    }
    parts
}

/// Whether `part` is a non-empty run of ASCII digits with an
/// optional leading `+` — the shape whose `i64` parse fails only by
/// overflowing (Python's `int()` would succeed with a big int).
fn is_saturating_digits(part: &str) -> bool {
    let digits = part.strip_prefix('+').unwrap_or(part);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// `sff/updater.py` `is_newer_version`: zero-padded tuple comparison.
pub(crate) fn is_newer_tag(remote_tag: &str, current: &str) -> bool {
    let mut remote = parse_version(remote_tag);
    let mut ours = parse_version(current);
    let width = remote.len().max(ours.len());
    remote.resize(width, 0);
    ours.resize(width, 0);
    remote > ours
}

// ── Window geometry ─────────────────────────────────────────────────

/// Parse a saved `window_geometry` value: `x,y,w,h` with x/y allowed
/// empty (position unknown at save time). Anything else — including a
/// Python-era Qt geometry hex string — is `None`, and the window
/// defaults (1020×780, centred) stand, like Python's resize fallback.
/// Test-only now: production launches always maximize instead of
/// restoring the saved size.
#[cfg(test)]
fn parse_geometry(raw: &str) -> Option<(Option<Point>, Size)> {
    let mut fields = raw.split(',').map(str::trim);
    let x_raw = fields.next()?;
    let y_raw = fields.next()?;
    let w_raw = fields.next()?;
    let h_raw = fields.next()?;
    if fields.next().is_some() {
        return None;
    }
    let parse = |raw: &str| raw.parse::<f32>().ok().filter(|v| v.is_finite());
    let (width, height) = (parse(w_raw)?, parse(h_raw)?);
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let position = match (parse(x_raw), parse(y_raw)) {
        (Some(x), Some(y)) => Some(Point::new(x, y)),
        (None, None) if x_raw.is_empty() && y_raw.is_empty() => None,
        _ => return None,
    };
    Some((position, Size::new(width, height)))
}

fn format_geometry(position: Option<Point>, size: Size) -> String {
    let rounded = |v: f32| v.round() as i64;
    match position {
        Some(point) => format!(
            "{},{},{},{}",
            rounded(point.x),
            rounded(point.y),
            rounded(size.width),
            rounded(size.height)
        ),
        None => format!(",,{},{}", rounded(size.width), rounded(size.height)),
    }
}

/// Save the current geometry under `window_geometry`, swallowing
/// failures like Python's closeEvent try/except. The write merges
/// onto a fresh load of the on-disk map instead of saving `App`'s
/// in-memory settings: background tasks (LumaCore check stamps,
/// probe dead-flags) persist through their
/// own fresh instances, and writing the possibly-stale in-memory map
/// here would clobber those stamps. On success the in-memory key is
/// synced too (no write), so later reads in this session agree.
fn save_geometry(app: &mut App, position: Option<Point>) {
    let size = app.window_size.unwrap_or(Size::new(1020.0, 780.0));
    let rendered = format_geometry(position, size);
    let mut fresh = Settings::load(app.settings.dir());
    fresh.set_string(keys::WINDOW_GEOMETRY, &rendered);
    match fresh.save() {
        Ok(()) => {
            app.settings.set_string(keys::WINDOW_GEOMETRY, &rendered);
            tracing::debug!("window geometry saved: {rendered}");
        }
        Err(err) => {
            tracing::debug!("window geometry save failed: {err}");
        }
    }
}

// ── Tray ────────────────────────────────────────────────────────────

/// The one `tray-icon` failure that can never succeed on retry
/// (creation off the GUI thread). Python retries only the
/// tray-unavailable case and gives up immediately on creation
/// exceptions (`tray_icon.py` `_setup_attempt`); tray-icon exposes
/// no availability probe, so OS creation failures still retry here
/// (bounded, warn-logged) — but a wrong-thread failure burns the
/// retry budget at once.
const TRAY_PERMANENT_ERROR: &str = "not on the main thread";

fn try_create_tray(app: &mut App) {
    match Tray::new() {
        Ok(tray) => {
            tracing::debug!("system tray created");
            app.tray = Some(tray);
        }
        Err(err) if err.contains(TRAY_PERMANENT_ERROR) => {
            tracing::error!("system tray creation failed permanently ({err}); not retrying");
            app.tray_retry_attempts = TRAY_RETRY_MAX_ATTEMPTS;
        }
        Err(err) => tracing::warn!("system tray unavailable: {err}"),
    }
}

/// One `TrayPoll` tick: drain tray commands when a tray exists;
/// otherwise count toward the next bounded creation retry (Python
/// retries every 3 s for up to 5 min instead of giving up). Retries
/// only run once a window exists, like Python's post-show setup.
pub(crate) fn tray_poll(app: &mut App) -> Task<Message> {
    if app.tray.is_some() {
        let commands = app
            .tray
            .as_ref()
            .map(|tray| tray.poll())
            .unwrap_or_default();
        let mut task = Task::none();
        for command in commands {
            let step = app.handle_tray_command(command);
            task = task.chain(step);
        }
        return task;
    }
    if app.window_id.is_some() && app.tray_retry_attempts < TRAY_RETRY_MAX_ATTEMPTS {
        app.tray_polls_since_attempt += 1;
        if app.tray_polls_since_attempt >= TRAY_RETRY_POLLS {
            app.tray_polls_since_attempt = 0;
            app.tray_retry_attempts += 1;
            tracing::debug!(
                "retrying tray creation (attempt {}/{})",
                app.tray_retry_attempts,
                TRAY_RETRY_MAX_ATTEMPTS
            );
            try_create_tray(app);
            if app.tray.is_some() {
                tracing::debug!("tray creation retry succeeded");
            } else if app.tray_retry_attempts >= TRAY_RETRY_MAX_ATTEMPTS {
                // 100 attempts × 15 polls × 200 ms = Python's 300 s
                // budget (`_RETRY_TIMEOUT_MS`): warn once on give-up,
                // like `tray_icon.py` ("giving up").
                tracing::warn!("system tray unavailable after 300s of retries — giving up");
            }
        }
    }
    Task::none()
}

// ── Close flow (geometry save, then hide/quit) ─────────────────────

/// Begin a close: fetch the window position first so the geometry
/// save (Python's closeEvent writes it before the hide/quit decision
/// lands) captures where the window actually is; the action itself
/// runs in [`position_fetched`]. A second close request while one is
/// pending is ignored.
fn begin_close(app: &mut App, action: PendingClose) -> Task<Message> {
    if app.pending_close.is_some() {
        tracing::debug!("close requested while another close is pending; ignoring");
        // A tray Quit landing while a hide is pending wins: the
        // position fetch already in flight will run the quit when
        // it lands. Any other repeated close is ignored.
        if action == PendingClose::Quit {
            app.pending_close = Some(action);
        }
        return Task::none();
    }
    app.pending_close = Some(action);
    let id = match action {
        PendingClose::Hide(id) => id,
        PendingClose::Quit => match app.window_id {
            Some(id) => id,
            None => {
                // No window to measure (or to hide): quit directly.
                app.pending_close = None;
                return app.request_quit();
            }
        },
    };
    window::position(id).map(Message::WindowPositionFetched)
}

/// The X button (with `exit_on_close_request` off, iced reports the
/// request and the app decides): hide to tray when the settings say
/// so and a tray exists, quit otherwise — the geometry save rides on
/// the position fetch either way, like Python's closeEvent.
pub(crate) fn close_requested(app: &mut App, id: window::Id) -> Task<Message> {
    app.window_id = Some(id);
    let hide = crate::state::close_hides_to_tray(
        app.settings.get_bool(keys::CLOSE_TO_TRAY, true),
        app.tray.is_some(),
        app.quit_requested,
    );
    begin_close(
        app,
        if hide {
            PendingClose::Hide(id)
        } else {
            PendingClose::Quit
        },
    )
}

/// Tray-menu Quit: always a real quit regardless of close-to-tray
/// (Python's `force_quit` + `app.quit()`), still saving geometry via
/// the same position fetch its closeEvent performs.
pub(crate) fn tray_quit(app: &mut App) -> Task<Message> {
    begin_close(app, PendingClose::Quit)
}

/// Tray-menu Hide: route through the same pending-close position
/// fetch as a window close (hide intent), so the geometry saved is
/// the position at hide time — Python's closeEvent fires on hide
/// paths too, but a pure tray hide would otherwise strand the last
/// position. Without a window there is nothing to hide or measure.
pub(crate) fn tray_hide(app: &mut App) -> Task<Message> {
    match app.window_id {
        Some(id) => begin_close(app, PendingClose::Hide(id)),
        None => {
            tracing::debug!("tray Hide ignored: no window yet");
            Task::none()
        }
    }
}

/// The position fetch landed: save geometry, then run the pending
/// close action.
pub(crate) fn position_fetched(app: &mut App, position: Option<Point>) -> Task<Message> {
    save_geometry(app, position);
    match app.pending_close.take() {
        Some(PendingClose::Hide(id)) => app.hide_window(id),
        Some(PendingClose::Quit) => app.request_quit(),
        None => Task::none(),
    }
}

// ── Startup jobs ────────────────────────────────────────────────────

/// `WindowOpened`: record the id, try the tray once, maximize the
/// window (always launch fullscreen-sized: the saved geometry is
/// still recorded on close, but restoring its size here would
/// un-maximize the window, so it is deliberately not applied), and
/// kick the once-only startup jobs (plus the Steam-dependent subset
/// when the path is already known).
pub(crate) fn window_opened(app: &mut App, id: window::Id) -> Task<Message> {
    app.window_id = Some(id);
    if app.tray.is_none() {
        try_create_tray(app);
    }
    // Batch, never chain: the job groups must run concurrently (a
    // slow metadata cache load must not serialize the LumaCore check
    // behind it — observed in the GUI smoke). The window starts
    // hidden (see `window_settings`) so its creation flash — a
    // 16x16 placeholder rect while the GPU renderer initializes —
    // is never seen; the activation poll shows it once maximized
    // and past renderer init (see the `ActivationPoll` arm).
    app.window_opened_at = Some(Instant::now());
    app.window_visible = false;
    let tasks = vec![
        background_jobs(app),
        steam_ready_jobs(app),
        window::maximize::<Message>(id, true),
    ];
    Task::batch(tasks)
}

/// The path-independent jobs, spawned once: search warmup, the key
/// probe (3 s), the self-update check (when enabled), the bundled
/// metadata load (background; swapped in on completion), and the
/// pattern prewarm (8 s, blocking).
fn background_jobs(app: &mut App) -> Task<Message> {
    if app.startup_started {
        return Task::none();
    }
    app.startup_started = true;
    tracing::debug!("startup: spawning background jobs (warmup, probe, self-update, datasets)");
    let client = cover::shared_client();
    let warmup = {
        let client = client.clone();
        Task::perform(
            async move {
                tracing::debug!("startup: steam search warmup starting");
                steam_search::warmup(&client).await;
                tracing::debug!("startup: steam search warmup done");
            },
            |()| Message::BackgroundTaskDone,
        )
    };
    let probe = Task::perform(
        async move {
            tokio::time::sleep(PROBE_DELAY).await;
            tracing::debug!("startup: provider key probe starting (delay elapsed)");
            probe_keys_once().await
        },
        Message::ProbeFinished,
    );
    let self_update = if app.settings.get_bool(keys::AUTO_UPDATE_CHECK, true) {
        Task::perform(fetch_update_notice(), Message::UpdateNoticeChecked)
    } else {
        tracing::debug!("startup: self-update check skipped (auto_update_check off)");
        Task::none()
    };
    let datasets = datasets_task();
    Task::batch([warmup, probe, self_update, datasets])
}

/// The Steam-dependent jobs, spawned once the path is known (at
/// `WindowOpened` in the normal boot, or when the first-run pick
/// lands): override migration, dirs/helper ensure, preserver backup
/// and start (filesystem work on a blocking thread; the preserver
/// starts from the completion handler after the backup), LumaCore
/// check, and the 8 s-delayed pattern prewarm (blocking so its
/// pattern fetches never stall the UI runtime).
pub(crate) fn steam_ready_jobs(app: &mut App) -> Task<Message> {
    if app.steam_startup_done {
        return Task::none();
    }
    let Some(root) = app.steam_path.clone() else {
        tracing::debug!("startup: Steam-dependent jobs deferred (no Steam path yet)");
        return Task::none();
    };
    app.steam_startup_done = true;
    tracing::debug!(
        "startup: scheduling Steam-dependent jobs (migrate, ensure dirs/helper, preserver, lc check, prewarm)"
    );

    let helper_disabled = app
        .settings
        .get_bool(keys::LET_UPDATE_HELPER_DISABLED, false);
    let manifest_preserve = app.settings.get_bool(keys::MANIFEST_PRESERVE, true);

    // Main_gui.py:417-421 migrates unconditionally with failures
    // swallowed (try/except pass), then the bridge's ensure creates the
    // dirs and installs the LetUpdate helper when missing — unless the
    // user removed it on purpose (`let_update_helper_disabled`, "do not
    // re-add at startup"). The gate applies to the install only, never
    // to the migration. Backfill staging before the preserver starts so
    // manifests already sitting in depotcache are restorable.
    let files_root = root.clone();
    let completion_root = root.clone();
    let filesystem = Task::perform(
        async move {
            if let Err(err) = tokio::task::spawn_blocking(move || {
                prepare_steam_startup(&files_root, helper_disabled);
            })
            .await
            {
                tracing::warn!("startup: Steam filesystem setup task failed: {err}");
            }
        },
        move |()| Message::SteamStartupBackgroundDone {
            root: completion_root,
            manifest_preserve,
        },
    );

    let prewarm = Task::perform(
        async move {
            tokio::time::sleep(PREWARM_DELAY).await;
            tracing::debug!("startup: LumaCore pattern prewarm starting (delay elapsed)");
            match tokio::task::spawn_blocking(move || prewarm_pattern_cache(&root)).await {
                Ok(outcome) => {
                    tracing::debug!(
                        "startup: pattern prewarm done (complete={}, wrote={}, absent={:?})",
                        outcome.complete,
                        outcome.wrote,
                        outcome.absent
                    );
                }
                Err(err) => {
                    tracing::warn!("startup: pattern prewarm task failed: {err}");
                }
            }
        },
        |()| Message::BackgroundTaskDone,
    );
    Task::batch([filesystem, lc_check_task(app, false), prewarm])
}

/// The blocking half of the Steam-dependent startup jobs: override
/// migration, Steam dirs + helper ensure, and the depotcache →
/// staging manifest backfill. Runs on a blocking thread so the UI
/// thread never touches the filesystem.
fn prepare_steam_startup(root: &std::path::Path, helper_disabled: bool) {
    if migrate_override_format(root) {
        tracing::info!("migrated old-format LetUpdate override at startup");
    } else {
        tracing::debug!("startup: LetUpdate override migration ran, nothing to migrate");
    }

    ensure_steam_dirs(root);
    let resolved = neomidra_core::update_pins::resolve_shared_depot_conflicts(root);
    if resolved > 0 {
        tracing::warn!(
            "startup: commented {resolved} conflicting shared-depot pin line(s) in uninstalled app Lua files"
        );
    }
    if helper_disabled {
        tracing::debug!("startup: LetUpdate helper ensure skipped (disabled by user)");
    } else if ensure_helper_installed(root) {
        tracing::debug!(
            "startup: LetUpdate helper installed at startup (auto-update locked by default)"
        );
    } else {
        tracing::debug!("startup: LetUpdate helper already present, ensure is a no-op");
    }

    let staging = preserver::staging_dir(&data_dir());
    preserver::backup_manifests(&[root.to_path_buf()], &staging);
}

/// Completion handler for the background Steam filesystem work: start
/// the manifest preserver now that staging backfill has finished (the
/// handle lives on `App`, dropped on quit).
pub(crate) fn steam_background_done(
    app: &mut App,
    root: std::path::PathBuf,
    manifest_preserve: bool,
) -> Task<Message> {
    if app.quit_requested {
        tracing::debug!("startup: preserver start skipped (quit requested)");
        return Task::none();
    }
    tracing::debug!("startup: starting manifest preserver (enabled={manifest_preserve})");
    let staging = preserver::staging_dir(&data_dir());
    app.preserver = preserver::start(vec![root], staging, manifest_preserve);
    Task::none()
}

/// Create `<steam>/config/stplug-in` and `<steam>/depotcache`
/// (the bridge ensure's first half). Each creation failure is
/// debug-logged and boot continues, like Python's debug-swallowed
/// OSError — attempted independently here, where Python's single
/// try block would skip the second mkdir after a first failure.
fn ensure_steam_dirs(root: &std::path::Path) {
    tracing::debug!("startup: ensuring Steam dirs under {}", root.display());
    for dir in [
        root.join("config").join("stplug-in"),
        root.join("depotcache"),
    ] {
        match std::fs::create_dir_all(&dir) {
            Ok(()) => {}
            Err(err) => {
                tracing::debug!(
                    "startup: could not create Steam dir {}: {err}",
                    dir.display()
                );
            }
        }
    }
}

/// A fresh-settings LumaCore check. The resolved Steam path is
/// written into the fresh instance because `check_update_forced`
/// reads it from settings (the registry-discovered path is never
/// persisted by `steam_path::find` itself).
pub(crate) fn lc_check_task(app: &App, force: bool) -> Task<Message> {
    let steam_root = app.steam_path.clone();
    Task::perform(
        async move {
            tracing::debug!("lumacore check starting (force={force})");
            let mut settings = Settings::load(&data_dir());
            if let Some(root) = &steam_root {
                settings.set_string(keys::STEAM_PATH, &root.to_string_lossy());
            } else {
                tracing::debug!("lumacore check: no Steam path known; installed reads as absent");
            }
            let status = check_update_forced(&mut settings, force).await;
            tracing::debug!(
                "lumacore check done: installed={:?} latest={:?} update_available={} source={}",
                status.installed,
                status.latest,
                status.update_available,
                status.source.as_str()
            );
            status
        },
        Message::LcStatusChecked,
    )
}

/// The 3 s-delayed startup key probe (`_check_provider_keys_startup`):
/// a fresh settings instance inside the task, since `probe_keys`
/// writes the `*_key_dead` flags on the instance it is given.
async fn probe_keys_once() -> Vec<neomidra_providers::probe::ProbeOutcome> {
    tracing::debug!("startup probe: loading fresh settings and probing configured keys");
    let mut settings = Settings::load(&data_dir());
    let http = cover::shared_client();
    let hubcap = HubcapClient { http: &http };
    let ryuu = RyuuClient { http: &http };
    let outcomes = probe_keys(&mut settings, &hubcap, &ryuu).await;
    // Per-verdict detail is logged inside `probe_keys`; this summary
    // keeps the startup flow traceable end to end.
    tracing::debug!(
        "startup probe done: {} definite verdict(s), {} dead",
        outcomes.len(),
        outcomes.iter().filter(|o| o.dead).count()
    );
    outcomes
}

/// Load the writable-cache metadata overlays on a blocking thread
/// and hand them back for `App::metadata` to swap in. Spawned once
/// at startup; with no cache files present (fresh installs) it
/// resolves immediately — the app already boots with the packed
/// embedded metadata answering lookups. A load failure yields
/// `None` and the current metadata stands.
fn datasets_task() -> Task<Message> {
    let dir = data_dir();
    if !datasets::Metadata::cache_present(&dir) {
        tracing::debug!(
            "startup: no store_metadata cache; packed embedded metadata already in use"
        );
        return Task::perform(async {}, |()| Message::DatasetsRefreshed(None));
    }
    Task::perform(
        async move {
            tracing::debug!("startup: loading store-metadata cache overlays in background");
            match tokio::task::spawn_blocking(move || datasets::Metadata::load(&dir)).await {
                Ok(metadata) => Some(MetadataSwap(std::sync::Arc::new(metadata))),
                Err(err) => {
                    tracing::warn!(
                        "startup: store-metadata cache load failed ({err}); keeping current metadata"
                    );
                    None
                }
            }
        },
        Message::DatasetsRefreshed,
    )
}

/// Whether the self-update check applies to this build version.
/// Debug builds skip unconditionally (a dev launch must never
/// false-alarm about a "newer" release), and release builds carry
/// the placeholder version `0.0.0` (unstamped `cargo` workspace
/// version) skip too: every real release tag is "newer" than that,
/// so the check would false-alarm on every unstamped launch.
/// `debug_build` is a parameter (the call site passes
/// `cfg!(debug_assertions)`) so the pure helper stays testable.
fn self_update_applies(version: &str, debug_build: bool) -> bool {
    !debug_build && version != "0.0.0"
}

/// Fetch the latest Rust-port release and, when its tag is newer,
/// hand back the notice payload. Every failure is a logged `None`
/// (Python's `_self_update_check_thread` logs and returns): network
/// and payload problems are internal fallbacks (debug), never fatal.
/// Dev builds (see [`self_update_applies`]) skip before any network.
async fn fetch_update_notice() -> Option<UpdateNotice> {
    let version = env!("CARGO_PKG_VERSION");
    if !self_update_applies(version, cfg!(debug_assertions)) {
        tracing::debug!("startup: self-update check skipped (dev build version {version})");
        return None;
    }
    tracing::debug!("startup: self-update check starting ({SELF_UPDATE_URL})");
    let http = cover::shared_client();
    let response = match http
        .get(SELF_UPDATE_URL)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "NeoMidra-Updater")
        .timeout(SELF_UPDATE_TIMEOUT)
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("startup: self-update request failed: {err}");
            return None;
        }
    };
    let response = match response.error_for_status() {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("startup: self-update response not successful: {err}");
            return None;
        }
    };
    let payload: serde_json::Value = match response.json().await {
        Ok(payload) => payload,
        Err(err) => {
            tracing::debug!("startup: self-update payload not JSON: {err}");
            return None;
        }
    };
    let Some(tag) = payload.get("tag_name").and_then(|v| v.as_str()) else {
        tracing::debug!("startup: self-update payload has no tag_name");
        return None;
    };
    if tag.is_empty() || !is_newer_tag(tag, version) {
        tracing::debug!(
            "startup: self-update check done, no newer release (tag={tag:?}, ours={version})"
        );
        return None;
    }
    let url = safe_update_url(payload.get("html_url").and_then(|v| v.as_str()));
    tracing::debug!("startup: self-update found newer release {tag}");
    Some(UpdateNotice {
        tag: tag.to_string(),
        url,
    })
}

/// The notice link: only `https://github.com/drappula/NeoMidra-rs/...`
/// targets are accepted from the remote payload; anything absent,
/// foreign, or containing whitespace/control characters falls back to
/// the releases page instead of passing arbitrary URLs to the opener.
fn safe_update_url(candidate: Option<&str>) -> String {
    candidate
        .filter(|url| {
            url.strip_prefix(UPDATE_URL_PREFIX).is_some_and(|rest| {
                !rest.is_empty()
                    && !rest
                        .chars()
                        .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
            })
        })
        .unwrap_or(RELEASES_URL)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use neomidra_core::settings::Settings;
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

    fn steam_app(steam_root: PathBuf, helper_disabled: bool) -> App {
        let data_dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(data_dir.path());
        if helper_disabled {
            settings.set_bool(keys::LET_UPDATE_HELPER_DISABLED, true);
        }
        // As in the home tests: leak the settings tempdir (Settings
        // holds only its path; each test dir is unique).
        std::mem::forget(data_dir);
        App::with_settings_for_test(settings, Some(steam_root))
    }

    fn override_file(root: &Path) -> PathBuf {
        root.join("config")
            .join("stplug-in")
            .join("00_LetUpdate_override.lua")
    }

    /// Drive the background half of `steam_ready_jobs` the way the
    /// real blocking task + completion message do: run the filesystem
    /// work off-thread, then deliver the completion message so the
    /// preserver starts in the handler.
    fn drive_steam_startup(app: &mut App, root: &Path, helper_disabled: bool) {
        prepare_steam_startup(root, helper_disabled);
        let manifest_preserve = app.settings.get_bool(keys::MANIFEST_PRESERVE, true);
        let _task = app.update(Message::SteamStartupBackgroundDone {
            root: root.to_path_buf(),
            manifest_preserve,
        });
    }

    #[test]
    fn geometry_round_trip_and_foreign_values() {
        let (pos, size) = parse_geometry("120,80,1020,780").unwrap();
        assert_eq!(pos, Some(Point::new(120.0, 80.0)));
        assert_eq!(size, Size::new(1020.0, 780.0));
        assert_eq!(
            format_geometry(Some(Point::new(120.4, 79.6)), Size::new(1020.0, 780.0)),
            "120,80,1020,780"
        );

        let (pos, size) = parse_geometry(",,800,600").unwrap();
        assert_eq!(pos, None);
        assert_eq!(size, Size::new(800.0, 600.0));
        assert_eq!(format_geometry(None, Size::new(800.0, 600.0)), ",,800,600");

        // A Python-era Qt geometry hex string does not parse: the
        // window defaults stand, like Python's resize fallback.
        assert!(parse_geometry("01000000ff000000000000000000000400").is_none());
        assert!(parse_geometry("").is_none());
        assert!(parse_geometry("1,2,0,600").is_none());
        assert!(parse_geometry("1,2,800").is_none());
        assert!(parse_geometry("1,2,800,600,9").is_none());
        assert!(parse_geometry("x,2,800,600").is_none());
    }

    #[test]
    fn dev_build_version_skips_self_update() {
        // The guard `fetch_update_notice` applies before any network:
        // debug builds never check, and the unstamped dev-build
        // placeholder `0.0.0` never checks in release either.
        assert!(!self_update_applies("0.0.0", false));
        assert!(!self_update_applies("0.0.0", true));
        assert!(!self_update_applies("0.1.0", true));
        assert!(!self_update_applies("1.2.3", true));
        assert!(self_update_applies("0.1.0", false));
        assert!(self_update_applies("1.2.3", false));
    }

    #[test]
    fn parse_version_saturates_huge_components() {
        let huge = "99999999999999999999999999999";
        // Saturates instead of truncating the version at the huge part.
        assert!(is_newer_tag(&format!("{huge}.1"), "0.1.0"));
        // Parsing continues after a saturated part (Python big-int
        // semantics): the second component still decides.
        assert!(is_newer_tag(&format!("{huge}.5"), &format!("{huge}.4")));
        assert!(!is_newer_tag(&format!("{huge}.4"), &format!("{huge}.5")));
        // A genuinely non-numeric part still ends the version.
        assert!(!is_newer_tag("999999999999999999999beta", "0.1.0"));
    }

    #[test]
    fn steam_startup_creates_dirs_and_installs_missing_helper() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        std::fs::create_dir_all(&root).unwrap();
        let mut app = steam_app(root.clone(), false);

        let _task = steam_ready_jobs(&mut app);
        // The filesystem work is deferred to the blocking task; the
        // UI thread only schedules it, so nothing exists yet.
        assert!(!root.join("config/stplug-in").exists());
        assert!(app.preserver.is_none());
        drive_steam_startup(&mut app, &root, false);

        assert!(root.join("config/stplug-in").is_dir());
        assert!(root.join("depotcache").is_dir());
        let body = std::fs::read_to_string(override_file(&root)).unwrap();
        assert!(body.contains("STEAMIDRA_EXCLUDED_DEPOTS: []"), "{body}");
        assert!(body.contains("skipmanifestpin"));
        assert!(body.contains("local auto_update_depots = {"));
        assert!(
            app.preserver.is_some(),
            "preserver starts in the completion handler after backup"
        );
    }

    #[test]
    fn steam_startup_helper_disabled_never_reinstalls() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        std::fs::create_dir_all(&root).unwrap();
        let mut app = steam_app(root.clone(), true);

        let _task = steam_ready_jobs(&mut app);
        drive_steam_startup(&mut app, &root, true);

        // Dirs are still created; the helper install is opted out.
        assert!(root.join("config/stplug-in").is_dir());
        assert!(root.join("depotcache").is_dir());
        assert!(!override_file(&root).exists());
    }

    #[test]
    fn steam_startup_leaves_existing_helper_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        let target = override_file(&root);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "-- sentinel helper\n").unwrap();
        let mut app = steam_app(root.clone(), false);

        let _task = steam_ready_jobs(&mut app);
        drive_steam_startup(&mut app, &root, false);

        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "-- sentinel helper\n"
        );
    }

    #[test]
    fn steam_startup_waits_for_path_then_runs_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        std::fs::create_dir_all(&root).unwrap();
        let mut app = steam_app(root.clone(), false);
        app.steam_path = None;

        let _task = steam_ready_jobs(&mut app);
        assert!(!app.steam_startup_done, "no path yet: jobs stay deferred");

        app.steam_path = Some(root.clone());
        let _task = steam_ready_jobs(&mut app);
        assert!(app.steam_startup_done);

        // A second call is a no-op (guard remains armed).
        let _task = steam_ready_jobs(&mut app);
        assert!(app.steam_startup_done);
    }

    #[test]
    fn self_update_links_only_to_this_repo() {
        let good = "https://github.com/drappula/NeoMidra-rs/releases/tag/v1.2.3";
        assert_eq!(safe_update_url(Some(good)), good);
        assert_eq!(safe_update_url(None), RELEASES_URL);
        for bad in [
            "http://github.com/drappula/NeoMidra-rs/releases/tag/v1",
            "https://github.com/drappula/NeoMidra-rs-evil/releases/tag/v1",
            "https://github.com/other/NeoMidra-rs/releases/tag/v1",
            "https://evil.example/https://github.com/drappula/NeoMidra-rs/",
            "https://github.com/drappula/NeoMidra-rs/",
            "https://github.com/drappula/NeoMidra-rs/releases tag",
            "https://github.com/drappula/NeoMidra-rs/releases\n",
        ] {
            assert_eq!(safe_update_url(Some(bad)), RELEASES_URL, "{bad:?}");
        }
    }

    #[test]
    fn datasets_refreshed_swaps_metadata_and_none_keeps_it() {
        let mut app = steam_app(PathBuf::from("C:\\steam"), false);
        let fresh = std::sync::Arc::new(datasets::Metadata::default());
        let fresh_clone = fresh.clone();

        let _task = app.update(Message::DatasetsRefreshed(Some(MetadataSwap(fresh))));
        assert!(
            std::sync::Arc::ptr_eq(&app.metadata, &fresh_clone),
            "refreshed metadata replaces the booted Arc"
        );

        let _task = app.update(Message::DatasetsRefreshed(None));
        assert!(
            std::sync::Arc::ptr_eq(&app.metadata, &fresh_clone),
            "a failed reload (None) keeps the current metadata"
        );
    }
}
