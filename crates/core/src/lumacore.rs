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

//! LumaCore version check, installation, and pattern-cache prewarm.
//!
//! Transliterates `sff/lumacore/lumacore_setup.py`
//! (`check_for_lumacore_update`, `get_installed_lumacore_version`,
//! `remember_installed_lumacore_version`, `install_lumacore`,
//! `prewarm_pattern_cache_if_missing` / `_prewarm_lumacore_patterns`).
//! The legacy GreenLuma removal lists live in that module
//! (`_GL_ROOT_FILES`, `_GL_BIN_FILES`, `_GL_ROOT_DIRS`,
//! `_LC_RESET_FILES`) and are copied verbatim below.
//!
//! Progress strings mirror Python's `_progress` calls: every message is
//! logged at info level, then forwarded to the caller's closure.
//!
//! `PrewarmOutcome.absent` records only labels the pattern tree
//! answered 404 for, exactly like Python; a missing Steam binary just
//! clears `complete`.

use crate::settings::{Settings, keys};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const RELEASE_API: &str = "https://api.github.com/repos/drappula/LumaCore/releases/latest";
const PATTERN_REPO_RAW: &str =
    "https://raw.githubusercontent.com/michelegoku3/MigoReleases/pattern";

const LC_DLLS: [&str; 3] = ["xinput1_4.dll", "LumaCore.dll", "LumaCorePayload.dll"];

const GL_MARKER: &str = ".steamidra_gl_cleaned";
const LEGACY_MARKER_DIR: &str = "lumacore";
const LEGACY_MARKER_NAME: &str = ".gl_cleaned";

const GL_ROOT_FILES: [&str; 9] = [
    "GreenLuma_2024_x64.dll",
    "GreenLuma_2024_x86.dll",
    "GreenLuma_2025_x64.dll",
    "GreenLuma_2025_x86.dll",
    "GreenLuma.dll",
    "GreenLumaSettings_2025.exe",
    "DLLInjector.exe",
    "DLLInjector.ini",
    "SteamKillInject.exe",
];

const GL_BIN_FILES: [&str; 1] = ["x86launcher.exe"];

const GL_ROOT_DIRS: [&str; 2] = ["AppList", "GreenLuma2025_Files"];

const LC_RESET_FILES: [(&str, &str); 5] = [
    // dwmapi.dll is legacy cleanup only: removed when found, never installed.
    ("", "dwmapi.dll"),
    ("", "xinput1_4.dll"),
    ("", "LumaCore.dll"),
    ("", "LumaCorePayload.dll"),
    ("bin", "lcoverlay.dll"),
];

/// Six hours between remote version probes, as in Python.
const VERSION_CHECK_INTERVAL_SECS: f64 = 6.0 * 60.0 * 60.0;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Where a [`LcStatus`] answer came from, mirroring Python's `source`
/// values in `check_for_lumacore_update`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckSource {
    /// This call fetched the latest tag from GitHub.
    Remote,
    /// The cached tag was reused (fresh cache, or a failed fetch
    /// falling back to whatever was already cached).
    Cache,
}

impl CheckSource {
    /// The Python string value (`"remote"` / `"cache"`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Remote => "remote",
            Self::Cache => "cache",
        }
    }
}

/// Result of [`check_update`] / [`check_update_forced`]; mirrors the dict
/// returned by Python's `check_for_lumacore_update` (empty versions
/// become `None`).
#[derive(Debug, Clone)]
pub struct LcStatus {
    pub installed: Option<String>,
    pub latest: Option<String>,
    pub update_available: bool,
    /// Unix timestamp of the network probe, or of the cache hit
    /// (`lumacore_last_check`) when the answer came from cache.
    pub checked_at: f64,
    pub source: CheckSource,
}

/// Errors returned by [`install`]. Python's `install_lumacore` returns
/// `(success, message)` pairs; the message strings are preserved verbatim.
#[derive(Debug)]
pub enum LumacoreError {
    Message(String),
    Io(std::io::Error),
}

impl std::fmt::Display for LumacoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(msg) => write!(f, "{msg}"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for LumacoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Message(_) => None,
            Self::Io(err) => Some(err),
        }
    }
}

impl From<std::io::Error> for LumacoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<String> for LumacoreError {
    fn from(msg: String) -> Self {
        Self::Message(msg)
    }
}

/// Outcome of [`prewarm_pattern_cache`], mirroring Python's
/// `(complete, wrote, absent)` tuple.
pub struct PrewarmOutcome {
    pub complete: bool,
    pub wrote: usize,
    pub absent: Vec<String>,
}

fn report(progress: &(dyn Fn(String) + Sync), msg: String) {
    tracing::info!("{msg}");
    progress(msg);
}

fn report_opt(progress: Option<&(dyn Fn(String) + Sync)>, msg: String) {
    tracing::info!("{msg}");
    if let Some(progress) = progress {
        progress(msg);
    }
}

// ── Version handling ────────────────────────────────────────────────────

/// Mirror of Python's `_normalise_lc_version`: trim, drop a leading
/// "LumaCore" label, uppercase the leading V.
fn normalise_version(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let mut token = raw.trim().to_string();
    // Probe with `get(..8)`, never slicing directly: byte index 8 can
    // fall inside a multibyte character (Python indexes by code point
    // and simply does not match the label there). On `None` the token
    // falls through unmodified, as in Python.
    if token
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("lumacore"))
    {
        if let Some(rest) = token.get(8..) {
            token = rest.trim().to_string();
        }
    }
    if token.starts_with('v') || token.starts_with('V') {
        token = format!("V{}", &token[1..]);
    }
    token
}

/// Mirror of Python's `_lc_version_parts`: digits-and-dots versions split
/// into integers; anything else is unrecognised (empty). Manual
/// equivalent of the `V?[0-9]+(?:\.[0-9]+)*` fullmatch.
fn version_parts(raw: &str) -> Vec<u64> {
    let version = normalise_version(raw);
    if version.is_empty() {
        return Vec::new();
    }
    let digits = version.strip_prefix('V').unwrap_or(&version);
    let mut parts = Vec::new();
    for part in digits.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            tracing::debug!("Unrecognised LumaCore version: {raw:?}");
            return Vec::new();
        }
        // Saturate on overflow; real tags ("V37") are tiny, and Python's
        // arbitrary-precision ints only matter for absurd inputs.
        parts.push(part.parse::<u64>().unwrap_or(u64::MAX));
    }
    parts
}

fn update_is_available(installed: &str, latest: &str) -> bool {
    let mut installed_parts = version_parts(installed);
    let mut latest_parts = version_parts(latest);
    if installed_parts.is_empty() || latest_parts.is_empty() {
        return false;
    }
    let width = installed_parts.len().max(latest_parts.len());
    installed_parts.resize(width, 0);
    latest_parts.resize(width, 0);
    installed_parts < latest_parts
}

fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn parse_last_check(settings: &Settings) -> f64 {
    use rmpv::Value;
    match settings.raw_get(keys::LUMACORE_LAST_CHECK) {
        Some(Value::String(s)) => match s.as_str().and_then(|t| t.parse::<f64>().ok()) {
            Some(value) => value,
            None => {
                tracing::debug!(
                    "LumaCore last-check timestamp {s:?} unparseable; treating as never checked"
                );
                0.0
            }
        },
        Some(Value::Integer(i)) => i.as_f64().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Mirror of Python's `get_installed_lumacore_version`: the cached
/// setting wins only while every installed DLL is still on disk;
/// otherwise fall back to LumaCore's own `status.json`.
fn get_installed_version(settings: &Settings, steam_path: Option<&Path>) -> String {
    let Some(steam_path) = steam_path else {
        return String::new();
    };
    for dll in LC_DLLS {
        if !steam_path.join(dll).is_file() {
            return String::new();
        }
    }
    if let Some(saved) = settings.get_string(keys::LUMACORE_INSTALLED_VERSION) {
        if !saved.is_empty() {
            return normalise_version(&saved);
        }
    }
    let status_path = steam_path.join("lumacore/status.json");
    match std::fs::read_to_string(&status_path) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(payload) => {
                if let Some(version) = payload
                    .get("lumacore_version")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    return normalise_version(version);
                }
                tracing::debug!(
                    "LumaCore status.json at {} carries no lumacore_version",
                    status_path.display()
                );
            }
            Err(err) => {
                tracing::debug!(
                    "LumaCore status.json at {} unparseable: {err}",
                    status_path.display()
                );
            }
        },
        // DLLs present without a status.json is a normal install shape.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::debug!(
                "could not read LumaCore status.json {}: {err}",
                status_path.display()
            );
        }
    }
    String::new()
}

async fn fetch_latest_release_tag(timeout_secs: u64) -> Option<String> {
    let fetched = fetch_latest_release_tag_inner(timeout_secs).await;
    if fetched.is_none() {
        tracing::debug!("LumaCore release tag fetch failed");
    }
    fetched
}

async fn fetch_latest_release_tag_inner(timeout_secs: u64) -> Option<String> {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            tracing::debug!("LumaCore release-tag HTTP client failed to build: {err}");
            return None;
        }
    };
    let response = match client
        .get(RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("LumaCore release-tag request failed: {err}");
            return None;
        }
    };
    let payload: serde_json::Value = match response.error_for_status() {
        Ok(response) => match response.json().await {
            Ok(payload) => payload,
            Err(err) => {
                tracing::debug!("LumaCore release-tag payload not JSON: {err}");
                return None;
            }
        },
        Err(err) => {
            tracing::debug!("LumaCore release-tag request not successful: {err}");
            return None;
        }
    };
    let tag = release_tag(&payload);
    (!tag.is_empty()).then_some(tag)
}

/// Compare the installed LumaCore version against the latest GitHub
/// release, honouring the 6-hour cache cooldown exactly like Python's
/// `check_for_lumacore_update` (with `force=False`). Equivalent to
/// `check_update_forced(settings, false)`; kept as the default entry
/// point. Successful remote probes persist `lumacore_latest_version` /
/// `lumacore_last_check` and save the settings file, mirroring Python's
/// `set_setting`.
pub async fn check_update(settings: &mut Settings) -> LcStatus {
    check_update_forced(settings, false).await
}

/// [`check_update`] with Python's `force` parameter: when `force` is
/// true the 6-hour cache cooldown is bypassed and GitHub is probed
/// again (a failed probe still falls back to the cached tag, with
/// `source = Cache` and the old `checked_at`).
pub async fn check_update_forced(settings: &mut Settings, force: bool) -> LcStatus {
    let steam_path = settings.steam_path();
    let installed = get_installed_version(settings, steam_path.as_deref());
    let cached_latest = normalise_version(
        settings
            .get_string(keys::LUMACORE_LATEST_VERSION)
            .as_deref()
            .unwrap_or(""),
    );
    let last_check = parse_last_check(settings);
    let now = now_unix_secs();

    let use_cache =
        !force && !cached_latest.is_empty() && (now - last_check) < VERSION_CHECK_INTERVAL_SECS;
    let (latest, checked_at, source) = if use_cache {
        (cached_latest, last_check, CheckSource::Cache)
    } else {
        match fetch_latest_release_tag(10).await {
            Some(fetched) => {
                settings.set_string(keys::LUMACORE_LATEST_VERSION, &fetched);
                settings.set_string(keys::LUMACORE_LAST_CHECK, &format!("{now}"));
                if let Err(err) = settings.save() {
                    tracing::warn!("Failed to save LumaCore version check in settings: {err}");
                }
                (fetched, now, CheckSource::Remote)
            }
            None => (cached_latest, last_check, CheckSource::Cache),
        }
    };

    let update_available = update_is_available(&installed, &latest);
    tracing::debug!(
        "LumaCore version check: installed={installed} latest={latest} update_available={update_available} source={}",
        source.as_str()
    );
    LcStatus {
        installed: (!installed.is_empty()).then_some(installed),
        latest: (!latest.is_empty()).then_some(latest),
        update_available,
        checked_at,
        source,
    }
}

// ── Steam process handling ──────────────────────────────────────────────

#[cfg(windows)]
fn steam_running() -> bool {
    use std::os::windows::process::CommandExt;
    match std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq steam.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .to_lowercase()
            .contains("steam.exe"),
        Err(err) => {
            tracing::debug!("steam_running probe (tasklist) failed: {err}");
            false
        }
    }
}

#[cfg(not(windows))]
fn steam_running() -> bool {
    false
}

/// Mirror of the Steam-close block at the top of `install_lumacore`:
/// `taskkill /F /IM steam.exe` (10 s timeout, as in `SteamProcess.kill`),
/// poll up to 30 s, then a 3 s settle.
fn close_steam(progress: &(dyn Fn(String) + Sync)) -> Result<(), LumacoreError> {
    if !steam_running() {
        return Ok(());
    }
    report(progress, "Closing Steam...".to_string());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/F", "/IM", "steam.exe"])
            .creation_flags(CREATE_NO_WINDOW);
        // Mirror `SteamProcess.kill()`: 10 s timeout, and every failure
        // (non-zero exit other than 128 "not found", timeout, spawn
        // error) falls through to the 30 s poll below — the poll, not
        // taskkill's exit status, decides success.
        match run_with_timeout(cmd, Duration::from_secs(10)) {
            Ok(output) if matches!(output.code, Some(0) | Some(128)) => {}
            Ok(output) => {
                tracing::debug!(
                    "taskkill exited with {:?}; polling for Steam to exit",
                    output.code
                );
            }
            Err(CmdError::Timeout) => {
                tracing::debug!("taskkill timed out; polling for Steam to exit");
            }
            Err(CmdError::Io(err)) => {
                tracing::debug!("taskkill failed: {err}; polling for Steam to exit");
            }
        }
    }
    let mut waited = 0.0f64;
    while steam_running() && waited < 30.0 {
        std::thread::sleep(Duration::from_millis(500));
        waited += 0.5;
    }
    if steam_running() {
        let msg = "Steam is still running after 30 seconds. Close it manually and try again.";
        report(progress, msg.to_string());
        tracing::error!("{msg}");
        return Err(LumacoreError::Message(msg.to_string()));
    }
    std::thread::sleep(Duration::from_secs(3));
    report(progress, "Steam closed.".to_string());
    Ok(())
}

// ── Legacy GreenLuma cleanup ────────────────────────────────────────────

fn gl_marker_path(steam_path: &Path) -> PathBuf {
    steam_path.join(GL_MARKER)
}

fn migrate_legacy_marker(steam_path: &Path, progress: &(dyn Fn(String) + Sync)) {
    let legacy = steam_path.join(LEGACY_MARKER_DIR).join(LEGACY_MARKER_NAME);
    if !legacy.is_file() {
        return;
    }
    let new_marker = gl_marker_path(steam_path);
    let migrated = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&new_marker)
        .and_then(|_| std::fs::remove_file(&legacy));
    match migrated {
        Ok(()) => report(
            progress,
            "Migrated legacy GL-cleanup marker out of lumacore/.".to_string(),
        ),
        Err(err) => {
            report(progress, format!("Could not migrate legacy marker: {err}"));
            return;
        }
    }
    let legacy_dir = steam_path.join(LEGACY_MARKER_DIR);
    let empty = legacy_dir.is_dir()
        && std::fs::read_dir(&legacy_dir).is_ok_and(|mut entries| entries.next().is_none());
    if empty {
        match std::fs::remove_dir(&legacy_dir) {
            Ok(()) => report(
                progress,
                "Removed empty legacy lumacore/ folder.".to_string(),
            ),
            Err(err) => {
                tracing::debug!(
                    "could not remove empty legacy lumacore/ dir {}: {err}",
                    legacy_dir.display()
                );
            }
        }
    }
}

fn run_gl_cleanup(steam_path: &Path, progress: &(dyn Fn(String) + Sync)) {
    report(progress, "Removing GreenLuma files...".to_string());

    for name in GL_ROOT_FILES {
        let target = steam_path.join(name);
        if target.exists() {
            match std::fs::remove_file(&target) {
                Ok(()) => report(progress, format!("Removed {name}")),
                Err(err) => report(progress, format!("Could not remove {name}: {err}")),
            }
        }
    }

    let bin_dir = steam_path.join("bin");
    for name in GL_BIN_FILES {
        let target = bin_dir.join(name);
        if target.exists() {
            match std::fs::remove_file(&target) {
                Ok(()) => report(progress, format!("Removed bin/{name}")),
                Err(err) => report(progress, format!("Could not remove bin/{name}: {err}")),
            }
        }
    }

    for name in GL_ROOT_DIRS {
        let target = steam_path.join(name);
        if target.is_dir() {
            match std::fs::remove_dir_all(&target) {
                Ok(()) => report(progress, format!("Removed folder {name}/")),
                Err(err) => report(progress, format!("Could not remove folder {name}/: {err}")),
            }
        }
    }
}

fn reset_lumacore_files(steam_path: &Path, progress: &(dyn Fn(String) + Sync)) {
    for (subdir, name) in LC_RESET_FILES {
        let target = if subdir.is_empty() {
            steam_path.join(name)
        } else {
            steam_path.join(subdir).join(name)
        };
        if target.exists() {
            let label = if subdir.is_empty() {
                name.to_string()
            } else {
                format!("{subdir}/{name}")
            };
            match std::fs::remove_file(&target) {
                Ok(()) => report(progress, format!("Removed old {label}")),
                Err(err) => report(progress, format!("Could not remove {label}: {err}")),
            }
        }
    }
}

// ── Pattern cache prewarm ───────────────────────────────────────────────

fn sha256_file(path: &Path) -> std::io::Result<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn looks_like_pattern_toml(body: &str, subdir: &str) -> bool {
    if body.len() < 16 || body.len() > 1024 * 1024 {
        return false;
    }
    if subdir == "steamclientipc" {
        return body.contains("interface_id") && body.contains("funcHash");
    }
    body.contains("rva") && body.contains("sig")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PatternFetch {
    Body(String),
    /// 404: the pattern tree has nothing for this Steam build.
    Absent,
    /// Network/server trouble (not proof the build is unsupported).
    Error,
}

/// Pure status/body classification shared by every pattern source,
/// mirroring the outcome mapping of Python's `_download_pattern_body`:
/// 404 → `Absent`, 200 with a body that passes
/// [`looks_like_pattern_toml`] → `Body`, everything else → `Error`.
fn pattern_fetch_from_status(status: u16, body: &str, subdir: &str) -> PatternFetch {
    match status {
        404 => PatternFetch::Absent,
        200 if looks_like_pattern_toml(body, subdir) => PatternFetch::Body(body.to_string()),
        _ => PatternFetch::Error,
    }
}

/// Seam between the prewarm core and the pattern-tree transport. The
/// production implementation ([`UreqPatternSource`]) keeps today's
/// sync `ureq` GET; tests substitute a programmable fake so the
/// ready/404/error/write-failure matrix runs without network. A
/// future transport swap (e.g. `reqwest::blocking`) changes only the
/// implementation behind this trait, not the prewarm logic.
trait PatternSource: Send + Sync {
    fn fetch(&self, subdir: &str, sha: &str, remote_dir: &str) -> PatternFetch;
}

/// Production pattern source: the sync `ureq` path, unchanged.
struct UreqPatternSource;

impl PatternSource for UreqPatternSource {
    fn fetch(&self, subdir: &str, sha: &str, remote_dir: &str) -> PatternFetch {
        if remote_dir.is_empty() {
            tracing::debug!("pattern fetch for {subdir}: no remote dir configured");
            return PatternFetch::Error;
        }
        let url = format!("{PATTERN_REPO_RAW}/{remote_dir}/{sha}.toml");
        let response = ureq::get(&url)
            .set("Cache-Control", "no-cache")
            .set("Accept", "text/plain,*/*")
            .timeout(Duration::from_secs(10))
            .call();
        match response {
            Ok(response) => {
                let status = response.status();
                let mut bytes = Vec::new();
                if let Err(err) = response.into_reader().read_to_end(&mut bytes) {
                    tracing::debug!("pattern fetch for {subdir} body read failed: {err}");
                    return PatternFetch::Error;
                }
                match String::from_utf8(bytes) {
                    Ok(body) => {
                        let result = pattern_fetch_from_status(status, &body, subdir);
                        if result == PatternFetch::Error {
                            tracing::debug!(
                                "pattern fetch for {subdir} answered {status} \
                                 without a usable pattern body"
                            );
                        }
                        result
                    }
                    Err(err) => {
                        tracing::debug!("pattern fetch for {subdir} body is not UTF-8: {err}");
                        PatternFetch::Error
                    }
                }
            }
            Err(ureq::Error::Status(404, _)) => PatternFetch::Absent,
            Err(err) => {
                tracing::debug!("pattern fetch for {subdir} failed: {err}");
                PatternFetch::Error
            }
        }
    }
}

fn write_pattern_cache(target: &Path, body: &str) -> std::io::Result<()> {
    crate::fs_atomic::write_atomic(target, body.as_bytes())
}

/// Mirror of `_prewarm_lumacore_patterns`: best-effort cache fill,
/// returning `(all_ready, files_written, labels_with_no_pattern)`.
/// The transport is the injected [`PatternSource`] (production:
/// [`UreqPatternSource`]; tests: a fake).
fn prewarm_core(
    steam_path: &Path,
    progress: Option<&(dyn Fn(String) + Sync)>,
    src: &dyn PatternSource,
) -> PrewarmOutcome {
    // (label, binary, local subdir, remote folder)
    let jobs: [(&str, &str, &str, &str); 3] = [
        ("steamclient", "steamclient64.dll", "", "steamclient"),
        ("steamui", "steamui.dll", "", "steamui"),
        (
            "steamclient IPC",
            "steamclient64.dll",
            "steamclientipc",
            "steamclientipc",
        ),
    ];
    let cache_root = steam_path.join("lumacore/pattern");
    let mut complete = true;
    let mut wrote = 0usize;
    let mut absent: Vec<String> = Vec::new();

    for (label, binary_name, subdir, remote_dir) in jobs {
        let binary_path = steam_path.join(binary_name);
        if !binary_path.is_file() {
            report_opt(
                progress,
                format!("Pattern cache skipped for {label}: Steam DLL not found."),
            );
            complete = false;
            continue;
        }
        let sha = match sha256_file(&binary_path) {
            Ok(sha) => sha,
            Err(err) => {
                report_opt(
                    progress,
                    format!("Pattern cache skipped for {label}: {err}"),
                );
                complete = false;
                continue;
            }
        };

        let target_dir = if subdir.is_empty() {
            cache_root.clone()
        } else {
            cache_root.join(subdir)
        };
        let target = target_dir.join(format!("{sha}.toml"));
        let ready = target.is_file()
            && std::fs::metadata(&target)
                .map(|m| m.len() > 0)
                .unwrap_or(false);
        if ready {
            report_opt(progress, format!("Pattern cache ready for {label}."));
            continue;
        }

        match src.fetch(subdir, &sha, remote_dir) {
            PatternFetch::Body(body) => match write_pattern_cache(&target, &body) {
                Ok(()) => {
                    wrote += 1;
                    report_opt(progress, format!("Pattern cache prewarmed for {label}."));
                }
                Err(err) => {
                    report_opt(
                        progress,
                        format!("Pattern cache write failed for {label}: {err}"),
                    );
                    complete = false;
                }
            },
            PatternFetch::Absent => {
                absent.push(label.to_string());
                report_opt(
                    progress,
                    format!("Pattern cache prewarm missed for {label}."),
                );
                complete = false;
            }
            PatternFetch::Error => {
                report_opt(
                    progress,
                    format!("Pattern cache prewarm missed for {label}."),
                );
                complete = false;
            }
        }
    }

    PrewarmOutcome {
        complete,
        wrote,
        absent,
    }
}

/// Run at app startup — fill missing LumaCore pattern TOMLs for the
/// current Steam client build if LumaCore is installed. No-op otherwise.
/// Mirror of `prewarm_pattern_cache_if_missing`.
pub fn prewarm_pattern_cache(steam_path: &Path) -> PrewarmOutcome {
    let installed =
        steam_path.join("LumaCore.dll").is_file() || steam_path.join("xinput1_4.dll").is_file();
    if !installed {
        tracing::debug!(
            "pattern prewarm skipped: LumaCore not installed under {}",
            steam_path.display()
        );
        return PrewarmOutcome {
            complete: true,
            wrote: 0,
            absent: Vec::new(),
        };
    }
    tracing::debug!(
        "pattern prewarm starting for Steam under {}",
        steam_path.display()
    );
    let outcome = prewarm_core(steam_path, None, &UreqPatternSource);
    tracing::debug!(
        "pattern prewarm done (complete={}, wrote={}, absent={:?})",
        outcome.complete,
        outcome.wrote,
        outcome.absent
    );
    outcome
}

// ── Release download and extraction ─────────────────────────────────────

/// Which LumaCore build flavour [`install`] fetches, mirroring
/// Python's `install_lumacore(variant=...)` / `_fetch_release_asset`
/// parameter. Python has no separate debug build-from-source path:
/// the variant only changes asset selection (debug.zip/debug.rar
/// first), and every other install step is identical — so variant
/// selection is the whole debug behaviour here too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LcVariant {
    Release,
    Debug,
}

impl LcVariant {
    fn asset_token(&self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Debug => "debug",
        }
    }
}

struct ReleaseAsset {
    url: String,
    name: String,
}

/// One `/releases/latest` payload, reduced to what install needs: the
/// (normalised) release tag to remember afterwards and the asset to
/// download. Fetched once for both, so the remembered version is
/// always the downloaded asset's release.
struct ReleaseInfo {
    tag: String,
    asset: ReleaseAsset,
}

/// Extract the release version from a GitHub release payload,
/// mirroring Python's `_fetch_latest_release_tag` tail:
/// `payload.get("tag_name") or payload.get("name") or ""`, normalised
/// with [`normalise_version`]. An empty `tag_name` falls through to
/// the release `name`, like a missing one. Returns `""` when neither
/// yields a version.
fn release_tag(payload: &serde_json::Value) -> String {
    let raw = payload
        .get("tag_name")
        .and_then(|v| v.as_str())
        .filter(|tag| !tag.is_empty())
        .or_else(|| payload.get("name").and_then(|v| v.as_str()))
        .unwrap_or("");
    normalise_version(raw)
}

/// Pick the download asset from a GitHub release payload, mirroring
/// Python's `_fetch_release_asset` tiers for the given variant:
/// exact `{variant}.zip`, then `{variant}.rar`, then any `.zip` whose
/// name starts with the variant token, then any `.zip` that is not a
/// source-code archive. All matching is case-insensitive; the
/// asset's original name/URL are preserved.
fn select_release_asset(payload: &serde_json::Value, variant: LcVariant) -> Option<ReleaseAsset> {
    let token = variant.asset_token();
    let tag = payload
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("?");
    let assets = payload.get("assets").and_then(|v| v.as_array())?;
    let asset_name = |asset: &serde_json::Value| {
        asset
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let asset_url = |asset: &serde_json::Value| {
        asset
            .get("browser_download_url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let found = |asset: &serde_json::Value| ReleaseAsset {
        url: asset_url(asset),
        name: asset_name(asset),
    };

    for priority_name in [format!("{token}.zip"), format!("{token}.rar")] {
        for asset in assets {
            let name = asset_name(asset);
            if name.to_lowercase() == priority_name {
                tracing::debug!("LumaCore release asset: {name} (tag={tag})");
                return Some(found(asset));
            }
        }
    }
    for asset in assets {
        let name = asset_name(asset);
        let lower = name.to_lowercase();
        if lower.ends_with(".zip") && lower.starts_with(token) {
            tracing::debug!("LumaCore release asset (loose match): {name} (tag={tag})");
            return Some(found(asset));
        }
    }
    for asset in assets {
        let name = asset_name(asset);
        let lower = name.to_lowercase();
        if lower.ends_with(".zip") && !lower.contains("source code") {
            tracing::debug!("LumaCore release asset (fallback): {name} (tag={tag})");
            return Some(found(asset));
        }
    }
    tracing::debug!(
        "LumaCore release carries no matching asset for variant {variant:?} (tag={tag})"
    );
    None
}

/// Mirror of `_fetch_release_asset(variant=...)` plus the tag carry:
/// a single GET of `/releases/latest` yields both the asset to
/// download and the [`release_tag`] to remember after installing.
async fn fetch_release_asset(variant: LcVariant) -> Option<ReleaseInfo> {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(err) => {
            tracing::debug!("LumaCore release HTTP client failed to build: {err}");
            return None;
        }
    };
    let response = match client
        .get(RELEASE_API)
        .header("Accept", "application/vnd.github+json")
        .header("Cache-Control", "no-cache")
        .send()
        .await
    {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("LumaCore release request failed: {err}");
            return None;
        }
    };
    let payload: serde_json::Value = match response.error_for_status() {
        Ok(response) => match response.json().await {
            Ok(payload) => payload,
            Err(err) => {
                tracing::debug!("LumaCore release payload not JSON: {err}");
                return None;
            }
        },
        Err(err) => {
            tracing::debug!("LumaCore release request not successful: {err}");
            return None;
        }
    };
    let asset = select_release_asset(&payload, variant)?;
    Some(ReleaseInfo {
        tag: release_tag(&payload),
        asset,
    })
}

async fn download_to_file(
    url: &str,
    dest: &Path,
    progress: &(dyn Fn(String) + Sync),
) -> Result<(), LumacoreError> {
    tracing::debug!("LumaCore download starting: {} -> {}", url, dest.display());
    fn failed(msg: String) -> LumacoreError {
        LumacoreError::Message(format!("Download failed: {msg}"))
    }
    let client = reqwest::Client::builder()
        .build()
        .map_err(|err| failed(err.to_string()))?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|err| failed(err.to_string()))?;
    response = response
        .error_for_status()
        .map_err(|err| failed(err.to_string()))?;
    let total = response.content_length().unwrap_or(0);
    let mut file = std::fs::File::create(dest).map_err(|err| failed(err.to_string()))?;
    let mut downloaded: u64 = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| failed(err.to_string()))?
    {
        file.write_all(&chunk)
            .map_err(|err| failed(err.to_string()))?;
        downloaded += chunk.len() as u64;
        if total > 0 {
            report(
                progress,
                format!("Downloading... {}%", downloaded * 100 / total),
            );
        }
    }
    file.flush().map_err(|err| failed(err.to_string()))?;
    Ok(())
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(prefix: &str) -> std::io::Result<PathBuf> {
    for _ in 0..16 {
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "{prefix}{}.{}.{counter}",
            std::process::id(),
            nanos
        ));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique temp directory",
    ))
}

fn no_window(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

enum CmdError {
    Io(std::io::Error),
    Timeout,
}

struct CmdOutput {
    code: Option<i32>,
    stderr: Vec<u8>,
}

/// Run a command capturing output, with a wall-clock timeout (std has no
/// wait-with-timeout; poll `try_wait` while reader threads drain the
/// pipes so a chatty extractor cannot deadlock on a full pipe buffer).
fn run_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Result<CmdOutput, CmdError> {
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(CmdError::Io)?;
    let stdout_thread = child.stdout.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Err(err) = pipe.read_to_end(&mut buf) {
                tracing::debug!("command stdout read failed: {err}");
            }
            buf
        })
    });
    let stderr_thread = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Err(err) = pipe.read_to_end(&mut buf) {
                tracing::debug!("command stderr read failed: {err}");
            }
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    if let Err(err) = child.kill() {
                        tracing::debug!("could not kill timed-out command: {err}");
                    }
                    if let Err(err) = child.wait() {
                        tracing::debug!("could not reap timed-out command: {err}");
                    }
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                if let Err(kill_err) = child.kill() {
                    tracing::debug!("could not kill failed command: {kill_err}");
                }
                return Err(CmdError::Io(err));
            }
        }
    };

    if let Some(thread) = stdout_thread
        && thread.join().is_err()
    {
        tracing::debug!("command stdout reader thread panicked");
    }
    let stderr = match stderr_thread {
        Some(thread) => thread.join().unwrap_or_else(|_| {
            tracing::debug!("command stderr reader thread panicked");
            Vec::new()
        }),
        None => Vec::new(),
    };
    match status {
        Some(status) => Ok(CmdOutput {
            code: status.code(),
            stderr,
        }),
        None => Err(CmdError::Timeout),
    }
}

/// Minimal `shutil.which` for the bare extractor names (PATH + PATHEXT).
fn which_cmd(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.is_absolute() || name.contains('/') || name.contains('\\') {
        return candidate.is_file().then_some(candidate.to_path_buf());
    }
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
    let mut extensions: Vec<String> = vec![String::new()];
    extensions.extend(pathext.split(';').map(|e| e.to_string()));
    for dir in std::env::split_paths(&std::env::var_os("PATH")?) {
        for ext in &extensions {
            let path = dir.join(format!("{name}{ext}"));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Mirror of `_find_extractor`.
fn find_extractor() -> (String, String) {
    const CANDIDATES: [(&str, &str); 8] = [
        ("7z", "7z"),
        ("7zz", "7z"),
        (r"C:\Program Files\7-Zip\7z.exe", "7z"),
        (r"C:\Program Files (x86)\7-Zip\7z.exe", "7z"),
        (r"C:\Program Files\WinRAR\WinRAR.exe", "winrar"),
        (r"C:\Program Files (x86)\WinRAR\WinRAR.exe", "winrar"),
        ("WinRAR", "winrar"),
        ("unrar", "unrar"),
    ];
    for (candidate, tool_type) in CANDIDATES {
        if tool_type == "winrar" || tool_type == "unrar" {
            if Path::new(candidate).is_absolute() {
                if Path::new(candidate).is_file() {
                    tracing::debug!("extractor found: {candidate} ({tool_type})");
                    return (candidate.to_string(), tool_type.to_string());
                }
            } else if let Some(found) = which_cmd(candidate) {
                tracing::debug!("extractor found: {} ({tool_type})", found.display());
                return (found.to_string_lossy().into_owned(), tool_type.to_string());
            }
            tracing::debug!("extractor candidate {candidate} not available");
            continue;
        }
        let mut cmd = std::process::Command::new(candidate);
        cmd.arg("--help");
        no_window(&mut cmd);
        match run_with_timeout(cmd, Duration::from_secs(5)) {
            Ok(output) if matches!(output.code, Some(0) | Some(1)) => {
                tracing::debug!("extractor found: {candidate} ({tool_type})");
                return (candidate.to_string(), tool_type.to_string());
            }
            Ok(output) => {
                tracing::debug!(
                    "extractor probe {candidate} exited {:?}; trying next candidate",
                    output.code
                );
            }
            Err(CmdError::Timeout) => {
                tracing::debug!("extractor probe {candidate} timed out; trying next candidate");
            }
            Err(CmdError::Io(err)) => {
                tracing::debug!(
                    "extractor probe {candidate} failed ({err}); trying next candidate"
                );
            }
        }
    }
    tracing::debug!("no external extractor (7z/WinRAR/unrar) found");
    (String::new(), String::new())
}

fn collect_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!("could not list extracted dir {}: {err}", dir.display());
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}

/// Mirror of `_extract_dlls_via_subprocess`.
fn extract_via_subprocess(
    archive: &Path,
    steam_path: &Path,
    progress: &(dyn Fn(String) + Sync),
) -> bool {
    let (exe, tool_type) = find_extractor();
    if exe.is_empty() {
        report(
            progress,
            "No external extractor found. Install 7-Zip or WinRAR.".to_string(),
        );
        return false;
    }
    let exe_name = Path::new(&exe)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| exe.clone());
    report(progress, format!("Using {exe_name} for extraction..."));

    let Ok(tmp) = unique_temp_dir("sff_lc_ext_") else {
        report(
            progress,
            "Extraction subprocess failed: could not create temp directory".to_string(),
        );
        return false;
    };
    let cleanup = |tmp: &Path| {
        if let Err(err) = std::fs::remove_dir_all(tmp) {
            tracing::debug!(
                "could not remove extraction temp dir {}: {err}",
                tmp.display()
            );
        }
    };

    let mut cmd = std::process::Command::new(&exe);
    if tool_type == "winrar" || tool_type == "unrar" {
        let mut dest = tmp.to_string_lossy().into_owned();
        if !dest.ends_with(std::path::MAIN_SEPARATOR) {
            dest.push(std::path::MAIN_SEPARATOR);
        }
        cmd.arg("x").arg("-y").arg(archive).arg(dest);
    } else {
        cmd.arg("x")
            .arg(archive)
            .arg(format!("-o{}", tmp.display()))
            .arg("-y");
    }
    no_window(&mut cmd);

    let output = match run_with_timeout(cmd, Duration::from_secs(120)) {
        Ok(output) => output,
        Err(CmdError::Timeout) => {
            report(progress, "Extraction timed out.".to_string());
            cleanup(&tmp);
            return false;
        }
        Err(CmdError::Io(err)) => {
            report(progress, format!("Extraction subprocess failed: {err}"));
            cleanup(&tmp);
            return false;
        }
    };
    if output.code != Some(0) {
        let err_text: String = String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(200)
            .collect();
        report(progress, format!("Extractor returned error: {err_text}"));
        cleanup(&tmp);
        return false;
    }

    let extracted = collect_files(&tmp);
    for dll in LC_DLLS {
        let found = extracted.iter().find(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().eq_ignore_ascii_case(dll))
                .unwrap_or(false)
        });
        let Some(found) = found else {
            report(
                progress,
                format!("DLL not found in extracted archive: {dll}"),
            );
            cleanup(&tmp);
            return false;
        };
        match std::fs::read(found).and_then(|bytes| std::fs::write(steam_path.join(dll), bytes)) {
            Ok(()) => report(progress, format!("Installed {dll}")),
            Err(err) => {
                tracing::error!("Cannot write {dll} from extracted archive: {err}");
                cleanup(&tmp);
                return false;
            }
        }
    }
    cleanup(&tmp);
    true
}

fn dll_name_match(names: &[String], dll: &str) -> Option<String> {
    let dll_lower = dll.to_lowercase();
    let suffix = format!("/{dll_lower}");
    names
        .iter()
        .find(|n| {
            let lower = n.to_lowercase();
            lower == dll_lower || lower.ends_with(&suffix)
        })
        .cloned()
}

fn zip_failed(
    err: String,
    archive: &Path,
    steam_path: &Path,
    progress: &(dyn Fn(String) + Sync),
) -> bool {
    report(
        progress,
        format!("ZIP extraction failed ({err}), trying external tool..."),
    );
    extract_via_subprocess(archive, steam_path, progress)
}

/// Mirror of `_extract_zip`.
fn extract_zip(archive: &Path, steam_path: &Path, progress: &(dyn Fn(String) + Sync)) -> bool {
    let file_bytes = match std::fs::read(archive) {
        Ok(bytes) => bytes,
        Err(err) => {
            report(
                progress,
                format!("ZIP extraction failed ({err}), trying external tool..."),
            );
            return extract_via_subprocess(archive, steam_path, progress);
        }
    };
    let mut zip = match zip::ZipArchive::new(std::io::Cursor::new(file_bytes)) {
        Ok(zip) => zip,
        Err(err) => {
            report(
                progress,
                format!("ZIP extraction failed ({err}), trying external tool..."),
            );
            return extract_via_subprocess(archive, steam_path, progress);
        }
    };
    let mut names: Vec<String> = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        match zip.by_index(index) {
            Ok(file) => names.push(file.name().to_string()),
            Err(err) => {
                report(
                    progress,
                    format!("ZIP extraction failed ({err}), trying external tool..."),
                );
                return extract_via_subprocess(archive, steam_path, progress);
            }
        }
    }

    for dll in LC_DLLS {
        let Some(member) = dll_name_match(&names, dll) else {
            tracing::error!("DLL not found in ZIP: {dll} (names={names:?})");
            return false;
        };
        let data = match zip.by_name(&member) {
            Ok(mut file) => {
                let mut buf = Vec::new();
                match file.read_to_end(&mut buf) {
                    Ok(_) => buf,
                    Err(err) => {
                        return zip_failed(err.to_string(), archive, steam_path, progress);
                    }
                }
            }
            Err(err) => {
                return zip_failed(err.to_string(), archive, steam_path, progress);
            }
        };
        match std::fs::write(steam_path.join(dll), &data) {
            Ok(()) => report(progress, format!("Installed {dll}")),
            Err(err) => {
                tracing::error!("Cannot write {dll}: {err}");
                report(
                    progress,
                    format!(
                        "Permission denied writing {dll} — Steam may be running. Close Steam completely and try again."
                    ),
                );
                return false;
            }
        }
    }
    if dll_name_match(&names, "dwmapi.dll").is_some() {
        tracing::debug!("Skipping legacy dwmapi.dll in archive; xinput1_4.dll is the only proxy.");
    }
    true
}

/// Mirror of `_extract_rar`, minus the `rarfile` library: there is no
/// native RAR reader in the Rust dependency set, so RAR assets go
/// straight to the external-extractor fallback Python reaches when
/// `rarfile` fails.
fn extract_rar(archive: &Path, steam_path: &Path, progress: &(dyn Fn(String) + Sync)) -> bool {
    report(
        progress,
        "RAR extraction failed (no native RAR support), trying external tool...".to_string(),
    );
    extract_via_subprocess(archive, steam_path, progress)
}

/// Full LumaCore setup, mirroring `install_lumacore`: close Steam,
/// one-time GreenLuma cleanup, reset old LumaCore files, download the
/// latest release asset for `variant`, extract the three DLLs,
/// prewarm the pattern cache, sync provider configuration, and
/// remember the installed version. Python returns `(False, msg)` on
/// failure; the messages are preserved as `LumacoreError::Message`.
///
/// The post-install credential sync and version remember use the
/// caller's `settings` — never a reload from disk — so unsaved
/// in-memory changes (e.g. a just-entered provider key) are the ones
/// exported. The remembered version is the tag from the same release
/// fetch that selected the asset (single GET).
pub async fn install(
    steam_path: &Path,
    settings: &mut Settings,
    variant: LcVariant,
    progress: &(dyn Fn(String) + Sync),
) -> Result<(), LumacoreError> {
    if !steam_path.is_dir() {
        let msg = format!("Steam path not found: {}", steam_path.display());
        tracing::error!("{msg}");
        return Err(LumacoreError::Message(msg));
    }
    tracing::debug!(
        "lumacore install starting (variant={variant:?}, steam={})",
        steam_path.display()
    );

    close_steam(progress)?;

    // Migrate a legacy marker out of <steam>/lumacore/ before looking at it.
    migrate_legacy_marker(steam_path, progress);

    let marker = gl_marker_path(steam_path);
    if !marker.exists() {
        run_gl_cleanup(steam_path, progress);
        if let Err(err) = std::fs::File::create(&marker) {
            tracing::debug!(
                "could not write GL-cleanup marker {}: {err}",
                marker.display()
            );
        }
    } else {
        report(
            progress,
            "GreenLuma already cleaned up, skipping.".to_string(),
        );
    }

    reset_lumacore_files(steam_path, progress);

    let Some(release) = fetch_release_asset(variant).await else {
        let msg = "Could not reach GitHub releases. Check your internet connection.";
        tracing::error!("{msg}");
        return Err(LumacoreError::Message(msg.to_string()));
    };
    let asset = release.asset;
    report(progress, format!("Downloading {}...", asset.name));

    let archive_name = Path::new(&asset.name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "release.zip".to_string());
    let tmp = unique_temp_dir("sff_lc_")?;
    let archive_path = tmp.join(&archive_name);
    let download_result = download_to_file(&asset.url, &archive_path, progress).await;
    if let Err(err) = download_result {
        if let Err(cleanup_err) = std::fs::remove_dir_all(&tmp) {
            tracing::debug!(
                "could not remove LumaCore temp dir {}: {cleanup_err}",
                tmp.display()
            );
        }
        return Err(err);
    }

    report(progress, "Extracting DLLs...".to_string());
    let extracted = if asset.name.to_lowercase().ends_with(".rar") {
        extract_rar(&archive_path, steam_path, progress)
    } else {
        extract_zip(&archive_path, steam_path, progress)
    };
    if let Err(cleanup_err) = std::fs::remove_dir_all(&tmp) {
        tracing::debug!(
            "could not remove LumaCore temp dir {}: {cleanup_err}",
            tmp.display()
        );
    }

    if !extracted {
        return Err(LumacoreError::Message(
            "Failed to extract DLLs from the release archive.".to_string(),
        ));
    }

    for dll in LC_DLLS {
        if !steam_path.join(dll).is_file() {
            let msg = format!("DLL missing after install: {dll}");
            tracing::error!("{msg}");
            return Err(LumacoreError::Message(msg));
        }
    }

    report(progress, "Checking LumaCore pattern cache...".to_string());
    let prewarm = prewarm_core(steam_path, Some(progress), &UreqPatternSource);
    tracing::debug!(
        "pattern prewarm after install (complete={}, wrote={}, absent={:?})",
        prewarm.complete,
        prewarm.wrote,
        prewarm.absent
    );

    let synced = crate::provider_credentials::sync_provider_credentials(steam_path, settings);
    if let Err(err) = &synced {
        tracing::warn!("LumaCore provider configuration could not be synchronized: {err}");
    }
    let msg = if synced.is_ok() {
        "LumaCore installed."
    } else {
        "LumaCore installed. Provider configuration could not be synchronized."
    };
    report(progress, msg.to_string());

    // Record the version just installed so the next version check can
    // compare against the latest GitHub release. The tag comes from
    // the same release fetch that selected the downloaded asset
    // (already normalised by `release_tag`). Best effort, as in
    // Python's `remember_installed_lumacore_version` call.
    if !release.tag.is_empty() {
        settings.set_string(keys::LUMACORE_INSTALLED_VERSION, &release.tag);
        if let Err(err) = settings.save() {
            tracing::warn!("could not save installed LumaCore version: {err}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_credentials::{sync_onlinefix_presence, sync_provider_credentials};
    use crate::settings::{Settings, keys};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::path::PathBuf;
    use std::sync::Once;
    use toml_edit::DocumentMut;

    static MOCK_KEYRING: Once = Once::new();
    const FIXED_KEY: [u8; 32] = [7u8; 32];

    // Same mock-keyring setup as the settings tests: never touch the
    // developer's real credential manager, keep secret round-trips
    // deterministic.
    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
            #[cfg(windows)]
            {
                let entry =
                    keyring::Entry::new_with_target("sff_tool", "sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode(FIXED_KEY)).unwrap();
            }
            #[cfg(not(windows))]
            {
                let entry = keyring::Entry::new("sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode(FIXED_KEY)).unwrap();
            }
        });
    }

    fn make_settings(data_dir: &Path) -> Settings {
        force_mock_keyring();
        std::fs::write(
            data_dir.join(".sff_encryption_key"),
            STANDARD.encode(FIXED_KEY),
        )
        .unwrap();
        Settings::load(data_dir)
    }

    /// Create a fake Steam root: `steam.exe` + `steamclient64.dll` (the two
    /// files `sync_runtime_configuration` validates) plus an optional
    /// `lumacore.toml` fixture.
    fn make_steam_dir(root: &Path, lumacore_toml: Option<&str>) {
        std::fs::write(root.join("steam.exe"), b"").unwrap();
        std::fs::write(root.join("steamclient64.dll"), b"").unwrap();
        if let Some(text) = lumacore_toml {
            std::fs::write(root.join("lumacore.toml"), text).unwrap();
        }
    }

    fn parse_toml(path: &Path) -> DocumentMut {
        std::fs::read_to_string(path)
            .unwrap()
            .parse::<DocumentMut>()
            .unwrap()
    }

    fn table_str<'a>(doc: &'a DocumentMut, table: &str, key: &str) -> Option<&'a str> {
        doc.get(table)?.as_table()?.get(key)?.as_str()
    }

    fn table_bool<'a>(doc: &'a DocumentMut, table: &str, key: &str) -> Option<bool> {
        doc.get(table)?.as_table()?.get(key)?.as_bool()
    }

    fn table_str_array(doc: &DocumentMut, table: &str, key: &str) -> Vec<String> {
        doc.get(table)
            .and_then(|t| t.as_table())
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn toml_merge_adds_manifest_update_section() {
        let steam = tempfile::tempdir().unwrap();
        make_steam_dir(
            steam.path(),
            Some(
                "# LumaCore configuration\n\
                 # hand-edited, keep me\n\
                 \n\
                 [overlay]\n\
                 # overlay toggle comment\n\
                 enabled_overlay = true\n",
            ),
        );
        let data = tempfile::tempdir().unwrap();
        let mut settings = make_settings(data.path());
        settings.set_bool(keys::MANIFEST_UPDATE_ENABLED, true);
        settings.set_string(keys::MANIFEST_UPDATE_SOURCES, "free,ryuu");
        settings.set_secret(keys::MORRENUS_KEY, "hubcap-secret");
        settings.set_secret(keys::RYUU_API_KEY, "ryuu-secret");
        settings.set_secret(keys::DEPOTBOX_KEY, "depotbox-secret");

        sync_provider_credentials(steam.path(), &settings)
            .expect("credential sync should succeed on a valid Steam fixture");

        let text = std::fs::read_to_string(steam.path().join("lumacore.toml")).unwrap();
        // Unrelated section and comments survive the merge.
        assert!(text.contains("# hand-edited, keep me"), "text:\n{text}");
        assert!(text.contains("# overlay toggle comment"), "text:\n{text}");
        assert!(text.contains("[overlay]"), "text:\n{text}");

        let doc = parse_toml(&steam.path().join("lumacore.toml"));
        assert_eq!(
            table_str(&doc, "manifest_update", "credentials_file"),
            Some("lumacore/provider_credentials.dat")
        );
        assert_eq!(table_bool(&doc, "manifest_update", "enabled"), Some(true));
        assert_eq!(
            table_str_array(&doc, "manifest_update", "sources"),
            vec!["free".to_string(), "ryuu".to_string()]
        );
        assert_eq!(
            table_str(&doc, "manifest_update", "ryuu_credential_type"),
            Some("premium")
        );
        assert_eq!(table_bool(&doc, "overlay", "enabled_overlay"), Some(true));

        // The DPAPI payload file (test seam: prefixed plaintext) is written.
        let dat: PathBuf = steam.path().join("lumacore/provider_credentials.dat");
        assert!(dat.is_file(), "provider_credentials.dat should exist");
    }

    #[test]
    fn toml_merge_migrates_legacy_manifest_fetch() {
        let steam = tempfile::tempdir().unwrap();
        make_steam_dir(
            steam.path(),
            Some(
                "[manifest_fetch]\n\
                 archive_enabled = true\n\
                 archive_url = \"https://example.invalid/m/{depotid}/{gid}\"\n\
                 archive_dir = 'D:\\manifests'\n",
            ),
        );
        let data = tempfile::tempdir().unwrap();
        // No manifest_update_enabled / _sources settings: the legacy
        // [manifest_fetch] table drives the migration, per
        // provider_credentials.py.
        let settings = make_settings(data.path());

        sync_provider_credentials(steam.path(), &settings)
            .expect("legacy migration sync should succeed");

        let doc = parse_toml(&steam.path().join("lumacore.toml"));
        assert_eq!(table_bool(&doc, "manifest_update", "enabled"), Some(true));
        assert_eq!(
            table_str_array(&doc, "manifest_update", "sources"),
            vec!["custom".to_string()]
        );
        assert_eq!(
            table_str(&doc, "manifest_update", "archive_url"),
            Some("https://example.invalid/m/{depotid}/{gid}")
        );
        assert_eq!(
            table_str_array(&doc, "manifest_update", "local_sources"),
            vec![r"D:\manifests".to_string()]
        );
        assert_eq!(
            table_str(&doc, "manifest_update", "credentials_file"),
            Some("lumacore/provider_credentials.dat")
        );
        // The legacy section itself is left in place (Python never removes it).
        assert!(doc.get("manifest_fetch").is_some());
    }

    #[test]
    fn presence_sync_writes_onlinefix_section() {
        let steam = tempfile::tempdir().unwrap();
        make_steam_dir(
            steam.path(),
            Some(
                "# LumaCore configuration\n\
                 \n\
                 [onlinefix]\n\
                 # per-app list comment\n\
                 pinned_apps = [\"480\"]\n",
            ),
        );

        sync_onlinefix_presence(steam.path(), true).unwrap();
        let text = std::fs::read_to_string(steam.path().join("lumacore.toml")).unwrap();
        assert!(
            text.contains("# per-app list comment"),
            "comment dropped:\n{text}"
        );
        let doc = parse_toml(&steam.path().join("lumacore.toml"));
        assert_eq!(table_bool(&doc, "onlinefix", "show_presence"), Some(true));
        assert_eq!(
            table_str_array(&doc, "onlinefix", "pinned_apps"),
            vec!["480".to_string()]
        );

        sync_onlinefix_presence(steam.path(), false).unwrap();
        let doc = parse_toml(&steam.path().join("lumacore.toml"));
        assert_eq!(table_bool(&doc, "onlinefix", "show_presence"), Some(false));
    }

    #[test]
    fn sync_failure_does_not_block_key_save() {
        // A regular file where the Steam directory should be: every write
        // under it fails, so the sync must report an error...
        let dir = tempfile::tempdir().unwrap();
        let not_a_dir = dir.path().join("not-a-dir");
        std::fs::write(&not_a_dir, b"").unwrap();

        let data = tempfile::tempdir().unwrap();
        let settings = make_settings(data.path());
        let result = sync_provider_credentials(&not_a_dir, &settings);
        assert!(result.is_err(), "sync into a file-as-dir path must fail");

        // ...but saving a secret setting still round-trips independently.
        let mut settings = make_settings(data.path());
        settings.set_secret(keys::MORRENUS_KEY, "abc123");
        settings.save().unwrap();
        let reloaded = make_settings(data.path());
        assert_eq!(
            reloaded.get_secret(keys::MORRENUS_KEY).as_deref(),
            Some("abc123")
        );
    }

    #[test]
    fn prewarm_missing_binaries_marks_incomplete_not_absent() {
        // LumaCore present (so the startup guard passes) but none of the
        // Steam binaries the pattern cache is keyed to. No network is
        // touched: every job short-circuits on the missing binary.
        // Python records labels in `absent` only on a pattern-tree 404;
        // missing binaries just clear `complete` (controller ruling,
        // fix round 1 — the original brief sketch was wrong here).
        let steam = tempfile::tempdir().unwrap();
        std::fs::write(steam.path().join("LumaCore.dll"), b"").unwrap();

        let outcome = prewarm_pattern_cache(steam.path());
        assert!(!outcome.complete);
        assert_eq!(outcome.wrote, 0);
        assert!(
            outcome.absent.is_empty(),
            "missing binaries must not land in absent: {:?}",
            outcome.absent
        );
    }

    #[test]
    fn normalise_version_multibyte_leading_input_does_not_panic() {
        // Regression: probing the first 8 bytes for the "lumacore" label
        // must not slice mid-character. "€€€V4" puts byte index 8 inside
        // the third € (3 bytes each). Python's `_normalise_lc_version`
        // (code-point indexing) returns such input trimmed but otherwise
        // unmodified: it neither starts with "lumacore" nor with v/V.
        assert_eq!(normalise_version("€€€V4"), "€€€V4");
        assert_eq!(normalise_version("  €€€V4  "), "€€€V4");
        // The ASCII label path still works.
        assert_eq!(normalise_version("LumaCore V4"), "V4");
        assert_eq!(normalise_version("lumacore v9"), "V9");
        assert_eq!(normalise_version("  v10 "), "V10");
    }

    // ── Retro-T10: PatternSource seam + fixture tests ─────────────────────

    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// Programmable [`PatternSource`] fake: returns queued responses in
    /// job order (steamclient, steamui, steamclient IPC) and records
    /// every call's `(subdir, sha, remote_dir)` arguments. An exhausted
    /// queue yields `PatternFetch::Error` (and the recorded call makes
    /// unexpected fetches fail assertions loudly).
    struct FakePatternSource {
        responses: Mutex<VecDeque<PatternFetch>>,
        calls: Mutex<Vec<(String, String, String)>>,
    }

    impl FakePatternSource {
        fn new(responses: Vec<PatternFetch>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, String, String)> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl PatternSource for FakePatternSource {
        fn fetch(&self, subdir: &str, sha: &str, remote_dir: &str) -> PatternFetch {
            self.calls.lock().unwrap().push((
                subdir.to_string(),
                sha.to_string(),
                remote_dir.to_string(),
            ));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(PatternFetch::Error)
        }
    }

    const VALID_PATTERN: &str = "# steamclient pattern\nrva = 0x1234\nsig = \"48 8B C7\"\n";
    const VALID_IPC_PATTERN: &str = "interface_id = \"SteamClient012\"\nfuncHash = 1234\n";

    /// Write dummy Steam binaries (+ a LumaCore.dll for the startup
    /// guard) into `root`; returns `(steamclient64 sha, steamui sha)`.
    fn make_prewarm_steam(root: &Path) -> (String, String) {
        std::fs::write(
            root.join("steamclient64.dll"),
            b"fake steamclient64 dll bytes",
        )
        .unwrap();
        std::fs::write(root.join("steamui.dll"), b"fake steamui dll bytes").unwrap();
        std::fs::write(root.join("LumaCore.dll"), b"fake lumacore dll bytes").unwrap();
        (
            sha256_file(&root.join("steamclient64.dll")).unwrap(),
            sha256_file(&root.join("steamui.dll")).unwrap(),
        )
    }

    #[test]
    fn prewarm_ready_cache_skips_fetch() {
        let steam = tempfile::tempdir().unwrap();
        let (client_sha, ui_sha) = make_prewarm_steam(steam.path());
        let pattern_dir = steam.path().join("lumacore/pattern");
        std::fs::create_dir_all(pattern_dir.join("steamclientipc")).unwrap();
        std::fs::write(pattern_dir.join(format!("{client_sha}.toml")), b"cached").unwrap();
        std::fs::write(pattern_dir.join(format!("{ui_sha}.toml")), b"cached").unwrap();
        std::fs::write(
            pattern_dir
                .join("steamclientipc")
                .join(format!("{client_sha}.toml")),
            b"cached",
        )
        .unwrap();

        let fake = FakePatternSource::new(Vec::new());
        let outcome = prewarm_core(steam.path(), None, &fake);
        assert!(outcome.complete, "ready cache must be complete");
        assert_eq!(outcome.wrote, 0);
        assert!(outcome.absent.is_empty());
        assert!(
            fake.calls().is_empty(),
            "ready cache must not fetch: {:?}",
            fake.calls()
        );
    }

    #[test]
    fn prewarm_writes_valid_bodies_to_flat_and_ipc_paths() {
        let steam = tempfile::tempdir().unwrap();
        let (client_sha, ui_sha) = make_prewarm_steam(steam.path());
        let fake = FakePatternSource::new(vec![
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Body(VALID_IPC_PATTERN.to_string()),
        ]);

        let outcome = prewarm_core(steam.path(), None, &fake);
        assert!(outcome.complete);
        assert_eq!(outcome.wrote, 3);
        assert!(outcome.absent.is_empty());
        // Job order and fetch arguments are pinned: flat steamclient,
        // flat steamui, then the IPC subdir with its own remote folder.
        assert_eq!(
            fake.calls(),
            vec![
                (String::new(), client_sha.clone(), "steamclient".to_string()),
                (String::new(), ui_sha.clone(), "steamui".to_string()),
                (
                    "steamclientipc".to_string(),
                    client_sha.clone(),
                    "steamclientipc".to_string()
                ),
            ]
        );

        let pattern_dir = steam.path().join("lumacore/pattern");
        assert_eq!(
            std::fs::read_to_string(pattern_dir.join(format!("{client_sha}.toml"))).unwrap(),
            VALID_PATTERN
        );
        assert_eq!(
            std::fs::read_to_string(pattern_dir.join(format!("{ui_sha}.toml"))).unwrap(),
            VALID_PATTERN
        );
        assert_eq!(
            std::fs::read_to_string(
                pattern_dir
                    .join("steamclientipc")
                    .join(format!("{client_sha}.toml"))
            )
            .unwrap(),
            VALID_IPC_PATTERN
        );
    }

    #[test]
    fn prewarm_404_marks_only_that_label_absent() {
        let steam = tempfile::tempdir().unwrap();
        let (client_sha, _ui_sha) = make_prewarm_steam(steam.path());
        let fake = FakePatternSource::new(vec![
            PatternFetch::Absent,
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Body(VALID_IPC_PATTERN.to_string()),
        ]);

        let outcome = prewarm_core(steam.path(), None, &fake);
        assert!(!outcome.complete);
        assert_eq!(outcome.wrote, 2);
        assert_eq!(outcome.absent, vec!["steamclient".to_string()]);
        let pattern_dir = steam.path().join("lumacore/pattern");
        assert!(
            !pattern_dir.join(format!("{client_sha}.toml")).exists(),
            "the 404 job must not write a cache file"
        );
    }

    #[test]
    fn prewarm_error_marks_incomplete_not_absent() {
        let steam = tempfile::tempdir().unwrap();
        let (_client_sha, ui_sha) = make_prewarm_steam(steam.path());
        let fake = FakePatternSource::new(vec![
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Error,
            PatternFetch::Body(VALID_IPC_PATTERN.to_string()),
        ]);

        let outcome = prewarm_core(steam.path(), None, &fake);
        assert!(!outcome.complete);
        assert_eq!(outcome.wrote, 2);
        assert!(
            outcome.absent.is_empty(),
            "network errors are not proof of an unsupported build: {:?}",
            outcome.absent
        );
        assert!(
            !steam
                .path()
                .join("lumacore/pattern")
                .join(format!("{ui_sha}.toml"))
                .exists()
        );
    }

    #[test]
    fn prewarm_missing_binary_is_incomplete_not_absent() {
        // steamclient64.dll present (covers the steamclient + IPC jobs),
        // steamui.dll missing: the steamui job short-circuits without a
        // fetch and must not land in `absent`.
        let steam = tempfile::tempdir().unwrap();
        std::fs::write(
            steam.path().join("steamclient64.dll"),
            b"fake steamclient64 dll bytes",
        )
        .unwrap();
        let fake = FakePatternSource::new(vec![
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Body(VALID_IPC_PATTERN.to_string()),
        ]);

        let outcome = prewarm_core(steam.path(), None, &fake);
        assert!(!outcome.complete);
        assert_eq!(outcome.wrote, 2);
        assert!(outcome.absent.is_empty(), "absent: {:?}", outcome.absent);
        assert_eq!(fake.calls().len(), 2, "missing-binary job must not fetch");
    }

    #[test]
    fn prewarm_startup_guard_without_lumacore_dlls_is_complete_noop() {
        // Neither LumaCore.dll nor xinput1_4.dll: the public startup
        // entry point is a complete no-op (Python
        // `prewarm_pattern_cache_if_missing` guard).
        let steam = tempfile::tempdir().unwrap();
        std::fs::write(
            steam.path().join("steamclient64.dll"),
            b"fake steamclient64 dll bytes",
        )
        .unwrap();
        std::fs::write(steam.path().join("steamui.dll"), b"fake steamui dll bytes").unwrap();

        let outcome = prewarm_pattern_cache(steam.path());
        assert!(outcome.complete);
        assert_eq!(outcome.wrote, 0);
        assert!(outcome.absent.is_empty());
        assert!(
            !steam.path().join("lumacore/pattern").exists(),
            "the guard must return before touching the pattern cache"
        );
    }

    #[test]
    fn prewarm_write_failure_marks_incomplete_not_absent() {
        // A regular file where the pattern directory belongs: every
        // cache write fails, which clears `complete` but proves nothing
        // about pattern-tree support.
        let steam = tempfile::tempdir().unwrap();
        make_prewarm_steam(steam.path());
        std::fs::create_dir(steam.path().join("lumacore")).unwrap();
        std::fs::write(steam.path().join("lumacore/pattern"), b"not a directory").unwrap();
        let fake = FakePatternSource::new(vec![
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Body(VALID_PATTERN.to_string()),
            PatternFetch::Body(VALID_IPC_PATTERN.to_string()),
        ]);

        let outcome = prewarm_core(steam.path(), None, &fake);
        assert!(!outcome.complete);
        assert_eq!(outcome.wrote, 0);
        assert!(outcome.absent.is_empty(), "absent: {:?}", outcome.absent);
        assert_eq!(fake.calls().len(), 3);
    }

    #[test]
    fn pattern_response_classifier_pins_status_and_validation() {
        // 200 + valid body -> Body (per-subdir validation rules).
        assert_eq!(
            pattern_fetch_from_status(200, VALID_PATTERN, ""),
            PatternFetch::Body(VALID_PATTERN.to_string())
        );
        assert_eq!(
            pattern_fetch_from_status(200, VALID_IPC_PATTERN, "steamclientipc"),
            PatternFetch::Body(VALID_IPC_PATTERN.to_string())
        );
        // Invalid bodies -> Error (200 with a too-short body, a body
        // missing `sig`, or a flat pattern served to the IPC job).
        assert_eq!(
            pattern_fetch_from_status(200, "short", ""),
            PatternFetch::Error
        );
        assert_eq!(
            pattern_fetch_from_status(200, "rva = 0x1234 but nothing else", ""),
            PatternFetch::Error
        );
        assert_eq!(
            pattern_fetch_from_status(200, VALID_PATTERN, "steamclientipc"),
            PatternFetch::Error
        );
        // 404 -> Absent; any other status -> Error.
        assert_eq!(pattern_fetch_from_status(404, "", ""), PatternFetch::Absent);
        assert_eq!(
            pattern_fetch_from_status(500, VALID_PATTERN, ""),
            PatternFetch::Error
        );
    }

    // ── Retro-T10: release asset selection fixtures ───────────────────────

    fn release_payload(
        assets: &[&str],
        tag: Option<&str>,
        name: Option<&str>,
    ) -> serde_json::Value {
        let assets: Vec<serde_json::Value> = assets
            .iter()
            .map(|n| {
                serde_json::json!({
                    "name": n,
                    "browser_download_url": format!("https://example.invalid/{n}"),
                })
            })
            .collect();
        let mut payload = serde_json::json!({ "assets": assets });
        if let Some(tag) = tag {
            payload["tag_name"] = serde_json::json!(tag);
        }
        if let Some(name) = name {
            payload["name"] = serde_json::json!(name);
        }
        payload
    }

    fn selected_name(payload: &serde_json::Value, variant: LcVariant) -> Option<String> {
        select_release_asset(payload, variant).map(|asset| asset.name)
    }

    #[test]
    fn select_release_asset_priority_for_release_variant() {
        // Exact primary names win in tier order (zip before rar),
        // regardless of list order.
        let payload = release_payload(&["release.rar", "release.zip"], Some("V1"), None);
        let asset = select_release_asset(&payload, LcVariant::Release).unwrap();
        assert_eq!(asset.name, "release.zip");
        assert_eq!(asset.url, "https://example.invalid/release.zip");

        // release.rar (primary) beats a loose release*.zip.
        let payload = release_payload(&["release-v8.zip", "release.rar"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Release).as_deref(),
            Some("release.rar")
        );

        // Loose release*.zip beats the any-zip fallback.
        let payload = release_payload(&["debug.zip", "release-v9.zip"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Release).as_deref(),
            Some("release-v9.zip")
        );

        // Fallback: first non-source .zip; the GitHub source archive is
        // skipped (it contains headers, not DLLs), case-insensitively.
        let payload = release_payload(&["Source Code.zip", "other.zip"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Release).as_deref(),
            Some("other.zip")
        );
        let payload = release_payload(&["SOURCE CODE.zip"], None, None);
        assert_eq!(selected_name(&payload, LcVariant::Release), None);
        let payload = release_payload(&[], None, None);
        assert_eq!(selected_name(&payload, LcVariant::Release), None);

        // Primary matching is case-insensitive; the original name and
        // URL are preserved.
        let payload = release_payload(&["RELEASE.ZIP"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Release).as_deref(),
            Some("RELEASE.ZIP")
        );
    }

    #[test]
    fn select_release_asset_priority_for_debug_variant() {
        // Python `_fetch_release_asset(variant="debug")`: debug.zip /
        // debug.rar primary, loose debug*.zip, then any non-source zip.
        // There is no separate debug build-from-source path in Python;
        // variant selection is the whole debug behaviour.
        let payload = release_payload(&["release.zip", "debug.zip"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Debug).as_deref(),
            Some("debug.zip")
        );

        let payload = release_payload(&["debug-2.zip", "debug.rar"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Debug).as_deref(),
            Some("debug.rar")
        );

        let payload = release_payload(&["debug-2.zip", "release.zip"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Debug).as_deref(),
            Some("debug-2.zip")
        );

        // Fallback mirrors Python: with only release.zip present, the
        // debug variant still takes the any-non-source-zip fallback.
        let payload = release_payload(&["release.zip"], None, None);
        assert_eq!(
            selected_name(&payload, LcVariant::Debug).as_deref(),
            Some("release.zip")
        );
    }

    #[test]
    fn release_tag_falls_back_to_name_when_tag_missing_or_empty() {
        // Present tag_name wins and is normalised.
        let payload = release_payload(&[], Some("V37"), Some("LumaCore V99"));
        assert_eq!(release_tag(&payload), "V37");
        // Empty tag_name falls through to the release name (Fix round
        // 1) — Python: `payload.get("tag_name") or payload.get("name")`.
        let payload = release_payload(&[], Some(""), Some("LumaCore V9"));
        assert_eq!(release_tag(&payload), "V9");
        // Missing tag_name likewise; the name is normalised.
        let payload = release_payload(&[], None, Some("v10"));
        assert_eq!(release_tag(&payload), "V10");
        // Neither present -> empty (callers treat it as "no version").
        let payload = release_payload(&[], None, None);
        assert_eq!(release_tag(&payload), "");
        // Surrounding whitespace is trimmed by normalisation.
        let payload = release_payload(&[], Some("  v12 "), None);
        assert_eq!(release_tag(&payload), "V12");
    }

    #[test]
    fn extract_zip_fixture_installs_three_dlls_and_skips_dwmapi() {
        fn add_member(writer: &mut zip::ZipWriter<std::fs::File>, name: &str, bytes: &[u8]) {
            use std::io::Write as _;
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            writer.start_file(name, options).unwrap();
            writer.write_all(bytes).unwrap();
        }

        let work = tempfile::tempdir().unwrap();
        let steam = work.path().join("steam");
        std::fs::create_dir(&steam).unwrap();
        let archive_path = work.path().join("release.zip");
        {
            let file = std::fs::File::create(&archive_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            // Nested members with mixed case must match the three DLLs
            // case-insensitively; the legacy dwmapi.dll is skipped.
            add_member(&mut writer, "nested/deep/XINPUT1_4.DLL", b"xinput-bytes");
            add_member(&mut writer, "sub/LumaCore.dll", b"lumacore-bytes");
            add_member(&mut writer, "LumaCorePayload.DLL", b"payload-bytes");
            add_member(&mut writer, "dwmapi.dll", b"legacy-dwmapi");
            add_member(&mut writer, "readme.txt", b"not a dll");
            writer.finish().unwrap();
        }

        let ok = extract_zip(&archive_path, &steam, &|_msg: String| {});
        assert!(ok, "fixture zip extraction must succeed");
        assert_eq!(
            std::fs::read(steam.join("xinput1_4.dll")).unwrap(),
            b"xinput-bytes"
        );
        assert_eq!(
            std::fs::read(steam.join("LumaCore.dll")).unwrap(),
            b"lumacore-bytes"
        );
        assert_eq!(
            std::fs::read(steam.join("LumaCorePayload.dll")).unwrap(),
            b"payload-bytes"
        );
        assert!(
            !steam.join("dwmapi.dll").exists(),
            "dwmapi.dll is legacy cleanup only and must never be installed"
        );
        let installed: Vec<_> = std::fs::read_dir(&steam)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            installed.len(),
            3,
            "exactly the three DLLs land: {installed:?}"
        );
    }

    // ── Retro-T10: version table ──────────────────────────────────────────

    #[test]
    fn version_table_normalise_and_parts() {
        // (raw, normalised, parts). "VV4" is pinned, not "fixed":
        // Python's `_lc_version_parts` fullmatch `V?[0-9]+...` rejects
        // "VV4" -> (), and the Rust port rejects it too (a single-V
        // strip leaves the non-numeric "V4"). Verified against Python:
        // both yield no parts, so outcomes are identical and the
        // behaviour is pinned as-is.
        let cases: &[(&str, &str, &[u64])] = &[
            ("", "", &[]),
            ("   ", "", &[]),
            ("LumaCore V4", "V4", &[4]),
            ("v9", "V9", &[9]),
            ("4.5.0", "4.5.0", &[4, 5, 0]),
            ("€€€V4", "€€€V4", &[]),
            ("VV4", "VV4", &[]),
            ("Vv4", "Vv4", &[]),
        ];
        for (raw, normalised, parts) in cases {
            assert_eq!(normalise_version(raw), *normalised, "normalise {raw:?}");
            assert_eq!(version_parts(raw).as_slice(), *parts, "parts {raw:?}");
        }

        // u64 boundary: the exact maximum parses; anything above
        // saturates to u64::MAX (Python's arbitrary-precision ints are
        // the documented divergence on absurd inputs).
        assert_eq!(version_parts("18446744073709551615"), vec![u64::MAX]);
        assert_eq!(version_parts("18446744073709551616"), vec![u64::MAX]);
        assert_eq!(version_parts("V99999999999999999999999"), vec![u64::MAX]);
    }

    #[test]
    fn version_compare_padding_and_overflow() {
        // Zero-padding: missing components compare as 0.
        assert!(!update_is_available("4.5", "4.5.0"));
        assert!(!update_is_available("4.5.0", "4.5"));
        assert!(update_is_available("V4", "V4.0.1"));
        assert!(update_is_available("V4.9", "V5"));
        // Python requires both sides to have recognisable parts.
        assert!(!update_is_available("", "V1"));
        assert!(!update_is_available("V1", ""));
        assert!(!update_is_available("VV4", "V5"));
        // Saturating overflow: MAX+1 collapses onto MAX, so no update.
        assert!(!update_is_available(
            "V18446744073709551615",
            "V18446744073709551616"
        ));
    }

    #[tokio::test]
    async fn check_update_uses_cache_within_interval() {
        // Cached latest + fresh last-check: the cache branch answers
        // with source=Cache and checked_at=last_check, no network.
        // (The remote/force branches need a live GitHub probe and stay
        // manual-acceptance, as before.)
        let data = tempfile::tempdir().unwrap();
        let mut settings = make_settings(data.path());
        settings.set_string(keys::LUMACORE_LATEST_VERSION, "V9");
        let last_check = now_unix_secs();
        settings.set_string(keys::LUMACORE_LAST_CHECK, &format!("{last_check}"));

        let status = check_update(&mut settings).await;
        assert_eq!(status.source, CheckSource::Cache);
        assert_eq!(status.checked_at, last_check);
        assert_eq!(status.latest.as_deref(), Some("V9"));
        assert_eq!(status.installed, None);
        assert!(!status.update_available);
    }
}
