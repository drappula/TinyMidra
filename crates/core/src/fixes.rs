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
//! Transliterates `sff/gui/bridges/fixes_bridge.py`, including the
//! manifests sub-flow (Task 11b): bundles are collected and inspected
//! core-locally, differing manifests are published canonically,
//! `setManifestid` pins are written into the Lua, ACF error state is
//! cleared, and the expect-gids wait runs before the update lock —
//! Python's `_run_fix_flow` order.
//!
//! Deliberate deviations, narrow:
//! * Identity inspect is minimal: section framing plus the metadata
//!   depot/gid protobuf walk (Python also validates the payload and
//!   signature inner wires). Identity needs only the two metadata
//!   fields, and a hand-rolled walk avoids a new protobuf dependency
//!   in core; the providers crate keeps the full parse for its
//!   decrypt path.
//! * Members are keyed by embedded identity regardless of file
//!   name, and members failing inspect are skipped — Python's
//!   `_collect_manifests` semantics (fix round 1 withdrew the
//!   Task 11b whole-bundle rejection the brief had prescribed).
//! * Shared-depot `setManifestid` conflicts are resolved against
//!   other stplug-in Lua files: pins for uninstalled apps are
//!   commented so they cannot override an installed/fixed game's pin.
//! * The manifests `DownloadRequired` stage carries
//!   `Reason::Busy` as a placeholder: core `Reason` has no
//!   manifests-pending variant, and the stage's `message` carries
//!   the distinction (matching Python's `reason="manifests"` text).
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

/// One stage of the apply flow, carrying the bridge's `_message`
/// string where Python emits one (every emit in `_run_fix_flow`
/// does). The panel prefers a non-empty `message` over its JS
/// fallbacks (Task 11b enrichment).
#[derive(Clone, Debug, PartialEq)]
pub enum FixStage {
    /// "Checking game files".
    Start {
        message: String,
    },
    /// "Downloading manifests" while collecting, "Installing the
    /// manifests this fix needs" when the ACF differs.
    Manifests {
        message: String,
    },
    DownloadRequired {
        reason: Reason,
        message: String,
    },
    WaitingDownload {
        pct: f32,
        message: String,
    },
    ManualDownload {
        url: String,
        name: String,
        message: String,
    },
    WaitingFile {
        message: String,
    },
    Downloading {
        bytes_done: u64,
        bytes_total: u64,
        message: String,
    },
    /// "Extracting the fix into {game folder}".
    Extracting {
        message: String,
    },
    /// "Fix applied to {n} file(s). Start the game from Steam."
    Done {
        message: String,
    },
    Error {
        message: String,
    },
    Cancelled {
        message: String,
    },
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
    if events.send(stage).await.is_err() {
        tracing::debug!("fixes: stage dropped (panel gone)");
    }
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
    emit(
        events,
        FixStage::Cancelled {
            message: "Cancelled".to_string(),
        },
    )
    .await;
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

/// The ACF `InstalledDepots` map (depot -> gid) for `app_id`; empty
/// when no ACF is found (Python `_installed_manifest_map`).
fn acf_installed_depots(steam_paths: &[PathBuf], app_id: &str) -> HashMap<String, String> {
    crate::storage::acf::find_acf(steam_paths, app_id)
        .map(|acf| acf.installed_depots)
        .unwrap_or_default()
}

/// `_REASON_TEXT` in `fixes_bridge.py`, keyed by core `Reason`.
/// `Ready` never rides a wait; it keeps Python's default text.
fn reason_text(reason: Reason) -> &'static str {
    match reason {
        Reason::NotDownloaded => "Waiting for Steam to start the download",
        Reason::Downloading => "Steam is downloading the game",
        Reason::UpdateRequired => "Steam needs to update the game",
        Reason::Busy => "Steam is working on the game files",
        Reason::Incomplete => "The game files are incomplete",
        Reason::Ready => "Waiting for Steam",
    }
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
    let disk_path = index_disk_path(data_dir);
    let text = match fs::read_to_string(&disk_path) {
        Ok(text) => text,
        // No cache file yet is the first-run shape, not a failure.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::debug!(
                "fixes: could not read disk index {}: {err}",
                disk_path.display()
            );
            return None;
        }
    };
    let parsed: Value = match serde_json::from_str(&text) {
        Ok(parsed) => parsed,
        Err(err) => {
            tracing::debug!(
                "fixes: disk index {} unparseable: {err}",
                disk_path.display()
            );
            return None;
        }
    };
    let fetched_at = parsed
        .get("fetched_at")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let Some(entries) = parsed.get("entries").and_then(Value::as_object) else {
        tracing::debug!(
            "fixes: disk index {} has no entries object",
            disk_path.display()
        );
        return None;
    };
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
    let client = match reqwest::Client::builder()
        .user_agent(BROWSER_UA)
        .timeout(Duration::from_secs(20))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            tracing::debug!("fixes: index HTTP client failed to build: {err}");
            return None;
        }
    };
    let response = match client.get(INDEX_URL).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("fixes: index request failed: {err}");
            return None;
        }
    };
    let parsed: Value = match response.error_for_status() {
        Ok(response) => match response.json().await {
            Ok(parsed) => parsed,
            Err(err) => {
                tracing::debug!("fixes: index payload not JSON: {err}");
                return None;
            }
        },
        Err(err) => {
            tracing::debug!("fixes: index request not successful: {err}");
            return None;
        }
    };
    match parsed {
        Value::Object(map) => Some(
            map.into_iter()
                .filter(|(_, value)| value.is_object())
                .collect(),
        ),
        _ => {
            tracing::debug!("fixes: index document is not an object; treating as empty");
            Some(HashMap::new())
        }
    }
}

/// The fixes index entries (raw per-app objects). A fresh disk cache
/// wins; otherwise refetch, falling back to the stale disk copy when
/// the fetch fails (Python's stale-while-revalidate, minus the
/// background refresh thread).
async fn load_index(ctx: &FixesCtx) -> HashMap<String, Value> {
    tracing::debug!(
        "fixes: loading index (disk cache under {})",
        ctx.data_dir.display()
    );
    let disk = load_disk_index(&ctx.data_dir);
    if let Some((fetched_at, entries)) = &disk {
        if now_unix_secs() - fetched_at < INDEX_TTL_SECS {
            tracing::debug!(
                "fixes: index served from fresh disk cache ({} entries)",
                entries.len()
            );
            return entries.clone();
        }
    }
    match fetch_index().await {
        Some(fresh) => {
            tracing::debug!("fixes: index refetched ({} entries)", fresh.len());
            save_disk_index(&ctx.data_dir, &fresh);
            fresh
        }
        None => match disk {
            Some((_, entries)) => {
                tracing::warn!(
                    "fixes: index refetch failed; serving stale disk cache ({} entries)",
                    entries.len()
                );
                entries
            }
            None => {
                tracing::warn!("fixes: index refetch failed and no disk cache available");
                HashMap::new()
            }
        },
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
/// `WaitingDownload` per poll (Python `_wait_ready`). With `expect`
/// (depot -> gid pins), Steam must also report those manifests as
/// installed; while only the gids are pending the wait message is
/// `_REASON_TEXT["manifests_pending"]`. Terminal emits (`Cancelled`
/// / `Error`) happen here; the caller just propagates the error.
async fn wait_ready(
    ctx: &FixesCtx,
    app_id: &str,
    cancel: &CancellationToken,
    events: &tokio::sync::mpsc::Sender<FixStage>,
    timeout_message: &str,
    expect: Option<&HashMap<String, String>>,
) -> Result<(), FixError> {
    tracing::debug!(
        "fixes: waiting for app {app_id} to report ready (expect_pins={})",
        expect.map_or(0, HashMap::len)
    );
    let deadline = Instant::now() + ctx.wait_timeout;
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled(events).await);
        }
        let (ready, reason, done, total) = acf_status(&ctx.steam_paths, app_id);
        let mut manifests_pending = false;
        let mut ready = ready;
        if ready {
            if let Some(expect) = expect {
                let installed = acf_installed_depots(&ctx.steam_paths, app_id);
                if expect
                    .iter()
                    .any(|(depot, gid)| installed.get(depot) != Some(gid))
                {
                    ready = false;
                    manifests_pending = true;
                }
            }
            if ready {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            tracing::info!("fixes: gave up waiting on {app_id}");
            return Err(fail(events, timeout_message.to_string(), FixError::Timeout).await);
        }
        let message = if manifests_pending {
            "Steam is fetching the new manifests".to_string()
        } else {
            reason_text(reason).to_string()
        };
        emit(
            events,
            FixStage::WaitingDownload {
                pct: percent(done, total),
                message,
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
                            message: "Downloading the fix".to_string(),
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

// ── Manifests ────────────────────────────────────────────────────

/// `MAX_MANIFEST` in `sff/manifest/identity.py`.
const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;
/// Section magics in `inspect_manifest` order (payload, metadata,
/// signature).
const MANIFEST_SECTIONS: [(u32, &str); 3] = [
    (0x71F617D0, "payload"),
    (0x1F4812BE, "metadata"),
    (0x1B81B817, "signature"),
];

fn manifest_varint(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut value: u64 = 0;
    for i in 0..10 {
        if *pos >= data.len() {
            return Err("Truncated manifest varint".to_string());
        }
        let byte = data[*pos];
        *pos += 1;
        if i == 9 && byte > 1 {
            return Err("Manifest varint overflow".to_string());
        }
        value |= ((byte & 127) as u64) << (i * 7);
        if byte & 128 == 0 {
            // Python `_varint`: a terminal zero byte after the first
            // is an overlong (non-canonical) encoding.
            if i > 0 && byte == 0 {
                return Err("Overlong manifest varint".to_string());
            }
            return Ok(value);
        }
    }
    Err("Manifest varint overflow".to_string())
}

/// The metadata section walk from `identity.py`'s `_wire` (metadata
/// kind only): field/wire bounds, integer-overflow rules, and
/// duplicate-identity rejection, returning `(depot_id, gid)` with
/// absent fields as 0 (Python's `identity.get(field, 0)`).
fn parse_metadata_identity(data: &[u8]) -> Result<(u64, u64), String> {
    let mut pos = 0usize;
    let mut depot: Option<u64> = None;
    let mut gid: Option<u64> = None;
    while pos < data.len() {
        let tag = manifest_varint(data, &mut pos)?;
        let field = tag >> 3;
        let wire = tag & 7;
        if field == 0 || field > 0x1FFF_FFFF {
            return Err("Invalid manifest field".to_string());
        }
        if field <= 9 && wire != 0 {
            return Err("Invalid metadata wire type".to_string());
        }
        match wire {
            0 => {
                let value = manifest_varint(data, &mut pos)?;
                if [1, 3, 7, 8, 9].contains(&field) && value > 0xFFFF_FFFF {
                    return Err("Metadata integer overflow".to_string());
                }
                if field == 4 && value > 1 {
                    return Err("Metadata integer overflow".to_string());
                }
                match field {
                    1 => {
                        if depot.is_some() {
                            return Err("Duplicate manifest identity".to_string());
                        }
                        depot = Some(value);
                    }
                    2 => {
                        if gid.is_some() {
                            return Err("Duplicate manifest identity".to_string());
                        }
                        gid = Some(value);
                    }
                    _ => {}
                }
            }
            1 => {
                if data.len() - pos < 8 {
                    return Err("Truncated manifest field".to_string());
                }
                pos += 8;
            }
            5 => {
                if data.len() - pos < 4 {
                    return Err("Truncated manifest field".to_string());
                }
                pos += 4;
            }
            2 => {
                let length = manifest_varint(data, &mut pos)? as usize;
                if length > data.len() - pos {
                    return Err("Truncated manifest field".to_string());
                }
                pos += length;
            }
            _ => return Err("Unsupported manifest wire type".to_string()),
        }
        if pos > data.len() {
            return Err("Truncated manifest field".to_string());
        }
    }
    Ok((depot.unwrap_or(0), gid.unwrap_or(0)))
}

/// Core-local minimal identity inspect (see module docs): section
/// framing for payload/metadata/signature, the metadata depot/gid
/// walk, terminal magic, size bounds, and zero-identity rejection —
/// `inspect_manifest` in `sff/manifest/identity.py` minus the
/// payload/signature inner-wire validation. Error strings mirror
/// Python's `ValueError` texts.
fn inspect_manifest(raw: &[u8]) -> Result<(u64, u64), String> {
    if raw.len() < 28 || raw.len() > MAX_MANIFEST_BYTES {
        return Err("Manifest size out of bounds".to_string());
    }
    let mut pos = 0usize;
    let mut identity = (0u64, 0u64);
    for (idx, (magic, kind)) in MANIFEST_SECTIONS.iter().enumerate() {
        if raw.len() - pos < 8 {
            return Err("Truncated manifest section".to_string());
        }
        let marker = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap());
        let length = u32::from_le_bytes(raw[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        if marker != *magic || length > raw.len() - pos || (idx > 0 && length > 65_536) {
            return Err("Invalid manifest section".to_string());
        }
        if *kind == "metadata" {
            identity = parse_metadata_identity(&raw[pos..pos + length])?;
        }
        pos += length;
    }
    if raw.len() - pos != 4 {
        return Err("Invalid manifest terminal".to_string());
    }
    let end = u32::from_le_bytes(raw[pos..pos + 4].try_into().unwrap());
    if end != 0x32C4_15AB {
        return Err("Invalid manifest terminal".to_string());
    }
    if identity.0 == 0 || identity.1 == 0 {
        return Err("Missing manifest identity".to_string());
    }
    Ok(identity)
}

/// Python `_collect_manifests`: download each bundle, take its
/// `.manifest` members (a non-zip bundle is one raw member), inspect
/// each, and key the validated bytes by EMBEDDED `(depot, gid)`
/// identity — member file names are ignored (publish canonicalizes
/// by identity). A member failing inspect (including zero identity)
/// or zip-read is SKIPPED with a debug log, exactly like Python's
/// `except ValueError: continue`; unreachable bundles are likewise
/// skipped. Cancellation returns the partial collection, as Python
/// does (the caller then emits `Cancelled`). The result preserves
/// bundle order with dict-style dedupe — a repeated `(depot, gid)`
/// key keeps its first position with the latest bytes — so a depot
/// appearing with two gids resolves deterministically last-wins in
/// the fix/manifest maps built from it, as Python's dict-ordered
/// construction does.
async fn collect_manifests(
    urls: &[String],
    cancel: &CancellationToken,
) -> Vec<((String, String), Vec<u8>)> {
    fn insert(raws: &mut Vec<((String, String), Vec<u8>)>, key: (String, String), bytes: Vec<u8>) {
        if let Some(existing) = raws.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = bytes;
        } else {
            raws.push((key, bytes));
        }
    }
    tracing::debug!("fixes: collecting manifests from {} bundle(s)", urls.len());
    let mut raws: Vec<((String, String), Vec<u8>)> = Vec::new();
    for url in urls {
        if cancel.is_cancelled() {
            tracing::debug!(
                "fixes: manifest collection cancelled with {} manifest(s) so far",
                raws.len()
            );
            return raws;
        }
        let Some(data) = download_bytes(url, cancel, None).await else {
            tracing::debug!("fixes: manifest bundle unreachable: {url}");
            continue;
        };
        let mut members: Vec<Vec<u8>> = Vec::new();
        let mut is_zip = false;
        if let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(&data)) {
            is_zip = true;
            for idx in 0..archive.len() {
                let mut entry = match archive.by_index(idx) {
                    Ok(entry) => entry,
                    Err(err) => {
                        tracing::debug!(
                            "fixes: skipping unreadable zip member {idx} of {url}: {err}"
                        );
                        continue;
                    }
                };
                if entry.is_dir() || !entry.name().to_lowercase().ends_with(".manifest") {
                    continue;
                }
                let mut bytes = Vec::new();
                if let Err(err) = entry.read_to_end(&mut bytes) {
                    tracing::debug!("fixes: skipping unreadable manifest member: {err}");
                    continue;
                }
                members.push(bytes);
            }
        }
        if !is_zip {
            members.push(data);
        }
        for bytes in members {
            match inspect_manifest(&bytes) {
                Ok((depot, gid)) => {
                    insert(&mut raws, (depot.to_string(), gid.to_string()), bytes);
                }
                Err(err) => {
                    tracing::debug!("fixes: skipping invalid manifest member: {err}");
                }
            }
        }
    }
    raws
}

/// Python `read_valid`: the target already holds a manifest with
/// this identity (size-capped), so publishing is a no-op.
fn read_valid_manifest(path: &Path, depot: &str, gid: &str) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() as usize > MAX_MANIFEST_BYTES {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    inspect_manifest(&bytes)
        .map(|(d, g)| d.to_string() == depot && g.to_string() == gid)
        .unwrap_or(false)
}

/// Python `publish_manifest` for an already-inspected raw manifest:
/// canonical `{depot}_{gid}.manifest` name, atomic temp+rename
/// write, 4 attempts with a 10 ms pause on permission errors (a
/// racing valid copy short-circuits). Returns publish success.
fn publish_manifest(dir: &Path, raw: &[u8], depot: &str, gid: &str) -> bool {
    let target = dir.join(format!("{depot}_{gid}.manifest"));
    if read_valid_manifest(&target, depot, gid) {
        tracing::debug!(
            "fixes: manifest {depot}_{gid} already published at {}",
            target.display()
        );
        return true;
    }
    if let Err(err) = fs::create_dir_all(dir) {
        tracing::debug!(
            "fixes: could not create manifest dir {}: {err}",
            dir.display()
        );
        return false;
    }
    for attempt in 0..4 {
        match crate::fs_atomic::write_atomic(&target, raw) {
            Ok(()) => return true,
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                if read_valid_manifest(&target, depot, gid) {
                    return true;
                }
                if attempt == 3 {
                    tracing::debug!(
                        "fixes: could not publish manifest {}: {err}",
                        target.display()
                    );
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                tracing::debug!(
                    "fixes: could not publish manifest {}: {err}",
                    target.display()
                );
                return false;
            }
        }
    }
    false
}

/// Python `_install_manifests`: publish every collected manifest to
/// each target directory (primary depotcache, then the staging
/// dir); the returned map holds only fully published depots.
fn install_manifests(
    raws: &[((String, String), Vec<u8>)],
    dirs: &[PathBuf],
) -> HashMap<String, String> {
    let mut manifest_map: HashMap<String, String> = HashMap::new();
    for ((depot, gid), raw) in raws {
        let mut published = true;
        for dir in dirs {
            if !publish_manifest(dir, raw, depot, gid) {
                tracing::warn!("fixes: could not publish manifest {depot}_{gid}");
                published = false;
                break;
            }
        }
        if published {
            manifest_map.insert(depot.clone(), gid.clone());
        }
    }
    manifest_map
}

/// A full-line active pin (`_SETMANIFESTID_LINE_REGEX`):
/// `(indent byte length, depot)` for
/// `^\s*setManifestid\s*\(\s*(\d+)\s*,\s*['"]\d+['"]\s*(?:,\s*\d+\s*)?\)\s*$`.
fn active_pin_line(line: &str) -> Option<(usize, String)> {
    let skip_ws = crate::update_pins::skip_ws;
    let indent = skip_ws(line, 0);
    if !crate::update_pins::has_set_manifestid_at(line, indent) {
        return None;
    }
    let mut i = skip_ws(line, indent + "setManifestid".len());
    if !line[i..].starts_with('(') {
        return None;
    }
    i = skip_ws(line, i + 1);
    let start = i;
    while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        i += 1;
    }
    if i == start {
        return None;
    }
    let depot = line[start..i].to_string();
    i = skip_ws(line, i);
    if !line[i..].starts_with(',') {
        return None;
    }
    i = skip_ws(line, i + 1);
    let quote = line[i..].chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    i += quote.len_utf8();
    let start = i;
    while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        i += 1;
    }
    // Python's `['"]\d+['"]` lets either quote char close.
    let close = line[i..].chars().next()?;
    if i == start || (close != '"' && close != '\'') {
        return None;
    }
    i += close.len_utf8();
    i = skip_ws(line, i);
    if line[i..].starts_with(',') {
        i = skip_ws(line, i + 1);
        let start = i;
        while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
            i += 1;
        }
        if i == start {
            return None;
        }
        i = skip_ws(line, i);
    }
    if !line[i..].starts_with(')') {
        return None;
    }
    i = skip_ws(line, i + 1);
    (i == line.len()).then_some((indent, depot))
}

/// The depot of a keyed `addappid(<depot>,<digit>,"<key>")` call
/// anywhere in the line (`_KEYED_ADDAPPID_LINE_REGEX`, searched
/// case-insensitively over every occurrence, as Python's regex
/// search advances past non-matching occurrences).
fn keyed_addappid_depot(line: &str) -> Option<String> {
    // ASCII-lowercasing preserves byte offsets, so positions found
    // in `lower` index `line` correctly.
    let lower = line.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("addappid") {
        let at = search_from + rel;
        if let Some(depot) = keyed_addappid_at(line, at) {
            return Some(depot);
        }
        search_from = at + "addappid".len();
    }
    None
}

fn keyed_addappid_at(line: &str, at: usize) -> Option<String> {
    let skip_ws = crate::update_pins::skip_ws;
    let mut i = skip_ws(line, at + "addappid".len());
    if !line[i..].starts_with('(') {
        return None;
    }
    i = skip_ws(line, i + 1);
    let start = i;
    while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        i += 1;
    }
    if i == start {
        return None;
    }
    let depot = line[start..i].to_string();
    i = skip_ws(line, i);
    if !line[i..].starts_with(',') {
        return None;
    }
    i = skip_ws(line, i + 1);
    // Exactly one digit (Python's `\d` depot-key slot).
    if !line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    i += 1;
    i = skip_ws(line, i);
    if !line[i..].starts_with(',') {
        return None;
    }
    i = skip_ws(line, i + 1);
    let quote = line[i..].chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    i += quote.len_utf8();
    // Python's `['"]\S+['"]`: either quote char may close, and the
    // greedy `\S+` backtracks from the last candidate, so try
    // closing positions from last to first.
    let mut candidates: Vec<usize> = Vec::new();
    let mut j = i;
    while j < line.len() {
        let c = line[j..].chars().next()?;
        if c == '"' || c == '\'' {
            candidates.push(j);
        }
        j += c.len_utf8();
    }
    for cand in candidates.iter().rev() {
        let token = &line[i..*cand];
        if token.is_empty() || token.chars().any(char::is_whitespace) {
            continue;
        }
        let after = skip_ws(line, cand + 1);
        if line[after..].starts_with(')') {
            return Some(depot);
        }
    }
    None
}

/// Transliteration of `write_manifest_pins_to_lua` in
/// `sff/lua/manager.py`: commented pins dropped, the first active
/// pin per pinned depot rewritten (later duplicates dropped), a pin
/// inserted after a keyed `addappid` line when the depot has no
/// active pin anywhere, remaining depots appended in numeric order.
/// Returns the number of depots pinned.
fn write_manifest_pins_to_lua(
    path: &Path,
    manifest_map: &HashMap<String, String>,
) -> std::io::Result<usize> {
    let pins: HashMap<String, String> = manifest_map
        .iter()
        .filter(|(depot, gid)| {
            crate::update_pins::is_digits(depot) && crate::update_pins::is_digits(gid)
        })
        .map(|(depot, gid)| (depot.clone(), gid.clone()))
        .collect();
    if pins.is_empty() {
        return Ok(0);
    }
    let text = crate::update_pins::read_lua_text_result(path)?;
    let lines: Vec<&str> = text.lines().collect();

    let mut existing_pin_depots: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    for line in &lines {
        if crate::update_pins::commented_pin_indent(line).is_some() {
            continue;
        }
        if let Some((_indent, depot)) = active_pin_line(line) {
            existing_pin_depots.insert(depot);
        }
    }

    let mut rewritten: Vec<String> = Vec::new();
    let mut written: std::collections::HashSet<String> = std::collections::HashSet::new();
    for line in &lines {
        if crate::update_pins::commented_pin_indent(line).is_some() {
            continue;
        }
        if let Some((indent, depot)) = active_pin_line(line) {
            if pins.contains_key(&depot) {
                if written.contains(&depot) {
                    continue;
                }
                rewritten.push(format!(
                    "{}setManifestid({depot}, \"{}\")",
                    &line[..indent],
                    pins[&depot]
                ));
                written.insert(depot);
            } else {
                rewritten.push((*line).to_string());
            }
            continue;
        }
        rewritten.push((*line).to_string());
        if let Some(depot) = keyed_addappid_depot(line) {
            if pins.contains_key(&depot)
                && !existing_pin_depots.contains(&depot)
                && !written.contains(&depot)
            {
                rewritten.push(format!("setManifestid({depot}, \"{}\")", pins[&depot]));
                written.insert(depot);
            }
        }
    }

    let mut remaining: Vec<&String> = pins.keys().filter(|d| !written.contains(*d)).collect();
    remaining.sort_by_key(|depot| depot.parse::<u64>().unwrap_or(u64::MAX));
    for depot in remaining {
        rewritten.push(format!("setManifestid({depot}, \"{}\")", pins[depot]));
        written.insert(depot.clone());
    }

    let new_text = format!("{}\n", rewritten.join("\n").trim_end());
    if new_text != text {
        crate::fs_atomic::write_atomic(path, new_text.as_bytes())?;
    }
    Ok(written.len())
}

/// Python `_lua_paths` in order: the primary root's stplug-in Lua,
/// the app-data `saved_lua` copy, then `<cwd>/saved_lua`.
fn lua_pin_paths(ctx: &FixesCtx, app_id: &str) -> Vec<PathBuf> {
    let file = format!("{app_id}.lua");
    let mut paths = Vec::new();
    if let Some(primary) = ctx.steam_paths.first() {
        paths.push(primary.join("config").join("stplug-in").join(&file));
    }
    paths.push(ctx.data_dir.join("saved_lua").join(&file));
    match std::env::current_dir() {
        Ok(cwd) => {
            let cwd_path = cwd.join("saved_lua").join(&file);
            if !paths.contains(&cwd_path) {
                paths.push(cwd_path);
            }
        }
        Err(err) => {
            tracing::debug!("fixes: cwd lookup failed ({err}); cwd saved_lua candidate skipped");
        }
    }
    paths
}

/// Python `_apply_pins`: write the pins into the first existing Lua
/// candidate, then install that pinned Lua into the primary Steam
/// `config/stplug-in/{app_id}.lua` (`install_lua_to_steam`) so Steam
/// actually loads the pins before the update lock runs.
fn apply_pins(ctx: &FixesCtx, app_id: &str, manifest_map: &HashMap<String, String>) -> usize {
    tracing::debug!(
        "fixes: applying pins for app {app_id} ({} depot(s))",
        manifest_map.len()
    );
    for path in lua_pin_paths(ctx, app_id) {
        if !path.is_file() {
            continue;
        }
        match write_manifest_pins_to_lua(&path, manifest_map) {
            Ok(pinned) => {
                tracing::debug!("fixes: pinned {pinned} depot(s) into {}", path.display());
                if pinned > 0 {
                    install_pinned_lua_to_steam(ctx, app_id, &path);
                }
                return pinned;
            }
            Err(err) => {
                tracing::warn!("fixes: pinning {} failed: {err}", path.display());
                continue;
            }
        }
    }
    tracing::debug!("fixes: no Lua found to pin for {app_id}");
    0
}

/// Install a pinned Lua into the primary Steam stplug-in dir,
/// mirroring Python `_apply_pins`'s `install_lua_to_steam` step.
/// Sanitizes shared-depot pin conflicts before writing.
fn install_pinned_lua_to_steam(ctx: &FixesCtx, app_id: &str, source_path: &Path) {
    let Some(primary) = ctx.steam_paths.first() else {
        return;
    };
    let text = match fs::read_to_string(source_path) {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!(
                "fixes: could not read pinned Lua {}: {err}",
                source_path.display()
            );
            return;
        }
    };
    let sanitized = crate::update_pins::sanitize_shared_depot_pins(primary, app_id, &text);
    let dest = primary
        .join("config")
        .join("stplug-in")
        .join(format!("{app_id}.lua"));
    if source_path == dest && sanitized == text {
        return;
    }
    match crate::fs_atomic::write_atomic(&dest, sanitized.as_bytes()) {
        Ok(()) => tracing::debug!(
            "fixes: installed pinned Lua to Steam config: {}",
            dest.display()
        ),
        Err(err) => tracing::warn!(
            "fixes: could not install pinned Lua to {}: {err}",
            dest.display()
        ),
    }
}

/// Set one AppState field to a string value, inserting the key when
/// absent (Python `app_state[key] = value`).
fn set_acf_field(state: &mut crate::storage::vdf::VdfValue, key: &str, value: &str) {
    if let Some(existing) = state.get_mut(key) {
        *existing = crate::storage::vdf::VdfValue::Str(value.to_string());
    } else if let crate::storage::vdf::VdfValue::Table(entries) = state {
        entries.push((
            key.to_string(),
            crate::storage::vdf::VdfValue::Str(value.to_string()),
        ));
    }
}

/// Transliteration of `_clear_acf_error_state` / `ACFWriter.
/// _patch_acf_error_state`: zero the download-error counters and
/// clear StateFlags bit 16, rewriting the ACF (tabbed VDF) only
/// when something changed. Failures are logged and swallowed, as
/// in Python.
fn clear_acf_error_state(ctx: &FixesCtx, app_id: &str) {
    let acf_path = ctx
        .steam_paths
        .iter()
        .map(|root| {
            root.join("steamapps")
                .join(format!("appmanifest_{app_id}.acf"))
        })
        .find(|path| path.is_file());
    let Some(acf_path) = acf_path else {
        tracing::debug!("fixes: no ACF found for {app_id}; ACF error-state clear skipped");
        return;
    };
    let outcome = (|| -> Result<bool, String> {
        let text = fs::read_to_string(&acf_path).map_err(|err| err.to_string())?;
        let mut doc = crate::storage::vdf::parse(&text).map_err(|err| err.to_string())?;
        let Some(state) = doc.get_mut("AppState") else {
            return Ok(false);
        };
        if state.as_table().is_none() {
            return Ok(false);
        }
        let mut patched = false;
        for key in [
            "UpdateResult",
            "FullValidateAfterNextUpdate",
            "ScheduledAutoUpdate",
            "BytesToDownload",
            "BytesDownloaded",
            "BytesToStage",
            "BytesStaged",
            "StagingSize",
        ] {
            let clean = state.get(key).and_then(|v| v.as_str()) == Some("0");
            if !clean {
                set_acf_field(state, key, "0");
                patched = true;
            }
        }
        if let Some(flags_text) = state
            .get("StateFlags")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        {
            match flags_text.trim().parse::<i64>() {
                Ok(flags) => {
                    if flags & 16 != 0 {
                        set_acf_field(state, "StateFlags", &(flags & !16).to_string());
                        patched = true;
                    }
                }
                Err(_) => {
                    tracing::debug!(
                        "fixes: StateFlags {flags_text:?} unparseable in {}; leaving it alone",
                        acf_path.display()
                    );
                }
            }
        }
        if patched {
            let rendered = crate::storage::vdf::render(&doc);
            crate::fs_atomic::write_atomic(&acf_path, rendered.as_bytes())
                .map_err(|err| err.to_string())?;
        }
        Ok(patched)
    })();
    match outcome {
        Ok(true) => {
            tracing::info!("fixes: patched ACF error state for {app_id}");
        }
        Ok(false) => {
            tracing::debug!("fixes: ACF error state already clean for {app_id}");
        }
        Err(err) => {
            tracing::warn!("fixes: ACF error-state clear failed for {app_id}: {err}");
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
    let entries: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_file() && not_partial(path))
            .collect(),
        Err(err) => {
            tracing::debug!(
                "fixes: could not list downloads dir {}: {err}",
                dir.display()
            );
            return None;
        }
    };
    for item in &entries {
        let found = item.file_name().map(|n| n.to_string_lossy().to_lowercase());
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
                    tracing::debug!(
                        "fixes: ignoring supplied path {} (not a file)",
                        path.display()
                    );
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
        emit(
            events,
            FixStage::WaitingFile {
                message: "Waiting for the fix file to finish downloading".to_string(),
            },
        )
        .await;
        if supply_open {
            tokio::select! {
                _ = cancel.cancelled() => return None,
                supplied = supply.recv() => match supplied {
                    Some(path) if path.is_file() => return Some(path),
                    Some(path) => {
                        tracing::debug!(
                            "fixes: ignoring supplied path {} (not a file)",
                            path.display()
                        );
                    }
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

/// Windows path normalization strips trailing dots/spaces and treats
/// `:` as an alternate-data-stream separator; reject such members plus
/// empty/dot/parent components before extraction.
fn unsafe_member_name(name: &str, is_dir: bool) -> bool {
    if name.is_empty() || name.contains('\0') || name.starts_with('/') || name.starts_with('\\') {
        return true;
    }
    let parts: Vec<&str> = name.split(['/', '\\']).collect();
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            if is_dir && idx > 0 && idx + 1 == parts.len() {
                continue;
            }
            return true;
        }
        if *part == "." || *part == ".." {
            return true;
        }
        if part.ends_with('.') || part.ends_with(' ') || part.contains(':') {
            return true;
        }
    }
    false
}

fn is_reparse_metadata(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Create `dir` (which must be `root` or below it) one component at a
/// time, refusing symlink/junction components and verifying every
/// existing component canonicalizes inside `root`.
fn ensure_safe_dir(root: &Path, dir: &Path) -> Result<(), String> {
    let root_canon = fs::canonicalize(root).map_err(|err| err.to_string())?;
    let rel = dir.strip_prefix(root).map_err(|_| {
        format!(
            "{} escapes destination root {}",
            dir.display(),
            root.display()
        )
    })?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(format!("invalid path component in {}", dir.display()));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(md) => {
                if is_reparse_metadata(&md) {
                    return Err(format!(
                        "refusing symlink/junction path {}",
                        current.display()
                    ));
                }
                if !md.is_dir() {
                    return Err(format!("{} is not a directory", current.display()));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                match fs::create_dir(&current) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                        let md = fs::symlink_metadata(&current).map_err(|err| err.to_string())?;
                        if is_reparse_metadata(&md) || !md.is_dir() {
                            return Err(format!("unsafe directory {}", current.display()));
                        }
                    }
                    Err(err) => return Err(err.to_string()),
                }
            }
            Err(err) => return Err(err.to_string()),
        }
        let canon = fs::canonicalize(&current).map_err(|err| err.to_string())?;
        if !canon.starts_with(&root_canon) {
            return Err(format!(
                "{} escapes destination root {}",
                current.display(),
                root.display()
            ));
        }
    }
    Ok(())
}

fn ensure_safe_target(target: &Path) -> Result<(), String> {
    match fs::symlink_metadata(target) {
        Ok(md) if is_reparse_metadata(&md) || md.is_dir() => Err(format!(
            "refusing unsafe existing target {}",
            target.display()
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

/// Mirror of Python's `safe_extract_zip` (via `enclosed_name`, which
/// refuses absolute/`..` members), further rejecting Windows-unsafe
/// member components and verifying containment before writing.
fn extract_zip<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    dest: &Path,
) -> Result<(), String> {
    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx).map_err(|err| err.to_string())?;
        let is_dir = entry.is_dir();
        if unsafe_member_name(entry.name(), is_dir) {
            tracing::warn!(
                "fixes: skipping unsafe zip member {:?} (Windows-unsafe component)",
                entry.name()
            );
            continue;
        }
        let Some(rel) = entry.enclosed_name() else {
            tracing::warn!(
                "fixes: skipping unsafe zip member {:?} (absolute or parent-traversing path)",
                entry.name()
            );
            continue;
        };
        let target = dest.join(&rel);
        if is_dir {
            ensure_safe_dir(dest, &target)?;
            continue;
        }
        let parent = target.parent().unwrap_or(dest);
        ensure_safe_dir(dest, parent)?;
        ensure_safe_target(&target)?;
        let mut out = fs::File::create(&target).map_err(|err| err.to_string())?;
        std::io::copy(&mut entry, &mut out).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn copy_tree(source: &Path, destination: &Path, root: &Path) -> Result<(), String> {
    ensure_safe_dir(root, destination)?;
    for entry in fs::read_dir(source).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let md = fs::symlink_metadata(&path).map_err(|err| err.to_string())?;
        if is_reparse_metadata(&md) {
            return Err(format!(
                "refusing symlink/junction in fix payload {}",
                path.display()
            ));
        }
        let target = destination.join(entry.file_name());
        if md.is_dir() {
            copy_tree(&path, &target, root)?;
        } else {
            ensure_safe_target(&target)?;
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
    let root = if entries.len() == 1 {
        let md = fs::symlink_metadata(&entries[0]).map_err(|err| err.to_string())?;
        if is_reparse_metadata(&md) {
            return Err(format!(
                "refusing symlink/junction in fix payload {}",
                entries[0].display()
            ));
        }
        if md.is_dir() {
            entries[0].clone()
        } else {
            source.to_path_buf()
        }
    } else {
        source.to_path_buf()
    };
    ensure_safe_dir(destination, destination)?;
    let mut written = 0;
    for entry in fs::read_dir(&root).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let md = fs::symlink_metadata(&path).map_err(|err| err.to_string())?;
        if is_reparse_metadata(&md) {
            return Err(format!(
                "refusing symlink/junction in fix payload {}",
                path.display()
            ));
        }
        let target = destination.join(entry.file_name());
        if md.is_dir() {
            copy_tree(&path, &target, destination)?;
        } else {
            if let Some(parent) = target.parent() {
                ensure_safe_dir(destination, parent)?;
            }
            ensure_safe_target(&target)?;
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
        tracing::debug!("fixes: apply_fix called with invalid app id {app_id:?}; dropping");
        return Err(FixError::Failed("Invalid app id".to_string()));
    }
    tracing::debug!("fixes: apply_fix starting for app {app_id}");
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

    emit(
        &events,
        FixStage::Start {
            message: "Checking game files".to_string(),
        },
    )
    .await;
    if cancel.is_cancelled() {
        return Err(cancelled(&events).await);
    }

    // ACF completeness gate: a fix only replaces files inside a fully
    // downloaded game.
    let (ready, reason, _done, _total) = acf_status(&ctx.steam_paths, app_id);
    if !ready {
        emit(
            &events,
            FixStage::DownloadRequired {
                reason,
                message: "Download the game in Steam before applying a fix".to_string(),
            },
        )
        .await;
    }
    wait_ready(
        ctx,
        app_id,
        &cancel,
        &events,
        "Steam never finished the download",
        None,
    )
    .await?;
    if cancel.is_cancelled() {
        return Err(cancelled(&events).await);
    }

    // Manifests handling, only when the entry ships manifests that
    // collect successfully (Python: `if manifests:` at
    // fixes_bridge.py:771). Differing manifests follow Python's
    // install -> pins -> clear ACF error state -> download_required
    // -> expect-gids wait sequence; matching manifests install and
    // lock directly. The lock (`_lock_manifests`: pins again +
    // updates off) runs last, inside this block only.
    if !entry.manifests.is_empty() {
        emit(
            &events,
            FixStage::Manifests {
                message: "Downloading manifests".to_string(),
            },
        )
        .await;
        let raws = collect_manifests(&entry.manifests, &cancel).await;
        if cancel.is_cancelled() {
            return Err(cancelled(&events).await);
        }
        if !raws.is_empty() {
            let mut dirs: Vec<PathBuf> = Vec::new();
            if let Some(primary) = ctx.steam_paths.first() {
                dirs.push(primary.join("depotcache"));
            }
            dirs.push(ctx.data_dir.join("manifests"));
            let installed = acf_installed_depots(&ctx.steam_paths, app_id);
            // Python builds fix_map by iterating the collected dict
            // (insertion order; a depot's last gid wins).
            let mut fix_map: HashMap<String, String> = HashMap::new();
            for ((depot, gid), _raw) in &raws {
                fix_map.insert(depot.clone(), gid.clone());
            }
            let differ = fix_map
                .iter()
                .any(|(depot, gid)| installed.get(depot) != Some(gid));
            let manifest_map = if differ {
                emit(
                    &events,
                    FixStage::Manifests {
                        message: "Installing the manifests this fix needs".to_string(),
                    },
                )
                .await;
                let manifest_map = install_manifests(&raws, &dirs);
                apply_pins(ctx, app_id, &manifest_map);
                clear_acf_error_state(ctx, app_id);
                // Python's reason here is "manifests"; core Reason has
                // no such variant, so Busy stands in and the message
                // carries the distinction (see module docs).
                emit(
                    &events,
                    FixStage::DownloadRequired {
                        reason: Reason::Busy,
                        message: "Download the game again in Steam so the fixed files match"
                            .to_string(),
                    },
                )
                .await;
                wait_ready(
                    ctx,
                    app_id,
                    &cancel,
                    &events,
                    "Steam never finished downloading the new manifests",
                    Some(&manifest_map),
                )
                .await?;
                manifest_map
            } else {
                install_manifests(&raws, &dirs)
            };
            apply_pins(ctx, app_id, &manifest_map);
            for root in &ctx.steam_paths {
                let outcome = crate::update_pins::set_game_allow_update(root, app_id, false);
                if !outcome.ok {
                    tracing::debug!(
                        "fixes: locking manifests for app {app_id} under {} reported {} error(s)",
                        root.display(),
                        outcome.errors.len()
                    );
                }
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
                message: "Downloading the fix".to_string(),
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
                    message: "Download the fix in your browser".to_string(),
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
    emit(
        &events,
        FixStage::Extracting {
            message: format!(
                "Extracting the fix into {}",
                game_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
        },
    )
    .await;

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
    if let Err(err) = fs::remove_dir_all(&staging) {
        tracing::debug!(
            "fixes: could not remove staging dir {}: {err}",
            staging.display()
        );
    }
    match outcome {
        Ok(written) => {
            tracing::info!(
                "fixes: applied fix for {app_id} into {} ({written} entries)",
                game_dir.display()
            );
            emit(
                &events,
                FixStage::Done {
                    message: format!(
                        "Fix applied to {written} file(s). Start the game from Steam."
                    ),
                },
            )
            .await;
            Ok(())
        }
        Err(message) => Err(fail(
            &events,
            format!("Fix failed: {message}"),
            FixError::Failed(message),
        )
        .await),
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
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
        write_acf_depots(root, flags, downloaded, total, &[]);
    }

    fn write_acf_depots(
        root: &Path,
        flags: u64,
        downloaded: u64,
        total: u64,
        depots: &[(&str, &str)],
    ) {
        let mut text = format!(
            "\"AppState\"\n{{\n\t\"appid\"\t\t\"400\"\n\t\"name\"\t\t\"Test Game\"\n\t\"installdir\"\t\t\"Game400\"\n\t\"StateFlags\"\t\t\"{flags}\"\n\t\"BytesDownloaded\"\t\t\"{downloaded}\"\n\t\"BytesToDownload\"\t\t\"{total}\"\n"
        );
        if !depots.is_empty() {
            text.push_str("\t\"InstalledDepots\"\n\t{\n");
            for (depot, gid) in depots {
                text.push_str(&format!(
                    "\t\t\"{depot}\"\n\t\t{{\n\t\t\t\"manifest\"\t\t\"{gid}\"\n\t\t}}\n"
                ));
            }
            text.push_str("\t}\n");
        }
        text.push_str("}\n");
        fs::write(root.join("steamapps").join("appmanifest_400.acf"), text).unwrap();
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

    #[test]
    fn extract_zip_skips_windows_unsafe_member_names() {
        let dest = tempfile::tempdir().unwrap();
        let bytes = zip_bytes(&[
            ("safe.txt", b"OK"),
            ("dir./evil.txt", b"BAD"),
            ("trail /evil2.txt", b"BAD"),
            ("ads.txt:zone", b"BAD"),
            ("colon:dir/evil3.txt", b"BAD"),
        ]);
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
        extract_zip(&mut archive, dest.path()).unwrap();
        assert_eq!(std::fs::read(dest.path().join("safe.txt")).unwrap(), b"OK");
        let mut found = Vec::new();
        fn walk(dir: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }
        walk(dest.path(), &mut found);
        for name in ["evil.txt", "evil2.txt", "evil3.txt", "ads.txt"] {
            assert!(
                !found.iter().any(|n| n == name),
                "unsafe file written: {name}"
            );
        }
        assert!(
            !dest.path().join("ads.txt:zone").exists(),
            "alternate data stream member must be rejected"
        );
    }

    #[test]
    fn merge_tree_refuses_junction_parent_in_destination() {
        let src = tempfile::tempdir().unwrap();
        let dest = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("linked")).unwrap();
        std::fs::write(src.path().join("linked/evil.txt"), b"BAD").unwrap();
        // A second top-level entry prevents merge_tree's single-folder unwrap.
        std::fs::write(src.path().join("other.txt"), b"OK").unwrap();
        let link = dest.path().join("linked");
        #[cfg(windows)]
        let created = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &outside.path().to_string_lossy(),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        #[cfg(not(windows))]
        let created = false;
        if !created {
            return;
        }
        let result = merge_tree(src.path(), dest.path());
        assert!(result.is_err(), "merge_tree must refuse junction parent");
        assert!(
            !outside.path().join("evil.txt").exists(),
            "file escaped through junction into outside dir"
        );
    }

    fn fix_zip() -> Vec<u8> {
        zip_bytes(&[("fix.txt", b"FIXED"), ("sub/nested.txt", b"NESTED")])
    }

    /// A minimal valid Steam manifest: empty payload/signature
    /// sections, a metadata section carrying depot/gid varints, and
    /// the terminal magic (the framing `inspect_manifest` checks).
    fn manifest_bytes(depot: u64, gid: u64) -> Vec<u8> {
        fn varint(mut value: u64, out: &mut Vec<u8>) {
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                if value > 0 {
                    out.push(byte | 0x80);
                } else {
                    out.push(byte);
                    break;
                }
            }
        }
        let mut metadata = vec![0x08];
        varint(depot, &mut metadata);
        metadata.push(0x10);
        varint(gid, &mut metadata);
        framed_manifest(&metadata)
    }

    /// Wrap raw metadata bytes in the payload/metadata/signature
    /// section framing plus terminal magic.
    fn framed_manifest(metadata: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        for (magic, section) in [
            (0x71F617D0u32, &[][..]),
            (0x1F4812BE, metadata),
            (0x1B81B817, &[][..]),
        ] {
            out.extend_from_slice(&magic.to_le_bytes());
            out.extend_from_slice(&(section.len() as u32).to_le_bytes());
            out.extend_from_slice(section);
        }
        out.extend_from_slice(&0x32C415ABu32.to_le_bytes());
        out
    }

    fn manifest_zip() -> Vec<u8> {
        zip_bytes(&[("4001_123.manifest", &manifest_bytes(4001, 123))])
    }

    fn mismatch_manifest_zip() -> Vec<u8> {
        // Member name claims gid 999; the embedded identity is 123.
        zip_bytes(&[("4001_999.manifest", &manifest_bytes(4001, 123))])
    }

    fn mixed_manifest_zip() -> Vec<u8> {
        zip_bytes(&[
            ("junk.manifest", b"garbage-garbage-garbage-garbage"),
            ("4001_123.manifest", &manifest_bytes(4001, 123)),
        ])
    }

    fn garbage_manifest_zip() -> Vec<u8> {
        zip_bytes(&[("junk.manifest", b"garbage-garbage-garbage-garbage")])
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
                                        if request.windows(4).any(|w| w == b"\r\n\r\n") {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let request_text = String::from_utf8_lossy(&request).into_owned();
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

    fn lua_has_active_pin(steam: &Path) -> bool {
        let text = fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap_or_default();
        text.lines().any(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("setManifestid(4001")
        })
    }

    #[tokio::test]
    async fn apply_fix_pins_saved_lua_copy_into_stplug_in_and_locks() {
        let (_dir, steam, data) = make_tree();
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "123")]);
        // No stplug-in Lua: `_apply_pins` finds the saved_lua copy and
        // must install it to Steam before the update lock runs.
        fs::remove_file(steam.join("config/stplug-in/400.lua")).ok();
        fs::create_dir_all(data.join("saved_lua")).unwrap();
        fs::write(
            data.join("saved_lua/400.lua"),
            "addappid(400)\n-- setManifestid(4001, \"111\")\n",
        )
        .unwrap();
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
        let ctx = Arc::new(test_ctx(steam.clone(), data.clone()));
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
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        assert!(lua_has_active_pin(&steam), "pins must reach stplug-in");
        let lua = fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap();
        assert!(lua.contains("setManifestid(4001, \"123\")"), "lua: {lua}");
        let lock = crate::update_pins::set_game_allow_update(&steam, "400", false);
        assert!(
            lock.ok && lock.target_found,
            "lock found pinned lua: {lock:?}"
        );
        assert!(
            steam
                .join("config/stplug-in/00_LetUpdate_override.lua")
                .is_file(),
            "update lock override installed"
        );
    }

    #[tokio::test]
    async fn apply_fix_happy_path_extracts_zip_over_game() {
        let (_dir, steam, data) = make_tree();
        // ACF already reports the fix manifests installed, so the
        // manifests stage takes Python's no-differ branch.
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "123")]);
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
        let ctx = Arc::new(test_ctx(steam.clone(), data.clone()));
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
        let start = stages
            .iter()
            .position(|stage| matches!(stage, FixStage::Start { .. }))
            .expect("Start stage");
        let manifests = stages
            .iter()
            .position(|stage| matches!(stage, FixStage::Manifests { .. }))
            .expect("Manifests stage");
        let downloading = stages
            .iter()
            .position(|stage| matches!(stage, FixStage::Downloading { .. }))
            .expect("Downloading stage");
        let extracting = stages
            .iter()
            .position(|stage| matches!(stage, FixStage::Extracting { .. }))
            .expect("Extracting stage");
        let done = stages
            .iter()
            .position(|stage| matches!(stage, FixStage::Done { .. }))
            .expect("Done stage");
        assert!(start < manifests);
        assert!(manifests < downloading);
        assert!(downloading < extracting);
        assert!(extracting < done);
        // Bridge stage messages ride the stages (Task 11b).
        assert!(stages.contains(&FixStage::Start {
            message: "Checking game files".to_string()
        }));
        assert!(stages.contains(&FixStage::Manifests {
            message: "Downloading manifests".to_string()
        }));
        assert!(stages.contains(&FixStage::Extracting {
            message: "Extracting the fix into Game400".to_string()
        }));
        assert!(stages.contains(&FixStage::Done {
            message: "Fix applied to 2 file(s). Start the game from Steam.".to_string()
        }));

        let game = steam.join("steamapps/common/Game400");
        assert_eq!(fs::read(game.join("fix.txt")).unwrap(), b"FIXED");
        assert_eq!(fs::read(game.join("sub/nested.txt")).unwrap(), b"NESTED");
        assert_eq!(fs::read(game.join("existing.txt")).unwrap(), b"KEEP");
        // Pins written and lock applied: an active pin with the fix gid.
        assert!(lua_has_active_pin(&steam));
        let lua = fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap();
        assert!(lua.contains("setManifestid(4001, \"123\")"), "lua: {lua}");
        // Canonical valid manifest published to depotcache + staging.
        assert_eq!(
            fs::read(steam.join("depotcache/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        assert_eq!(
            fs::read(data.join("manifests/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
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
                reason: Reason::Busy,
                message: "Download the game in Steam before applying a fix".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages.contains(&FixStage::WaitingDownload {
                pct: 50.0,
                message: "Steam is working on the game files".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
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
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Extracting { .. }))
        );
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. }))
        );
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
                message: "Download the fix in your browser".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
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
        assert!(
            stages.contains(&FixStage::Cancelled {
                message: "Cancelled".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. }))
        );
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Extracting { .. }))
        );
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
            apply_fix(&spawned_ctx, "400", spawned_cancel, supply_rx, events_tx).await
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
        cancel.cancel();
        let stages = collect(events_rx).await;
        let result = handle.await.unwrap();
        drop(supply_tx);

        assert_eq!(result, Err(FixError::Cancelled));
        assert!(
            stages.contains(&FixStage::DownloadRequired {
                reason: Reason::Busy,
                message: "Download the game in Steam before applying a fix".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::WaitingDownload { .. })),
            "stages: {stages:?}"
        );
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Manifests { .. })),
            "stages: {stages:?}"
        );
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
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        // No manifest URLs: no Manifests stage, no regression wait,
        // and no lock (Python locks only inside `if manifests:`).
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Manifests { .. })),
            "stages: {stages:?}"
        );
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
                        message: "Downloading the fix".to_string(),
                    }
            })
            .count();
        assert_eq!(attempts, 2, "stages: {stages:?}");
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"FIXED"
        );
    }

    #[test]
    fn inspect_manifest_reads_identity_and_rejects_garbage() {
        assert_eq!(
            inspect_manifest(&manifest_bytes(4001, 123)),
            Ok((4001, 123))
        );
        assert!(inspect_manifest(&vec![0u8; 64]).is_err());
        assert!(inspect_manifest(&manifest_bytes(4001, 0)).is_err());
        assert!(inspect_manifest(&manifest_bytes(0, 123)).is_err());
        // Overlong varint: depot 4001 padded with a terminal zero
        // byte (Python "Overlong manifest varint").
        let overlong = framed_manifest(&[0x08, 0xA1, 0x9F, 0x00, 0x10, 0x7B]);
        assert_eq!(
            inspect_manifest(&overlong),
            Err("Overlong manifest varint".to_string())
        );
    }

    #[tokio::test]
    async fn apply_fix_differing_manifests_publishes_pins_and_waits_for_gids() {
        let (_dir, steam, data) = make_tree();
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "999")]);
        fs::write(
            steam.join("config/stplug-in/400.lua"),
            "addappid(400)\naddappid(4001,1,\"key\")\n-- setManifestid(4001, \"111\")\n",
        )
        .unwrap();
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
        let ctx = Arc::new(test_ctx(steam.clone(), data.clone()));
        // Steam downloads onto the fix manifests: flip only the gid
        // in the ACF (string replace, so the cleared error counters
        // survive for the assertion below).
        let flip_root = steam.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(250)).await;
            let acf = flip_root.join("steamapps/appmanifest_400.acf");
            let text = fs::read_to_string(&acf).unwrap();
            let text = text.replace("\"manifest\"\t\t\"999\"", "\"manifest\"\t\t\"123\"");
            fs::write(&acf, text).unwrap();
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
        assert!(stages.contains(&FixStage::Manifests {
            message: "Installing the manifests this fix needs".to_string()
        }));
        assert!(
            stages.iter().any(|stage| matches!(
                stage,
                FixStage::DownloadRequired { message, .. }
                    if message == "Download the game again in Steam so the fixed files match"
            )),
            "stages: {stages:?}"
        );
        assert!(
            stages.iter().any(|stage| matches!(
                stage,
                FixStage::WaitingDownload { message, .. }
                    if message == "Steam is fetching the new manifests"
            )),
            "stages: {stages:?}"
        );
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        // Canonical publish to depotcache + staging.
        assert_eq!(
            fs::read(steam.join("depotcache/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        assert_eq!(
            fs::read(data.join("manifests/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        // Pins written (old commented pin dropped, fix pin inserted
        // right after the keyed addappid line) and the update lock
        // applied afterwards.
        let lua = fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap();
        let lua_lines: Vec<&str> = lua.lines().collect();
        assert_eq!(
            lua_lines,
            vec![
                "addappid(400)",
                "addappid(4001,1,\"key\")",
                "setManifestid(4001, \"123\")"
            ]
        );
        assert!(
            steam
                .join("config/stplug-in/00_LetUpdate_override.lua")
                .is_file()
        );
        // ACF error state was cleared before the expect wait.
        let acf = fs::read_to_string(steam.join("steamapps/appmanifest_400.acf")).unwrap();
        assert!(acf.contains("\"BytesToDownload\"\t\t\"0\""), "acf: {acf}");
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"FIXED"
        );
    }

    #[tokio::test]
    async fn apply_fix_matching_manifests_skips_install_and_expect_wait() {
        let (_dir, steam, data) = make_tree();
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "123")]);
        // Depotcache already holds the valid canonical manifest.
        fs::write(
            steam.join("depotcache/4001_123.manifest"),
            manifest_bytes(4001, 123),
        )
        .unwrap();
        let depotcache_mtime = fs::metadata(steam.join("depotcache/4001_123.manifest"))
            .unwrap()
            .modified()
            .unwrap();
        std::thread::sleep(Duration::from_millis(20));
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
        let ctx = Arc::new(test_ctx(steam.clone(), data.clone()));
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
        // No differ branch: no manifests download_required, no
        // "Installing..." stage message.
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::DownloadRequired { .. })),
            "stages: {stages:?}"
        );
        assert!(!stages.contains(&FixStage::Manifests {
            message: "Installing the manifests this fix needs".to_string()
        }));
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        // Depotcache target untouched — already valid, so publish
        // is a no-op (content and mtime unchanged); staging got its
        // canonical copy; pins end active with the fix gid.
        assert_eq!(
            fs::read(steam.join("depotcache/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        assert_eq!(
            fs::metadata(steam.join("depotcache/4001_123.manifest"))
                .unwrap()
                .modified()
                .unwrap(),
            depotcache_mtime
        );
        assert_eq!(
            fs::read(data.join("manifests/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        // Exact Lua sequence: commented pin dropped, fix pin appended
        // (no keyed addappid line to insert after in this fixture).
        let lua = fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap();
        let lua_lines: Vec<&str> = lua.lines().collect();
        assert_eq!(
            lua_lines,
            vec!["addappid(400)", "setManifestid(4001, \"123\")"]
        );
    }

    #[tokio::test]
    async fn apply_fix_mismatched_member_name_collects_by_embedded_identity() {
        let (_dir, steam, data) = make_tree();
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "123")]);
        write_game_lua(&steam);
        seed_game_files(&steam);
        // Member is named 4001_999.manifest but embeds gid 123:
        // Python keys it by embedded identity and publishes it
        // canonically as 4001_123.manifest.
        let server = TestServer::start(fix_zip(), mismatch_manifest_zip(), Arc::new(|| {}));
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
        let ctx = Arc::new(test_ctx(steam.clone(), data.clone()));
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
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Error { .. })),
            "stages: {stages:?}"
        );
        assert_eq!(
            fs::read(steam.join("depotcache/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        assert!(!steam.join("depotcache/4001_999.manifest").exists());
        assert_eq!(
            fs::read(data.join("manifests/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"FIXED"
        );
    }

    #[tokio::test]
    async fn apply_fix_garbage_member_alongside_valid_does_not_abort() {
        let (_dir, steam, data) = make_tree();
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "123")]);
        write_game_lua(&steam);
        seed_game_files(&steam);
        let server = TestServer::start(fix_zip(), mixed_manifest_zip(), Arc::new(|| {}));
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
        let ctx = Arc::new(test_ctx(steam.clone(), data.clone()));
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
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        // The garbage member was skipped; the valid one published.
        assert_eq!(
            fs::read(steam.join("depotcache/4001_123.manifest")).unwrap(),
            manifest_bytes(4001, 123)
        );
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"FIXED"
        );
    }

    #[tokio::test]
    async fn apply_fix_all_manifest_members_invalid_skips_manifests_handling() {
        let (_dir, steam, data) = make_tree();
        write_acf(&steam, READY_FLAGS, 100, 100);
        write_game_lua(&steam);
        seed_game_files(&steam);
        let lua_before = fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap();
        let server = TestServer::start(fix_zip(), garbage_manifest_zip(), Arc::new(|| {}));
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

        // Every member failed inspect, so the collected set is empty
        // and Python's no-manifests path runs: the fix still applies,
        // but no pins are written and no lock is taken.
        assert!(result.is_ok(), "apply_fix failed: {result:?}");
        assert!(
            stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Done { .. })),
            "stages: {stages:?}"
        );
        assert!(!stages.contains(&FixStage::Manifests {
            message: "Installing the manifests this fix needs".to_string()
        }));
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"FIXED"
        );
        assert_eq!(
            fs::read_to_string(steam.join("config/stplug-in/400.lua")).unwrap(),
            lua_before
        );
        assert!(
            !steam
                .join("config/stplug-in/00_LetUpdate_override.lua")
                .exists()
        );
        assert!(!steam.join("depotcache/4001_123.manifest").exists());
    }

    #[tokio::test]
    async fn apply_fix_expect_wait_timeout_errors_without_extracting() {
        let (_dir, steam, data) = make_tree();
        write_acf_depots(&steam, READY_FLAGS, 100, 100, &[("4001", "999")]);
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

        assert_eq!(result, Err(FixError::Timeout));
        assert!(
            stages.contains(&FixStage::Error {
                message: "Steam never finished downloading the new manifests".to_string()
            }),
            "stages: {stages:?}"
        );
        assert!(
            stages.iter().any(|stage| matches!(
                stage,
                FixStage::WaitingDownload { message, .. }
                    if message == "Steam is fetching the new manifests"
            )),
            "stages: {stages:?}"
        );
        assert!(
            !stages
                .iter()
                .any(|stage| matches!(stage, FixStage::Extracting { .. }))
        );
        assert_eq!(
            fs::read(steam.join("steamapps/common/Game400/fix.txt")).unwrap(),
            b"OLD"
        );
        // Differ-branch pins were written before the wait (Python
        // `_apply_pins` placement), but the lock after the wait was
        // never reached.
        assert!(lua_has_active_pin(&steam));
        assert!(
            !steam
                .join("config/stplug-in/00_LetUpdate_override.lua")
                .exists()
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
