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

//! Community fixes engine: the `game-fixes` index, the Fixes list, and
//! the staged apply flow (ACF completeness gate -> manifests refresh ->
//! archive acquisition -> zip extraction over the game folder).
//!
//! Transliterates `sff/gui/bridges/fixes_bridge.py`.
//!
//! Deliberate deviation — manifest parity is DEFERRED to a follow-up
//! task after the providers manifest subsystem lands: Python downloads
//! the bundles, inspects each `.manifest` (`sff.manifest.identity`),
//! compares gids with the ACF `InstalledDepots`, publishes validated
//! manifests, writes `setManifestid` pins into the Lua
//! (`write_manifest_pins_to_lua` via `_apply_pins`), clears ACF error
//! state, and waits for Steam to report the fix gids installed. Those
//! helpers are not ported yet, so the Rust manifests stage downloads
//! the bundles, publishes their `.manifest` zip members by file name
//! into the primary depotcache and `<data_dir>/manifests`, then
//! re-verifies ACF readiness (the regression guard). The update lock
//! still follows Python's `_lock_manifests` placement — after
//! manifests handling, only when manifests were processed — minus
//! its deferred pin-writing half.
//! * Index cache: no in-memory cache / background refresh (the ctx
//!   carries none); the disk cache (`fixes_index.json`, 10-minute TTL)
//!   is honored synchronously and a stale copy is served only when the
//!   refetch fails.
//! * Zip-only extraction (port-wide v1 decision); `.rar`/`.7z`
//!   archives produce the unsupported-format error.
//! * Reasons come from `library::status_for` (`storage::acf`), so a
//!   downloading game reports [`Reason::Busy`], never
//!   [`Reason::Downloading`] — matching Python's `_readiness`.

use crate::library::Reason;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::io::{Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

pub const INDEX_URL: &str =
    "https://raw.githubusercontent.com/waylayers/game-fixes/refs/heads/main/fixes.json";

/// `_INDEX_TTL_S` in `fixes_bridge.py`.
const INDEX_TTL_SECS: f64 = 600.0;
/// `_MAX_DOWNLOAD_BYTES` in `fixes_bridge.py` (256 MiB).
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// `_UA` in `fixes_bridge.py`: catbox drops connections from library
/// default agents, so downloads identify themselves as a browser.
const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";
/// `_PARTIAL_SUFFIXES` in `fixes_bridge.py`.
const PARTIAL_SUFFIXES: [&str; 5] = [".crdownload", ".part", ".tmp", ".download", ".opdownload"];
/// `_ARCHIVE_MAGIC` in `fixes_bridge.py`.
const ARCHIVE_MAGICS: [(&[u8], &str); 3] = [
    (b"PK\x03\x04" as &[u8], ".zip"),
    (b"Rar!" as &[u8], ".rar"),
    (b"7z\xbc\xaf" as &[u8], ".7z"),
];

#[derive(Clone, Debug, PartialEq)]
pub enum FixStage {
    Start,
    Manifests,
    DownloadRequired { reason: Reason },
    WaitingDownload { pct: f32 },
    ManualDownload { url: String, name: String },
    WaitingFile,
    Downloading { bytes_done: u64, bytes_total: u64 },
    Extracting,
    Done,
    Error { message: String },
    Cancelled,
}

#[derive(Debug)]
pub struct FixesCtx {
    pub steam_paths: Vec<PathBuf>,
    pub data_dir: PathBuf,
    pub poll_interval: Duration,
    pub wait_timeout: Duration,
}

impl FixesCtx {
    pub fn new(steam_paths: Vec<PathBuf>, data_dir: PathBuf) -> Self {
        Self {
            steam_paths,
            data_dir,
            poll_interval: Duration::from_secs(3),
            wait_timeout: Duration::from_secs(6 * 3600),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FixGameRow {
    pub app_id: String,
    pub name: String,
    pub ready: bool,
    pub reason: Reason,
    pub has_fix: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixError {
    NoFixAvailable,
    Cancelled,
    Timeout,
    ObtainFailed,
    GameDirNotFound,
    UnsupportedArchive(String),
    Failed(String),
}

impl std::fmt::Display for FixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoFixAvailable => write!(f, "No fix is available for this game"),
            Self::Cancelled => write!(f, "Cancelled"),
            Self::Timeout => write!(f, "Steam never finished the download"),
            Self::ObtainFailed => write!(f, "Could not obtain the fix file"),
            Self::GameDirNotFound => write!(f, "The game folder could not be found"),
            Self::UnsupportedArchive(suffix) => {
                write!(f, "Unsupported archive type: {suffix}")
            }
            Self::Failed(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for FixError {}

// ── Stage emission helpers ───────────────────────────────────────

async fn emit(events: &tokio::sync::mpsc::Sender<FixStage>, stage: FixStage) {
    // A dropped receiver means the panel is gone; Python's emit logs
    // and continues, and so does this.
    let _ = events.send(stage).await;
}

/// Emit the terminal `Error` stage and return the matching error.
async fn fail(
    events: &tokio::sync::mpsc::Sender<FixStage>,
    message: String,
    err: FixError,
) -> FixError {
    emit(events, FixStage::Error { message }).await;
    err
}

/// Emit the terminal `Cancelled` stage and return its error.
async fn cancelled(events: &tokio::sync::mpsc::Sender<FixStage>) -> FixError {
    emit(events, FixStage::Cancelled).await;
    FixError::Cancelled
}

// ── ACF status ───────────────────────────────────────────────────

/// `(ready, reason, bytes_done, bytes_total)` for `app_id`, mirroring
/// Python's `_readiness` byte counts alongside `status_for`.
fn acf_status(steam_paths: &[PathBuf], app_id: &str) -> (bool, Reason, u64, u64) {
    let acf = crate::storage::acf::find_acf(steam_paths, app_id);
    let (ready, reason) = crate::storage::acf::readiness(acf.as_ref());
    match acf {
        Some(acf) => (ready, reason, acf.bytes_downloaded, acf.bytes_total),
        None => (ready, reason, 0, 0),
    }
}

/// Python `_percent` as a float percentage clamped to `0..=100`.
fn percent(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done as f32 * 100.0 / total as f32).clamp(0.0, 100.0)
}

// ── Fixes index ──────────────────────────────────────────────────

fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn index_disk_path(data_dir: &Path) -> PathBuf {
    data_dir.join("fixes_index.json")
}

/// Python `_load_disk_index`: `(fetched_at, entries)` or `None`.
fn load_disk_index(data_dir: &Path) -> Option<(f64, HashMap<String, Value>)> {
    let text = fs::read_to_string(index_disk_path(data_dir)).ok()?;
    let parsed: Value = serde_json::from_str(&text).ok()?;
    let fetched_at = parsed
        .get("fetched_at")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let entries = parsed.get("entries")?.as_object()?;
    let clean = entries
        .iter()
        .filter(|(_, value)| value.is_object())
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    Some((fetched_at, clean))
}

/// Python `_save_disk_index`: atomic tmp-write + rename, failures only
/// logged (debug).
fn save_disk_index(data_dir: &Path, entries: &HashMap<String, Value>) {
    let result = (|| -> std::io::Result<()> {
        fs::create_dir_all(data_dir)?;
        let payload = serde_json::json!({
            "fetched_at": now_unix_secs(),
            "entries": entries,
        });
        let tmp = index_disk_path(data_dir).with_extension("json.tmp");
        fs::write(&tmp, payload.to_string())?;
        fs::rename(&tmp, index_disk_path(data_dir))
    })();
    if let Err(err) = result {
        tracing::debug!("fixes: could not save disk index cache: {err}");
    }
}

/// Python `_fetch_fixes_index`: the parsed object with non-object
/// values dropped; a non-object document yields an empty map; any
/// transport/parse failure yields `None`.
async fn fetch_index() -> Option<HashMap<String, Value>> {
    let client = reqwest::Client::builder()
        .user_agent(BROWSER_UA)
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?;
    let response = client.get(INDEX_URL).send().await.ok()?;
    let parsed: Value = response.error_for_status().ok()?.json().await.ok()?;
    match parsed {
        Value::Object(map) => Some(
            map.into_iter()
                .filter(|(_, value)| value.is_object())
                .collect(),
        ),
        _ => Some(HashMap::new()),
    }
}

/// The fixes index entries (raw per-app objects). A fresh disk cache
/// wins; otherwise refetch, falling back to the stale disk copy when
/// the fetch fails (Python's stale-while-revalidate, minus the
/// background refresh thread).
async fn load_index(ctx: &FixesCtx) -> HashMap<String, Value> {
    let disk = load_disk_index(&ctx.data_dir);
    if let Some((fetched_at, entries)) = &disk {
        if now_unix_secs() - fetched_at < INDEX_TTL_SECS {
            return entries.clone();
        }
    }
    match fetch_index().await {
        Some(fresh) => {
            save_disk_index(&ctx.data_dir, &fresh);
            fresh
        }
        None => disk.map(|(_, entries)| entries).unwrap_or_default(),
    }
}

/// One parsed index entry: display name plus the `fix` and
/// `manifests` URL lists (Python `_fix_entry_urls`).
struct IndexEntry {
    name: String,
    fix: Vec<String>,
    manifests: Vec<String>,
}

fn entry_urls(entry: &Value, key: &str) -> Vec<String> {
    match entry.get(key) {
        Some(Value::String(raw)) => {
            if raw.starts_with("http") {
                vec![raw.clone()]
            } else {
                Vec::new()
            }
        }
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .filter(|url| url.starts_with("http"))
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_entry(raw: &Value) -> IndexEntry {
    let manifests = entry_urls(raw, "manifests");
    let manifests = if manifests.is_empty() {
        entry_urls(raw, "manifest")
    } else {
        manifests
    };
    IndexEntry {
        name: raw
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        fix: entry_urls(raw, "fix"),
        manifests,
    }
}

// ── Waiting on Steam ─────────────────────────────────────────────

/// Poll the ACF until the game reports ready, emitting
/// `WaitingDownload` per poll (Python `_wait_ready`). Terminal emits
/// (`Cancelled` / `Error`) happen here; the caller just propagates
/// the error.
async fn wait_ready(
    ctx: &FixesCtx,
    app_id: &str,
    cancel: &CancellationToken,
    events: &tokio::sync::mpsc::Sender<FixStage>,
    timeout_message: &str,
) -> Result<(), FixError> {
    let deadline = Instant::now() + ctx.wait_timeout;
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled(events).await);
        }
        let (ready, _reason, done, total) = acf_status(&ctx.steam_paths, app_id);
        if ready {
            return Ok(());
        }
        if Instant::now() >= deadline {
            tracing::info!("fixes: gave up waiting on {app_id}");
            return Err(fail(
                events,
                timeout_message.to_string(),
                FixError::Timeout,
            )
            .await);
        }
        emit(
            events,
            FixStage::WaitingDownload {
                pct: percent(done, total),
            },
        )
        .await;
        tokio::select! {
            _ = cancel.cancelled() => return Err(cancelled(events).await),
            _ = tokio::time::sleep(ctx.poll_interval) => {}
        }
    }
}

// ── HTTP downloads ───────────────────────────────────────────────

/// Stream a URL into memory (Python `_get_bytes`): `None` when
/// cancelled, over the 256 MiB cap, or unreachable. When `events` is
/// given, each chunk emits `Downloading` (the fix-archive path);
/// the manifests fetch passes `None`.
async fn download_bytes(
    url: &str,
    cancel: &CancellationToken,
    events: Option<&tokio::sync::mpsc::Sender<FixStage>>,
) -> Option<Vec<u8>> {
    let client = reqwest::Client::builder()
        .user_agent(BROWSER_UA)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(120))
        .build()
        .ok()?;
    let mut response = match client.get(url).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("fixes: download failed for {url}: {err}");
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::debug!("fixes: download failed for {url}: {}", response.status());
        return None;
    }
    let total = response.content_length().unwrap_or(0);
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        match response.chunk().await {
            Ok(Some(chunk)) => {
                buffer.extend_from_slice(&chunk);
                if buffer.len() as u64 > MAX_DOWNLOAD_BYTES {
                    tracing::debug!("fixes: download for {url} exceeds the size cap");
                    return None;
                }
                if let Some(events) = events {
                    emit(
                        events,
                        FixStage::Downloading {
                            bytes_done: buffer.len() as u64,
                            bytes_total: total,
                        },
                    )
                    .await;
                }
            }
            Ok(None) => break,
            Err(err) => {
                tracing::debug!("fixes: download failed for {url}: {err}");
                return None;
            }
        }
    }
    if buffer.is_empty() {
        // Python `_download_to_temp`: `if not data: return None` — a
        // zero-byte body counts as a failed download, so the caller
        // tries the next link (or the manual path).
        tracing::debug!("fixes: download for {url} was empty");
        return None;
    }
    Some(buffer)
}

// ── Manifests refresh ────────────────────────────────────────────

/// Publish every `.manifest` member of a downloaded bundle (zip
/// members by file name) into each depotcache-shaped directory.
/// Non-zip bundles publish nothing.
fn publish_manifest_members(data: &[u8], dirs: &[PathBuf]) {
    let mut archive = match zip::ZipArchive::new(Cursor::new(data)) {
        Ok(archive) => archive,
        Err(_) => return,
    };
    for idx in 0..archive.len() {
        let mut entry = match archive.by_index(idx) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if entry.is_dir() || !entry.name().to_lowercase().ends_with(".manifest") {
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let Some(file_name) = rel.file_name().map(|n| n.to_os_string()) else {
            continue;
        };
        let mut bytes = Vec::new();
        if entry.read_to_end(&mut bytes).is_err() {
            continue;
        }
        for dir in dirs {
            let result = fs::create_dir_all(dir)
                .and_then(|()| fs::write(dir.join(&file_name), &bytes));
            if let Err(err) = result {
                tracing::debug!(
                    "fixes: could not publish manifest {}: {err}",
                    file_name.to_string_lossy()
                );
            }
        }
    }
}

// ── Manual download waiting ──────────────────────────────────────

fn downloads_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("HOME").filter(|value| !value.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Downloads")
}

/// Python `_find_downloaded`: exact file-name match (case-insensitive,
/// partial suffixes skipped), then stem match.
fn find_downloaded(name: &str, dir: &Path) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let wanted = name.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let not_partial = |path: &Path| {
        let ext = path
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        !PARTIAL_SUFFIXES.contains(&ext.as_str())
    };
    let entries: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && not_partial(path))
        .collect();
    for item in &entries {
        let found = item
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase());
        if found.as_deref() == Some(wanted.as_str()) {
            return Some(item.clone());
        }
    }
    let wanted_stem = Path::new(&wanted)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    if wanted_stem.is_empty() {
        return None;
    }
    entries
        .iter()
        .find(|item| {
            item.file_stem()
                .map(|stem| stem.to_string_lossy().to_lowercase())
                .as_deref()
                == Some(wanted_stem.as_str())
        })
        .cloned()
}

/// Wait for the browser-downloaded fix file (Python
/// `_wait_for_manual_file`): each poll checks the user-supplied path
/// first, then the Downloads folder. `None` only on cancellation;
/// like Python there is no timeout here.
async fn wait_manual_file(
    name: &str,
    cancel: &CancellationToken,
    supply: &mut tokio::sync::mpsc::Receiver<PathBuf>,
    events: &tokio::sync::mpsc::Sender<FixStage>,
    poll_interval: Duration,
) -> Option<PathBuf> {
    let downloads = downloads_dir();
    let mut supply_open = true;
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        if supply_open {
            match supply.try_recv() {
                Ok(path) => {
                    if path.is_file() {
                        tracing::info!("fixes: user supplied {}", path.display());
                        return Some(path);
                    }
                    // Python pops the supplied path and ignores it
                    // when it is not a file; keep waiting.
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {}
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    supply_open = false;
                }
            }
        }
        if let Some(found) = find_downloaded(name, &downloads) {
            tracing::info!("fixes: found browser download {}", found.display());
            return Some(found);
        }
        emit(events, FixStage::WaitingFile).await;
        if supply_open {
            tokio::select! {
                _ = cancel.cancelled() => return None,
                supplied = supply.recv() => match supplied {
                    Some(path) if path.is_file() => return Some(path),
                    Some(_) => {}
                    None => supply_open = false,
                },
                _ = tokio::time::sleep(poll_interval) => {}
            }
        } else {
            tokio::select! {
                _ = cancel.cancelled() => return None,
                _ = tokio::time::sleep(poll_interval) => {}
            }
        }
    }
}

// ── Extraction ───────────────────────────────────────────────────

/// Python `_guess_suffix`: archive magic first, then the name's
/// suffix (query stripped), defaulting to `.zip`.
fn guess_suffix(head: &[u8], name: &str) -> &'static str {
    for (magic, suffix) in ARCHIVE_MAGICS {
        if head.starts_with(magic) {
            return suffix;
        }
    }
    let clean = name.split('?').next().unwrap_or(name);
    let ext = Path::new(clean)
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy().to_lowercase()))
        .unwrap_or_default();
    match ext.as_str() {
        ".rar" => ".rar",
        ".7z" => ".7z",
        _ => ".zip",
    }
}

/// Mirror of Python's `safe_extract_zip` (via `enclosed_name`, which
/// refuses absolute/`..` members): write every member under `dest`.
fn extract_zip<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    dest: &Path,
) -> Result<(), String> {
    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|err| err.to_string())?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let target = dest.join(&rel);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(|err| err.to_string())?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let mut out = fs::File::create(&target).map_err(|err| err.to_string())?;
        std::io::copy(&mut entry, &mut out).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination).map_err(|err| err.to_string())?;
    for entry in fs::read_dir(source).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let target = destination.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            fs::copy(&path, &target).map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

/// Python `_merge_tree`: unwrap a single top-level folder, then copy
/// its contents over the destination. Returns the top-level item
/// count, as Python does.
fn merge_tree(source: &Path, destination: &Path) -> Result<usize, String> {
    let entries: Vec<PathBuf> = fs::read_dir(source)
        .map_err(|err| err.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .collect();
    let root = if entries.len() == 1 && entries[0].is_dir() {
        entries[0].clone()
    } else {
        source.to_path_buf()
    };
    let mut written = 0;
    for entry in fs::read_dir(&root).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let target = destination.join(entry.file_name());
        if path.is_dir() {
            copy_tree(&path, &target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            fs::copy(&path, &target).map_err(|err| err.to_string())?;
        }
        written += 1;
    }
    Ok(written)
}

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

fn make_staging_dir() -> std::io::Result<PathBuf> {
    // Exclusive creation, mirroring Python's `tempfile.mkdtemp`:
    // retry with a fresh suffix on collision instead of
    // `create_dir_all` over a predictable path another process could
    // have pre-created.
    for _ in 0..64 {
        let counter = STAGING_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "neomidra-fix-extract-{}-{nanos}-{counter}",
            std::process::id()
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not create a unique staging directory",
    ))
}

// ── Public API ───────────────────────────────────────────────────

/// Managed games that have a fix (Python `_fixes_list_games_data`):
/// the Task 6 library rows intersected with the index app ids,
/// ready first then by name.
pub async fn list_games(ctx: &FixesCtx) -> Vec<FixGameRow> {
    let index = load_index(ctx).await;
    let mut rows: Vec<FixGameRow> = crate::library::list_games(&ctx.steam_paths)
        .into_iter()
        .filter(|game| {
            !game.app_id.is_empty()
                && game.app_id.bytes().all(|b| b.is_ascii_digit())
                && index.contains_key(&game.app_id)
        })
        .map(|game| FixGameRow {
            app_id: game.app_id,
            name: game.name,
            ready: game.ready,
            reason: game.reason,
            has_fix: true,
        })
        .collect();
    rows.sort_by(|a, b| {
        b.ready
            .cmp(&a.ready)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    rows
}

/// Run the staged fix flow for `app_id` (Python `_run_fix_flow`),
/// emitting stages on `events` and returning the terminal outcome.
/// A user-supplied archive path arrives on `supply` during the
/// manual-download wait.
pub async fn apply_fix(
    ctx: &FixesCtx,
    app_id: &str,
    cancel: CancellationToken,
    mut supply: tokio::sync::mpsc::Receiver<PathBuf>,
    events: tokio::sync::mpsc::Sender<FixStage>,
) -> Result<(), FixError> {
    let app_id = app_id.trim();
    if app_id.is_empty() || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        // Python drops invalid ids silently at the bridge layer
        // (fixes_bridge.py:703-706); no stage is emitted.
        return Err(FixError::Failed("Invalid app id".to_string()));
    }
    let index = load_index(ctx).await;
    let Some(raw_entry) = index.get(app_id) else {
        return Err(fail(
            &events,
            "No fix is available for this game".to_string(),
            FixError::NoFixAvailable,
        )
        .await);
    };
    let entry = parse_entry(raw_entry);

    emit(&events, FixStage::Start).await;
    if cancel.is_cancelled() {
        return Err(cancelled(&events).await);
    }

    // ACF completeness gate: a fix only replaces files inside a fully
    // downloaded game.
    let (ready, reason, _done, _total) = acf_status(&ctx.steam_paths, app_id);
    if !ready {
        emit(&events, FixStage::DownloadRequired { reason }).await;
    }
    wait_ready(ctx, app_id, &cancel, &events, "Steam never finished the download").await?;
    if cancel.is_cancelled() {
        return Err(cancelled(&events).await);
    }

    // Manifests handling, only when the entry ships manifests
    // (Python: `if manifests:` at fixes_bridge.py:771). Fetch the
    // bundles and publish their manifests, re-verify the game is
    // still complete — a regression here aborts before anything
    // extracts — then lock this game's updates off so Steam cannot
    // drift the depots away from the fix afterwards (Python
    // `_lock_manifests`, fixes_bridge.py:801; its pin-writing half
    // `_apply_pins` is deferred with the manifest identity helpers).
    if !entry.manifests.is_empty() {
        emit(&events, FixStage::Manifests).await;
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Some(primary) = ctx.steam_paths.first() {
            dirs.push(primary.join("depotcache"));
        }
        dirs.push(ctx.data_dir.join("manifests"));
        let mut processed = false;
        for url in &entry.manifests {
            if cancel.is_cancelled() {
                return Err(cancelled(&events).await);
            }
            if let Some(data) = download_bytes(url, &cancel, None).await {
                processed = true;
                publish_manifest_members(&data, &dirs);
            }
            if cancel.is_cancelled() {
                return Err(cancelled(&events).await);
            }
        }
        if processed {
            wait_ready(
                ctx,
                app_id,
                &cancel,
                &events,
                "Steam never finished downloading the new manifests",
            )
            .await?;
            for root in &ctx.steam_paths {
                crate::update_pins::set_game_allow_update(root, app_id, false);
            }
        }
    }

    // Archive acquisition: catbox links download directly (Python's
    // direct/manual split); when none of those succeed, the first
    // remaining link is the manual browser download.
    enum Archive {
        Bytes(Vec<u8>, String),
        Path(PathBuf),
    }
    let direct: Vec<String> = entry
        .fix
        .iter()
        .filter(|url| url.contains("catbox.moe"))
        .cloned()
        .collect();
    let manual: Vec<String> = entry
        .fix
        .iter()
        .filter(|url| !direct.contains(*url))
        .cloned()
        .collect();
    let mut archive: Option<Archive> = None;
    for url in &direct {
        emit(
            &events,
            FixStage::Downloading {
                bytes_done: 0,
                bytes_total: 0,
            },
        )
        .await;
        if let Some(data) = download_bytes(url, &cancel, Some(&events)).await {
            archive = Some(Archive::Bytes(data, url.clone()));
            break;
        }
        if cancel.is_cancelled() {
            return Err(cancelled(&events).await);
        }
        tracing::debug!("fixes: fix download failed for {url}, trying the next link");
    }
    if archive.is_none() {
        if let Some(url) = manual.first() {
            emit(
                &events,
                FixStage::ManualDownload {
                    url: url.clone(),
                    name: entry.name.clone(),
                },
            )
            .await;
            match wait_manual_file(
                &entry.name,
                &cancel,
                &mut supply,
                &events,
                ctx.poll_interval,
            )
            .await
            {
                Some(path) => archive = Some(Archive::Path(path)),
                None => return Err(cancelled(&events).await),
            }
        }
    }
    if cancel.is_cancelled() {
        return Err(cancelled(&events).await);
    }
    let Some(archive) = archive else {
        return Err(fail(
            &events,
            "Could not obtain the fix file".to_string(),
            FixError::ObtainFailed,
        )
        .await);
    };

    let infos = crate::library::installed_games_for(&ctx.steam_paths, &[app_id.to_string()]);
    let game_dir = infos
        .get(app_id)
        .map(|info| info.path.clone())
        .filter(|path| path.is_dir());
    let Some(game_dir) = game_dir else {
        return Err(fail(
            &events,
            "The game folder could not be found".to_string(),
            FixError::GameDirNotFound,
        )
        .await);
    };
    if cancel.is_cancelled() {
        return Err(cancelled(&events).await);
    }
    emit(&events, FixStage::Extracting).await;

    let (head, suffix_name): (Vec<u8>, String) = match &archive {
        Archive::Bytes(data, url) => (data[..data.len().min(8)].to_vec(), url.clone()),
        Archive::Path(path) => {
            let read_head = (|| -> std::io::Result<Vec<u8>> {
                let mut file = fs::File::open(path)?;
                let mut head = vec![0u8; 8];
                let count = file.read(&mut head)?;
                head.truncate(count);
                Ok(head)
            })();
            match read_head {
                Ok(head) => {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    (head, name)
                }
                Err(err) => {
                    return Err(fail(
                        &events,
                        format!("Fix failed: {err}"),
                        FixError::Failed(err.to_string()),
                    )
                    .await);
                }
            }
        }
    };
    let suffix = guess_suffix(&head, &suffix_name);
    if suffix != ".zip" {
        let message = format!("Fix failed: Unsupported archive type: {suffix}");
        return Err(fail(
            &events,
            message,
            FixError::UnsupportedArchive(suffix.to_string()),
        )
        .await);
    }

    let staging = match make_staging_dir() {
        Ok(path) => path,
        Err(err) => {
            return Err(fail(
                &events,
                format!("Fix failed: {err}"),
                FixError::Failed(err.to_string()),
            )
            .await);
        }
    };
    let outcome = (|| -> Result<usize, String> {
        match &archive {
            Archive::Bytes(data, _) => {
                let mut zip =
                    zip::ZipArchive::new(Cursor::new(data)).map_err(|err| err.to_string())?;
                extract_zip(&mut zip, &staging)?;
            }
            Archive::Path(path) => {
                let file = fs::File::open(path).map_err(|err| err.to_string())?;
                let mut zip = zip::ZipArchive::new(file).map_err(|err| err.to_string())?;
                extract_zip(&mut zip, &staging)?;
            }
        }
        merge_tree(&staging, &game_dir)
    })();
    let _ = fs::remove_dir_all(&staging);
    match outcome {
        Ok(written) => {
            tracing::info!(
                "fixes: applied fix for {app_id} into {} ({written} entries)",
                game_dir.display()
            );
            emit(&events, FixStage::Done).await;
            Ok(())
        }
        Err(message) => {
            Err(fail(&events, format!("Fix failed: {message}"), FixError::Failed(message)).await)
        }
    }
}

pub fn steam_install_uri(app_id: &str) -> String {
    format!("steam://install/{app_id}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    const READY_FLAGS: u64 = 4;
    const DOWNLOADING_FLAGS: u64 = 4 | 1_048_576;

    fn test_ctx(steam: PathBuf, data: PathBuf) -> FixesCtx {
        let mut ctx = FixesCtx::new(vec![steam], data);
        ctx.poll_interval = Duration::from_millis(50);
        ctx.wait_timeout = Duration::from_secs(2);
        ctx
    }

    fn make_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let steam = dir.path().join("steam");
        fs::create_dir_all(steam.join("steamapps/common/Game400")).unwrap();
        fs::create_dir_all(steam.join("config/stplug-in")).unwrap();
        fs::create_dir_all(steam.join("depotcache")).unwrap();
        let data = dir.path().join("data");
        fs::create_dir_all(&data).unwrap();
        (dir, steam, data)
    }

    fn write_acf(root: &Path, flags: u64, downloaded: u64, total: u64) {
        let text = format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"400\"\n\t\"name\"\t\t\"Test Game\"\n\t\"installdir\"\t\t\"Game400\"\n\t\"StateFlags\"\t\t\"{flags}\"\n\t\"BytesDownloaded\"\t\t\"{downloaded}\"\n\t\"BytesToDownload\"\t\t\"{total}\"\n}}\n"
        );
        fs::write(
            root.join("steamapps").join("appmanifest_400.acf"),
            text,
        )
        .unwrap();
    }

    fn write_game_lua(root: &Path) {
        fs::write(
            root.join("config/stplug-in/400.lua"),
            "addappid(400)\n-- setManifestid(4001, \"111\")\n",
        )
        .unwrap();
    }

    fn seed_game_files(root: &Path) {
        let game = root.join("steamapps/common/Game400");
        fs::write(game.join("fix.txt"), "OLD").unwrap();
        fs::write(game.join("existing.txt"), "KEEP").unwrap();
    }

    fn seed_index(data: &Path, entries: serde_json::Value) {
        let fetched_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let payload = json!({"fetched_at": fetched_at, "entries": entries});
        fs::write(data.join("fixes_index.json"), payload.to_string()).unwrap();
    }

    fn zip_bytes(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default();
            for (name, data) in members {
                writer.start_file(*name, options).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    fn fix_zip() -> Vec<u8> {
        zip_bytes(&[("fix.txt", b"FIXED"), ("sub/nested.txt", b"NESTED")])
    }

    fn manifest_zip() -> Vec<u8> {
        zip_bytes(&[("4001_123.manifest", b"MANIFESTBYTES")])
    }

    /// Minimal loopback HTTP server for the auto-download paths: serves
    /// `fix_body` for every request unless the path contains "manifest",
    /// in which case it runs `on_manifest` first and serves
    /// `manifest_body`.
    struct TestServer {
        port: u16,
        stop: Arc<AtomicBool>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl TestServer {
        fn start(
            fix_body: Vec<u8>,
            manifest_body: Vec<u8>,
            on_manifest: Arc<dyn Fn() + Send + Sync>,
        ) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(AtomicBool::new(false));
            let thread_stop = Arc::clone(&stop);
            let join = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // Accepted sockets inherit the listener's
                            // non-blocking mode on Windows; reads below
                            // are blocking with a timeout.
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut request = Vec::new();
                            let mut chunk = [0u8; 4096];
                            loop {
                                match stream.read(&mut chunk) {
                                    Ok(0) => break,
                                    Ok(n) => {
                                        request.extend_from_slice(&chunk[..n]);
                                        if request
                                            .windows(4)
                                            .any(|w| w == b"\r\n\r\n")
                                        {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let request_text =
                                String::from_utf8_lossy(&request).into_owned();
                            let path = request_text
                                .split_whitespace()
                                .nth(1)
                                .unwrap_or("")
                                .to_string();
                            let body = if path.contains("empty") {
                                Vec::new()
                            } else if path.contains("manifest") {
                                on_manifest();
                                manifest_body.clone()
                            } else {
                                fix_body.clone()
                            };
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = stream.write_all(header.as_bytes());
                            let _ = stream.write_all(&body);
                            let _ = stream.flush();
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }
                }
            });
            Self {
                port,
                stop,
                join: Some(join),
            }
        }

        fn url(&self, suffix: &str) -> String {
            format!("http://127.0.0.1:{}/{suffix}", self.port)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    async fn collect(mut rx: tokio::sync::mpsc::Receiver<FixStage>) -> Vec<FixStage> {
        let mut stages = Vec::new();
        while let Some(stage) = rx.recv().await {
            stages.push(stage);
        }
        stages
    }

    fn stage_index(stages: &[FixStage], probe: &FixStage) -> Option<usize> {
        stages.iter().position(|stage| stage == probe)
    }

    fn lua_has_active_pin(steam: &Path) -> bool {
        let text =
            fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap_or_default();
        text.lines().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("setManifestid(4001")
        })
    }

    #[tokio::test]
    async fn apply_fix_happy_path_extracts_zip_over_game() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        let server = TestServer::start(fix_zip(), manifest_zip(), Arc::new(|| {}));
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": [server.url("catbox.moe/fix.zip")],
                    "manifests": [server.url("manifests.zip")],
                }
            }),
        );
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                CancellationToken::new(),
                supply_rx,
                events_tx,
            )
            .await
        });
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert!(result.is_ok(), "apply_fix failed: {result:?}");
        let start = stage_index(&stages, &FixStage::Start).expect("Start stage");
        let manifests =
            stage_index(&stages, &FixStage::Manifests).expect("Manifests stage");
        let downloading = stages
            .iter()
            .position(|stage| matches!(stage, FixStage::Downloading { .. }))
            .expect("Downloading stage");
        let extracting =
            stage_index(&stages, &FixStage::Extracting).expect("Extracting stage");
        let done = stage_index(&stages, &FixStage::Done).expect("Done stage");
        assert!(start < manifests);
        assert!(manifests < downloading);
        assert!(downloading < extracting);
        assert!(extracting < done);

        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"FIXED");
        assert_eq!(fs::read(game.join("sub/nested.txt")).unwrap(), b"NESTED");
        assert_eq!(fs::read(game.join("existing.txt")).unwrap(), b"KEEP");
        // update_pins lock applied: the commented pin is active again.
        assert!(lua_has_active_pin(&steam));
        // Manifest bundle member landed in depotcache.
        assert_eq!(
            fs::read(steam.join("depotcache/4001_123.manifest")).unwrap(),
            b"MANIFESTBYTES"
        );
    }

    #[tokio::test]
    async fn apply_fix_waits_for_download_then_proceeds() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, DOWNLOADING_FLAGS, 50, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        let server = TestServer::start(fix_zip(), manifest_zip(), Arc::new(|| {}));
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": [server.url("catbox.moe/fix.zip")],
                }
            }),
        );
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let flip_root = steam.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            write_acf(&flip_root, READY_FLAGS, 100, 100);
        });
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                CancellationToken::new(),
                supply_rx,
                events_tx,
            )
            .await
        });
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert!(result.is_ok(), "apply_fix failed: {result:?}");
        // Python's `_readiness` folds StateDownloading into the busy
        // mask, so the reason is Busy (never Downloading).
        assert!(
            stages.contains(&FixStage::DownloadRequired {
                reason: Reason::Busy
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages.contains(&FixStage::WaitingDownload { pct: 50.0 }),
            "stages: {stages:?}"
        );
        assert!(stages.contains(&FixStage::Done), "stages: {stages:?}");
        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"FIXED");
    }

    #[tokio::test]
    async fn apply_fix_aborts_when_acf_regresses() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        let flip_root = steam.clone();
        let on_manifest: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            write_acf(&flip_root, DOWNLOADING_FLAGS, 10, 100);
        });
        let server = TestServer::start(fix_zip(), manifest_zip(), on_manifest);
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": [server.url("catbox.moe/fix.zip")],
                    "manifests": [server.url("manifests.zip")],
                }
            }),
        );
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                CancellationToken::new(),
                supply_rx,
                events_tx,
            )
            .await
        });
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert_eq!(result, Err(FixError::Timeout));
        assert!(
            stages.contains(&FixStage::Error {
                message: "Steam never finished downloading the new manifests".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(!stages.contains(&FixStage::Extracting));
        assert!(!stages.contains(&FixStage::Done));
        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"OLD");
        assert!(!game.join("sub/nested.txt").exists());
    }

    #[tokio::test]
    async fn apply_fix_manual_file_path() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        seed_game_files(&steam);
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": ["https://example.invalid/fix.zip"],
                }
            }),
        );
        let supplied = data.join("supplied-fix.zip");
        fs::write(&supplied, fix_zip()).unwrap();
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                CancellationToken::new(),
                supply_rx,
                events_tx,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        supply_tx.send(supplied).await.unwrap();
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert!(result.is_ok(), "apply_fix failed: {result:?}");
        assert!(
            stages.contains(&FixStage::ManualDownload {
                url: "https://example.invalid/fix.zip".to_string(),
                name: "Test Game".to_string(),
            }),
            "stages: {stages:?}"
        );
        assert!(stages.contains(&FixStage::Done), "stages: {stages:?}");
        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"FIXED");
    }

    #[tokio::test]
    async fn apply_fix_cancel_stops_at_stage_boundary() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": ["https://example.invalid/fix.zip"],
                }
            }),
        );
        let ctx = test_ctx(steam.clone(), data);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (_supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(16);
        let result = apply_fix(&ctx, "400", cancel, supply_rx, events_tx).await;
        let mut stages = Vec::new();
        while let Ok(stage) = events_rx.try_recv() {
            stages.push(stage);
        }

        assert_eq!(result, Err(FixError::Cancelled));
        assert!(stages.contains(&FixStage::Cancelled), "stages: {stages:?}");
        assert!(!stages.contains(&FixStage::Done));
        assert!(!stages.contains(&FixStage::Extracting));
        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"OLD");
        // The pre-set cancel stops the flow before the update lock.
        assert!(!lua_has_active_pin(&steam));
    }

    #[tokio::test]
    async fn apply_fix_cancel_during_wait_leaves_no_lock() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, DOWNLOADING_FLAGS, 50, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        let lua_path = steam.join("config/stplug-in/400.lua");
        let lua_before = fs::read_to_string(&lua_path).unwrap();
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": ["https://example.invalid/fix.zip"],
                    "manifests": ["https://example.invalid/manifests.zip"],
                }
            }),
        );
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let cancel = CancellationToken::new();
        let spawned_cancel = cancel.clone();
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                spawned_cancel,
                supply_rx,
                events_tx,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert_eq!(result, Err(FixError::Cancelled));
        assert!(
            stages.contains(&FixStage::DownloadRequired {
                reason: Reason::Busy
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::WaitingDownload { .. })),
            "stages: {stages:?}"
        );
        assert!(!stages.contains(&FixStage::Manifests), "stages: {stages:?}");
        // Cancelled during the ACF wait: the flow never reaches the
        // manifests lock, so the Lua is untouched.
        assert_eq!(fs::read_to_string(&lua_path).unwrap(), lua_before);
        assert!(!lua_has_active_pin(&steam));
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"OLD"
        );
    }

    #[tokio::test]
    async fn apply_fix_without_manifests_never_locks() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": ["https://example.invalid/fix.zip"],
                }
            }),
        );
        let supplied = data.join("supplied-fix.zip");
        fs::write(&supplied, fix_zip()).unwrap();
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                CancellationToken::new(),
                supply_rx,
                events_tx,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        supply_tx.send(supplied).await.unwrap();
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert!(result.is_ok(), "apply_fix failed: {result:?}");
        assert!(stages.contains(&FixStage::Done), "stages: {stages:?}");
        // No manifest URLs: no Manifests stage, no regression wait,
        // and no lock (Python locks only inside `if manifests:`).
        assert!(!stages.contains(&FixStage::Manifests), "stages: {stages:?}");
        assert!(!lua_has_active_pin(&steam));
        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"FIXED");
    }

    #[tokio::test]
    async fn apply_fix_zero_byte_download_tries_next_link() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        seed_game_files(&steam);
        let server = TestServer::start(fix_zip(), manifest_zip(), Arc::new(|| {}));
        seed_index(
            &data,
            json!({
                "400": {
                    "name": "Test Game",
                    "fix": [
                        server.url("catbox.moe/empty.zip"),
                        server.url("catbox.moe/fix.zip"),
                    ],
                }
            }),
        );
        let ctx = Arc::new(test_ctx(steam.clone(), data));
        let (supply_tx, supply_rx) = tokio::sync::mpsc::channel(4);
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(256);
        let spawned_ctx = Arc::clone(&ctx);
        let handle = tokio::spawn(async move {
            apply_fix(
                &spawned_ctx,
                "400",
                CancellationToken::new(),
                supply_rx,
                events_tx,
            )
            .await
        });
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert!(result.is_ok(), "apply_fix failed: {result:?}");
        // The zero-byte body counts as failed (Python
        // `_download_to_temp`), so both direct links were attempted.
        let attempts = stages
            .iter()
            .filter(|stage| {
                **stage
                    == FixStage::Downloading {
                        bytes_done: 0,
                        bytes_total: 0,
                    }
            })
            .count();
        assert_eq!(attempts, 2, "stages: {stages:?}");
        assert!(stages.contains(&FixStage::Done), "stages: {stages:?}");
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"FIXED"
        );
    }

    #[tokio::test]
    async fn list_games_intersects_library_with_index() {
        let (_dir, steam, data) = make_tree();
        // 400: ready + has fix. 401: installed but incomplete + has fix.
        // 402: ready but no fix (excluded from the fixes list).
        write_acf(&steam, READY_FLAGS, 100, 100);
        fs::write(
            steam.join("steamapps").join("appmanifest_401.acf"),
            format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"401\"\n\t\"name\"\t\t\"Beta Game\"\n\t\"installdir\"\t\t\"Game401\"\n\t\"StateFlags\"\t\t\"{}\"\n\t\"BytesDownloaded\"\t\t\"100\"\n\t\"BytesToDownload\"\t\t\"100\"\n}}\n",
                4 | 32
            ),
        )
        .unwrap();
        fs::create_dir_all(steam.join("steamapps/common/Game401")).unwrap();
        fs::write(
            steam.join("steamapps").join("appmanifest_402.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"402\"\n\t\"name\"\t\t\"Gamma Game\"\n\t\"installdir\"\t\t\"Game402\"\n\t\"StateFlags\"\t\t\"4\"\n\t\"BytesDownloaded\"\t\t\"100\"\n\t\"BytesToDownload\"\t\t\"100\"\n}\n",
        )
        .unwrap();
        fs::create_dir_all(steam.join("steamapps/common/Game402")).unwrap();
        seed_index(
            &data,
            json!({
                "400": {"name": "Test Game", "fix": []},
                "401": {"name": "Beta Game", "fix": []},
                "999": {"name": "Absent Game", "fix": []},
            }),
        );
        let ctx = test_ctx(steam, data);
        let rows = list_games(&ctx).await;

        assert_eq!(rows.len(), 2, "rows: {rows:?}");
        assert_eq!(rows[0].app_id, "400");
        assert_eq!(rows[0].name, "Test Game");
        assert!(rows[0].ready);
        assert_eq!(rows[0].reason, Reason::Ready);
        assert!(rows[0].has_fix);
        assert_eq!(rows[1].app_id, "401");
        assert!(!rows[1].ready);
        assert_eq!(rows[1].reason, Reason::Incomplete);
        assert!(rows[1].has_fix);
    }

    #[test]
    fn steam_install_uri_format() {
        assert_eq!(steam_install_uri("400"), "steam://install/400");
    }
}
