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

//! Bundled store metadata (games/names/ryuu DRM flags) and the fallback
//! depot-key database: embedded `.gz` seeds merged with the writable
//! cache under `<data_dir>/store_metadata/`, plus the 6 h provider-DB
//! auto-refresh. Port of `sff/game_list_fallback.py` (store metadata)
//! and the provider-DB parts of `sff/lua/provider.py`.

use neomidra_core::settings::{Settings, keys};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// Embedded seeds, copied from `store_metadata/` in the Python tree plus
// `sff/lua/fallback_depotkeys.json.gz`.
const EMBEDDED_GAMES_GZ: &[u8] = include_bytes!("../assets/games.json.gz");
const EMBEDDED_GAMES_APPID_GZ: &[u8] = include_bytes!("../assets/games_appid.json.gz");
const EMBEDDED_SOFTWARE_APPID_GZ: &[u8] = include_bytes!("../assets/software_appid.json.gz");
const EMBEDDED_RYUU_FLAGS_GZ: &[u8] = include_bytes!("../assets/ryuu_flags.json.gz");
const EMBEDDED_DEPOTKEYS_GZ: &[u8] = include_bytes!("../assets/fallback_depotkeys.json.gz");

/// Parsed bundled store metadata merged with the writable cache.
///
/// Precedence mirrors `sff/game_list_fallback.py` +
/// `sff/lua/provider.py`: the embedded `.gz` seed is the base layer and
/// the writable cache under `<data_dir>/store_metadata/` (plain JSON
/// preferred over `.gz`, as in `_resolve_metadata_file`) overrides it
/// per entry. Existing Python-install cache files in the same data
/// dir are reused, including the legacy provider-cache locations.
#[derive(Default)]
pub struct Metadata {
    games: HashMap<u32, GameInfo>,
    names: HashMap<u32, String>,
    ryuu_drm: HashMap<u32, bool>,
    depot_keys: HashMap<String, String>,
}

#[derive(Default)]
struct GameInfo {
    name: Option<String>,
    drm: Option<bool>,
}

impl Metadata {
    /// Load once and share the resulting `Metadata` (e.g. behind an
    /// `Arc`/mutex): parsing the embedded seeds (~24 MB of gz across
    /// all datasets) plus any caches takes seconds, mirroring Python's
    /// parse-once memoization in `load_provider`/`ensure_loaded`.
    pub fn load(data_dir: &Path) -> Metadata {
        tracing::debug!(
            "datasets: loading metadata (embedded seeds + cache under {})",
            data_dir.display()
        );
        let mut md = Metadata::default();
        let store_dir = data_dir.join("store_metadata");

        md.merge_games_reader("embedded games.json", gzip_reader(EMBEDDED_GAMES_GZ));
        if let Some(path) = resolve_metadata_file(&store_dir, "games.json") {
            if let Some(reader) = file_reader(&path) {
                md.merge_games_reader(&format!("games.json ({})", path.display()), reader);
            }
        }

        md.merge_names_reader(
            "embedded games_appid.json",
            gzip_reader(EMBEDDED_GAMES_APPID_GZ),
        );
        md.merge_names_reader(
            "embedded software_appid.json",
            gzip_reader(EMBEDDED_SOFTWARE_APPID_GZ),
        );
        for fname in ["games_appid.json", "software_appid.json"] {
            if let Some(path) = resolve_metadata_file(&store_dir, fname) {
                if let Some(reader) = file_reader(&path) {
                    md.merge_names_reader(&format!("{fname} ({})", path.display()), reader);
                }
            }
        }

        md.merge_ryuu_reader(
            "embedded ryuu_flags.json",
            gzip_reader(EMBEDDED_RYUU_FLAGS_GZ),
        );
        if let Some(path) = resolve_metadata_file(&store_dir, "ryuu_flags.json") {
            if let Some(reader) = file_reader(&path) {
                md.merge_ryuu_reader(&format!("ryuu_flags.json ({})", path.display()), reader);
            }
        }

        md.merge_depotkeys_reader(
            "embedded fallback_depotkeys.json.gz",
            gzip_reader(EMBEDDED_DEPOTKEYS_GZ),
        );
        // Legacy Python provider-cache locations (upgraded installs):
        // frozen one-dir builds keep the writable cache beside the
        // bundled seed under `_internal/sff/lua/`, source/dev runs keep
        // it in `sff/lua/` next to the seed. Both merge over the seed
        // (`.gz` first, then the plain writable cache) and under the
        // Rust cache in `store_metadata/`, mirroring the candidate
        // order in `provider_file_candidates()`.
        for dir in [
            data_dir.join("_internal").join("sff").join("lua"),
            data_dir.join("sff").join("lua"),
        ] {
            for fname in ["fallback_depotkeys.json.gz", "fallback_depotkeys.json"] {
                let path = dir.join(fname);
                if path.is_file() {
                    if let Some(reader) = file_reader(&path) {
                        md.merge_depotkeys_reader(&format!("{fname} ({})", path.display()), reader);
                    }
                }
            }
        }
        if let Some(path) = resolve_metadata_file(&store_dir, "fallback_depotkeys.json") {
            if let Some(reader) = file_reader(&path) {
                md.merge_depotkeys_reader(
                    &format!("fallback_depotkeys.json ({})", path.display()),
                    reader,
                );
            }
        }

        tracing::debug!(
            "datasets: loaded ({} games, {} names, {} ryuu flags, {} depot keys)",
            md.games.len(),
            md.names.len(),
            md.ryuu_drm.len(),
            md.depot_keys.len()
        );
        md
    }

    /// Mirrors `get_game_drm`: Ryuu flags are the source of truth and
    /// overlay any `drm` field from games.json; unknown appids are
    /// not DRM-locked.
    pub fn drm_flag(&self, app_id: u32) -> bool {
        if let Some(drm) = self.ryuu_drm.get(&app_id) {
            return *drm;
        }
        self.games
            .get(&app_id)
            .and_then(|game| game.drm)
            .unwrap_or(false)
    }

    /// Mirrors `get_app_name`: the games.json name wins, then the
    /// appid->name caches (`games_appid.json` + `software_appid.json`).
    pub fn app_name(&self, app_id: u32) -> Option<String> {
        if let Some(game) = self.games.get(&app_id) {
            if let Some(name) = &game.name {
                if !name.is_empty() {
                    return Some(name.clone());
                }
            }
        }
        self.names.get(&app_id).cloned()
    }

    /// Mirrors `get_key` in `sff/lua/provider.py`: returns the
    /// lowercased 64-hex depot key, or `None` when the id is unknown
    /// or its stored key is empty/invalid.
    pub fn depot_key_hex(&self, depot_id: &str) -> Option<String> {
        // Validity is enforced only at lookup (Python `get_key`): the
        // merge stage stores the raw value per entry so an empty or
        // invalid cached key shadows earlier layers instead of
        // leaking a stale embedded key through.
        self.depot_keys
            .get(depot_id)
            .and_then(|v| valid_depot_key(v))
    }
}

fn gzip_reader(bytes: &[u8]) -> impl Read {
    flate2::read::GzDecoder::new(Cursor::new(bytes))
}

fn file_reader(path: &Path) -> Option<Box<dyn Read>> {
    match std::fs::File::open(path) {
        Ok(file) => {
            if path.extension().is_some_and(|ext| ext == "gz") {
                Some(Box::new(flate2::read::GzDecoder::new(file)))
            } else {
                Some(Box::new(file))
            }
        }
        Err(err) => {
            tracing::warn!("Failed to open metadata file {}: {err}", path.display());
            None
        }
    }
}

fn parse_json<T>(label: &str, reader: impl Read) -> Option<T>
where
    T: serde::de::DeserializeOwned,
{
    match serde_json::from_reader(reader) {
        Ok(value) => Some(value),
        Err(err) => {
            tracing::warn!("Failed to load {label}: {err}");
            None
        }
    }
}

/// Mirrors `_resolve_metadata_file`: prefer a fresh plain cache file,
/// fall back to the shipped `.gz` seed in the same directory.
fn resolve_metadata_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let plain = dir.join(name);
    if plain.is_file() {
        return Some(plain);
    }
    let gz = dir.join(format!("{name}.gz"));
    if gz.is_file() {
        return Some(gz);
    }
    None
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Python truthiness for JSON values (`bool(value)`).
pub(crate) fn py_bool(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    match value {
        Value::Bool(b) => *b,
        Value::Null => false,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// Python `str(value)` for JSON scalars (`123` → `"123"`, `True` →
/// `"True"`); non-scalars (arrays/objects/null) have no usable text
/// form here and yield `""`.
pub(crate) fn py_str(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => {
            if *b {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::Null | Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// Python `str(value or "")`: falsy values become `""`, everything
/// else is coerced with [`py_str`].
pub(crate) fn py_str_or(value: Option<&serde_json::Value>) -> String {
    match value {
        Some(v) if py_bool(v) => py_str(v),
        _ => String::new(),
    }
}

fn is_valid_id(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn parse_appid_str(s: &str) -> Option<u32> {
    if is_valid_id(s) { s.parse().ok() } else { None }
}

fn appid_of(value: &serde_json::Value) -> Option<u32> {
    match value {
        serde_json::Value::Number(n) => n.as_u64().and_then(|u| u32::try_from(u).ok()),
        serde_json::Value::String(s) => parse_appid_str(s),
        _ => None,
    }
}

// ── games.json (`_normalize_games_data`, per-entry field overlay) ───
// Value-based per-entry normalization mirroring Python: a malformed
// entry is skipped, never fails the whole layer.

impl Metadata {
    fn merge_games_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<serde_json::Value>(label, reader) else {
            return;
        };
        use serde_json::Value;
        match &data {
            Value::Object(map) => {
                for (key, entry) in map {
                    // Python dict form keeps only dict values, keyed by
                    // the stringified key.
                    let Value::Object(_) = entry else { continue };
                    let Some(id) = parse_appid_str(key) else {
                        continue;
                    };
                    self.merge_game_entry(id, entry);
                }
            }
            Value::Array(items) => {
                for item in items {
                    // Python list form: dict items with a truthy appid.
                    let Value::Object(_) = item else { continue };
                    let appid = item.get("appid").filter(|v| py_bool(v));
                    let Some(id) = appid.and_then(appid_of) else {
                        continue;
                    };
                    self.merge_game_entry(id, item);
                }
            }
            _ => {
                tracing::warn!(
                    "games.json: expected dict or list, got {}",
                    data_type_name(&data)
                );
            }
        }
    }

    /// Field-wise overlay like `{**base, **entry}` in
    /// `_merge_preserving_rich`: fields present in the newer entry
    /// win, absent fields keep the previous value.
    fn merge_game_entry(&mut self, id: u32, entry: &serde_json::Value) {
        let slot = self.games.entry(id).or_default();
        if let Some(name) = entry.get("name") {
            slot.name = name.as_str().map(|s| s.to_string());
        }
        if let Some(drm) = entry.get("drm") {
            slot.drm = Some(py_bool(drm));
        }
    }
}

fn data_type_name(value: &serde_json::Value) -> &'static str {
    use serde_json::Value;
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

// ── appid -> name caches (`_normalize_name_data`) ───────────────────
// Value-based per-entry normalization mirroring Python, including the
// `[appid, name]` pair-list form: malformed entries are skipped.

impl Metadata {
    fn merge_names_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<serde_json::Value>(label, reader) else {
            return;
        };
        use serde_json::Value;
        match &data {
            Value::Object(map) => {
                for (key, value) in map {
                    let Some(id) = parse_appid_str(key) else {
                        continue;
                    };
                    let name = match value {
                        Value::String(_) => value.clone(),
                        Value::Object(_) => value.get("name").cloned().unwrap_or(Value::Null),
                        _ => continue,
                    };
                    self.insert_name(id, &name);
                }
            }
            Value::Array(items) => {
                for item in items {
                    let (appid, name): (&Value, &Value) = match item {
                        Value::Object(_) => {
                            // Python: appid = get("appid") or get("app_id") or get("id")
                            let Some(appid) = ["appid", "app_id", "id"]
                                .iter()
                                .find_map(|k| item.get(*k).filter(|v| py_bool(v)))
                            else {
                                continue;
                            };
                            let Some(name) = item.get("name") else {
                                continue;
                            };
                            (appid, name)
                        }
                        Value::Array(pair) if pair.len() >= 2 => (&pair[0], &pair[1]),
                        _ => continue,
                    };
                    let Some(id) = appid_of(appid) else {
                        continue;
                    };
                    self.insert_name(id, name);
                }
            }
            _ => {
                tracing::warn!(
                    "appid name list: expected dict or list, got {}",
                    data_type_name(&data)
                );
            }
        }
    }

    /// Mirrors the `str(appid).isdigit() and name` gate plus
    /// `str(name)` coercion in `_normalize_name_data`.
    fn insert_name(&mut self, id: u32, name: &serde_json::Value) {
        if py_bool(name) {
            let text = py_str(name);
            if !text.is_empty() {
                self.names.insert(id, text);
            }
        }
    }
}

// ── ryuu_flags.json (`_load_ryuu_flags`) ────────────────────────────

impl Metadata {
    fn merge_ryuu_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<serde_json::Value>(label, reader) else {
            return;
        };
        // `_load_ryuu_flags`: keep only list/tuple values with >= 2
        // items, coercing the first two with `bool(...)` (we store
        // only the DRM flag at index 0).
        let serde_json::Value::Object(map) = &data else {
            tracing::warn!(
                "ryuu_flags.json: expected dict, got {}",
                data_type_name(&data)
            );
            return;
        };
        for (key, value) in map {
            let serde_json::Value::Array(flags) = value else {
                continue;
            };
            if flags.len() < 2 {
                continue;
            }
            if let Some(id) = parse_appid_str(key) {
                self.ryuu_drm.insert(id, py_bool(&flags[0]));
            }
        }
    }
}

// ── fallback depot keys (`load_provider`/`get_key`) ─────────────────

/// Mirrors `is_valid_key`: exactly 64 hex chars and not all zeros.
/// Applied only at lookup time (`get_key`), never during the merge.
fn valid_depot_key(value: &str) -> Option<String> {
    let key = value.trim().to_lowercase();
    if key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && key.trim_matches('0') != ""
    {
        Some(key)
    } else {
        None
    }
}

impl Metadata {
    fn merge_depotkeys_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<serde_json::Value>(label, reader) else {
            return;
        };
        let serde_json::Value::Object(map) = &data else {
            tracing::warn!("provider load failed for {label}: provider root must be an object");
            return;
        };
        use serde_json::Value;
        for (id, entry) in map {
            // `validate_provider_data` skips non-digit ids and entries
            // that are neither a plain key string nor an object; those
            // do not shadow earlier layers.
            if !is_valid_id(id) {
                continue;
            }
            let raw = match entry {
                // Plain-string form: `{"key": value}` via normalize_entry.
                Value::String(s) => s.trim().to_lowercase(),
                Value::Object(_) => py_str_or(entry.get("key")).trim().to_lowercase(),
                _ => continue,
            };
            // Store the raw trimmed/lowercased value (including "")
            // overwriting prior layers, mirroring `merged.update(...)`
            // in `load_provider`: an empty/invalid cache key shadows
            // the embedded seed and resolves to None at lookup.
            self.depot_keys.insert(id.clone(), raw);
        }
    }
}

/// Provider-DB refresh mirrors `sff/lua/provider.py`: the two
/// `PROVIDER_URLS` sources are tried in order and the validated DB is
/// written atomically to the writable cache; the due check and the
/// `provider_last_update_*` stamps mirror `provider_update_state` /
/// `_record_provider_update_attempt`.
const PROVIDER_URLS: [&str; 2] = [
    "https://raw.githubusercontent.com/KoriaPolis/Steam-Depot/main/fallback_depotkeys.json",
    "https://pub-d3ba7941fdf24c2c84da530b93221e1c.r2.dev/fallback_depotkeys.json",
];
/// `PROVIDER_REFRESH_INTERVAL_SECONDS` in `sff/lua/provider.py`.
const PROVIDER_REFRESH_INTERVAL_SECONDS: i64 = 6 * 60 * 60;

fn provider_cache_path(data_dir: &Path) -> PathBuf {
    data_dir
        .join("store_metadata")
        .join("fallback_depotkeys.json")
}

/// Mirrors `_provider_epoch`: parse a settings timestamp (stored as a
/// stringified epoch), invalid/missing values read as 0.
fn provider_epoch(value: Option<&str>) -> i64 {
    match value.and_then(|v| v.trim().parse::<f64>().ok()) {
        Some(f) if f.is_finite() && f > 0.0 => f as i64,
        _ => 0,
    }
}

/// Mirrors `provider_update_due`: due when there is no recorded
/// attempt yet, or the last attempt is at least 6 h old.
fn provider_update_due(settings: &Settings, now: i64) -> bool {
    let last_attempt = provider_epoch(
        settings
            .get_string(keys::PROVIDER_LAST_UPDATE_ATTEMPT)
            .as_deref(),
    );
    last_attempt == 0 || now - last_attempt >= PROVIDER_REFRESH_INTERVAL_SECONDS
}

/// Refresh the fallback depot-key DB when the last attempt is older
/// than 6 h; stamps the `provider_last_update_*` settings keys.
/// Runs only from the app's periodic timer (the cadence check itself
/// is the timer's job).
pub async fn maybe_refresh(http: &reqwest::Client, data_dir: &Path, settings: &mut Settings) {
    if !provider_update_due(settings, now_epoch()) {
        tracing::debug!("datasets: provider DB refresh not due; skipping");
        return;
    }
    let urls: Vec<String> = PROVIDER_URLS.iter().map(|u| u.to_string()).collect();
    maybe_refresh_with_urls(http, data_dir, settings, &urls).await;
}

async fn maybe_refresh_with_urls(
    http: &reqwest::Client,
    data_dir: &Path,
    settings: &mut Settings,
    urls: &[String],
) {
    tracing::debug!(
        "datasets: provider DB refresh starting ({} source(s))",
        urls.len()
    );
    let attempted_at = now_epoch();
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        match fetch_provider_db(http, url).await {
            Ok(cleaned) => {
                let target = provider_cache_path(data_dir);
                match atomic_write_provider_cache(&target, &cleaned) {
                    Ok(()) => {
                        tracing::debug!(
                            "datasets: provider DB refreshed from {url} ({} entries) -> {}",
                            cleaned.len(),
                            target.display()
                        );
                        record_provider_update_attempt(settings, attempted_at, true, "");
                        return;
                    }
                    Err(err) => {
                        tracing::debug!(
                            "datasets: could not write provider DB cache {}: {err}",
                            target.display()
                        );
                        errors.push(format!("{}: {err}", target.display()));
                    }
                }
            }
            Err(err) => {
                tracing::debug!("datasets: provider DB fetch from {url} failed: {err}");
                errors.push(format!("{url}: {err}"));
            }
        }
    }
    let error = errors
        .iter()
        .filter(|e| !e.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
    if !error.is_empty() {
        tracing::warn!("datasets: provider DB refresh failed: {error}");
    }
    record_provider_update_attempt(settings, attempted_at, false, &error);
}

/// Mirrors `_record_provider_update_attempt`: always stamps attempt +
/// check; success also stamps success and clears the error, failure
/// records the joined error text.
fn record_provider_update_attempt(
    settings: &mut Settings,
    attempted_at: i64,
    ok: bool,
    error: &str,
) {
    let stamp = attempted_at.to_string();
    settings.set_string(keys::PROVIDER_LAST_UPDATE_ATTEMPT, &stamp);
    settings.set_string(keys::PROVIDER_LAST_UPDATE_CHECK, &stamp);
    if ok {
        settings.set_string(keys::PROVIDER_LAST_UPDATE_SUCCESS, &stamp);
        settings.set_string(keys::PROVIDER_LAST_UPDATE_ERROR, "");
    } else {
        let error = if error.trim().is_empty() {
            "Provider update failed"
        } else {
            error
        };
        settings.set_string(keys::PROVIDER_LAST_UPDATE_ERROR, error);
    }
    if let Err(err) = settings.save() {
        tracing::warn!("Failed to save settings after provider update stamp: {err}");
    }
}

async fn fetch_provider_db(
    http: &reqwest::Client,
    url: &str,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    let resp = http
        .get(url)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    // Python `download_provider_update` accepts exactly HTTP 200.
    if resp.status().as_u16() != 200 {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    validate_provider_data(&data)
}

/// Transliteration of `normalize_entry` + `validate_provider_data`:
/// the root must be an object; entries keep only
/// `key`/`name`/`kind` (+ parent fields for non-root kinds), keys are
/// trimmed/lowercased, names are single-line and capped at 160 chars.
/// Scalar field values are coerced with Python `str()` semantics
/// (`str(value or "")`); entries are returned sorted by numeric id,
/// mirroring Python's `sorted(..., key=lambda kv: int(kv[0]))`.
fn validate_provider_data(
    data: &serde_json::Value,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    use serde_json::Value;
    let Value::Object(map) = data else {
        return Err("provider root must be an object".to_string());
    };
    const ALLOWED_KINDS: [&str; 6] = ["game", "software", "dlc", "depot", "dlc_depot", "unknown"];
    const ROOT_KINDS: [&str; 2] = ["game", "software"];

    // `_clean_text`: `str(value or "")`, CR/LF → space, strip, [:160].
    let clean_text = |value: Option<&Value>| -> String {
        py_str_or(value)
            .replace('\r', " ")
            .replace('\n', " ")
            .trim()
            .chars()
            .take(160)
            .collect()
    };

    let mut cleaned: Vec<(String, Value)> = Vec::new();
    for (item_id, value) in map {
        if !is_valid_id(item_id) {
            continue;
        }
        let mut owned = serde_json::Map::new();
        let fields: &serde_json::Map<String, Value> = match value {
            Value::String(s) => {
                owned.insert("key".to_string(), Value::String(s.clone()));
                &owned
            }
            Value::Object(o) => o,
            _ => continue,
        };
        let raw_key = py_str_or(fields.get("key")).trim().to_lowercase();
        // `str(value.get("kind") or "unknown")`: missing/falsy → "unknown".
        let kind_text = py_str_or(fields.get("kind"));
        let kind_text = if kind_text.is_empty() {
            "unknown".to_string()
        } else {
            kind_text
        };
        let mut kind = kind_text.trim().to_lowercase();
        if !ALLOWED_KINDS.contains(&kind.as_str()) {
            kind = "unknown".to_string();
        }
        let name = clean_text(fields.get("name"));
        let mut parent_appid = py_str_or(fields.get("parent_appid")).trim().to_string();
        if !parent_appid.is_empty() && !is_valid_id(&parent_appid) {
            parent_appid.clear();
        }
        let parent_name = clean_text(fields.get("parent_name"));

        let is_root = ROOT_KINDS.contains(&kind.as_str());
        let mut out = serde_json::Map::new();
        out.insert("key".to_string(), Value::String(raw_key));
        out.insert("name".to_string(), Value::String(name));
        out.insert("kind".to_string(), Value::String(kind));
        if !is_root {
            if !parent_appid.is_empty() {
                out.insert("parent_appid".to_string(), Value::String(parent_appid));
            }
            if !parent_name.is_empty() {
                out.insert("parent_name".to_string(), Value::String(parent_name));
            }
        }
        cleaned.push((item_id.clone(), Value::Object(out)));
    }
    cleaned.sort_by(|a, b| numeric_id_cmp(&a.0, &b.0));
    Ok(cleaned)
}

/// Numeric ordering for digit-string ids (`int(kv[0])` in Python),
/// without overflowing on very long ids.
fn numeric_id_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Render cleaned provider entries as JSON text preserving the
/// numeric key order (Python `json.dump` writes the numerically
/// sorted dict in insertion order; a `serde_json::Map` would
/// re-sort the keys lexicographically).
fn provider_data_to_json_text(entries: &[(String, serde_json::Value)]) -> String {
    let mut out = String::from("{\n");
    for (index, (id, value)) in entries.iter().enumerate() {
        let body = serde_json::to_string_pretty(value).unwrap_or_else(|_| "null".to_string());
        let indented = body.replace('\n', "\n  ");
        out.push_str(&format!(
            "  {}: {indented}",
            serde_json::to_string(id).unwrap_or_default()
        ));
        if index + 1 < entries.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("}\n");
    out
}

/// Write the provider cache atomically (temp file in the same
/// directory, then rename), mirroring `atomic_save_provider`.
fn atomic_write_provider_cache(
    path: &Path,
    entries: &[(String, serde_json::Value)],
) -> Result<(), String> {
    atomic_write_text(path, &provider_data_to_json_text(entries))
}

fn atomic_write_text(path: &Path, text: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "fallback_depotkeys.json".to_string());
    let tmp_path = parent.join(format!("{file_name}.{}.{nanos}.tmp", std::process::id()));
    let write = || -> Result<(), String> {
        std::fs::write(&tmp_path, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
        Ok(())
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use neomidra_core::settings::keys;
    use std::sync::Once;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    static MOCK_KEYRING: Once = Once::new();

    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
            #[cfg(windows)]
            {
                let entry =
                    keyring::Entry::new_with_target("sff_tool", "sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode([7u8; 32])).unwrap();
            }
            #[cfg(not(windows))]
            {
                let entry = keyring::Entry::new("sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode([7u8; 32])).unwrap();
            }
        });
    }

    fn test_settings(dir: &Path) -> Settings {
        force_mock_keyring();
        std::fs::write(dir.join(".sff_encryption_key"), STANDARD.encode([7u8; 32])).unwrap();
        Settings::load(dir)
    }

    #[test]
    fn embedded_metadata_loads() {
        let dir = tempfile::tempdir().unwrap();
        let md = Metadata::load(dir.path());
        // Pinned from the copied games.json.gz / ryuu_flags.json.gz:
        // appid 400 is "Portal" with ryuu flags [false, false]; appid
        // 1900 ("Earth 2160") has ryuu flags [true, false].
        assert_eq!(md.app_name(400).as_deref(), Some("Portal"));
        assert!(!md.drm_flag(400));
        assert!(md.drm_flag(1900));
        assert_eq!(md.app_name(999_999_999), None);
        assert!(!md.drm_flag(999_999_999));
    }

    #[test]
    fn writable_cache_overrides_embedded() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        // Python's refresh writes games.json as a list of per-appid
        // dicts (the entry dict wholesale replaces the embedded one
        // field-by-field, like `{**base, **entry}`). Appid 1620
        // ("Jagged Alliance 2 Gold") is pinned from the copied
        // games.json.gz and has no ryuu_flags entry, so no ryuu
        // overlay applies over the cache value (Python applies ryuu
        // flags over games.json after load).
        std::fs::write(
            cache_dir.join("games.json"),
            r#"[{"appid": 1620, "drm": true}]"#,
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert!(md.drm_flag(1620));
        // The cache entry has no name, so the embedded name survives.
        assert_eq!(md.app_name(1620).as_deref(), Some("Jagged Alliance 2 Gold"));
    }

    #[test]
    fn ryuu_flags_cache_overrides_embedded() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(
            cache_dir.join("ryuu_flags.json"),
            r#"{"400": [true, false]}"#,
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert!(md.drm_flag(400));
    }

    #[test]
    fn depot_key_lookup_from_fallback_db() {
        let dir = tempfile::tempdir().unwrap();
        let md = Metadata::load(dir.path());
        // Pinned from the copied fallback_depotkeys.json.gz: depot "1"
        // ("Base Goldsrc Shared Content") has this key; depot "0" has
        // an empty key in the seed and must not resolve.
        let key = md.depot_key_hex("1").expect("depot 1 key present");
        assert_eq!(
            key,
            "b465d45ab2a7c396f7d1c08a6644e68529ec86b14da77e18588abbbcd2412060"
        );
        assert_eq!(key.len(), 64);
        assert_eq!(md.depot_key_hex("0"), None);
        assert_eq!(md.depot_key_hex("999999999"), None);
    }

    #[test]
    fn writable_provider_cache_overrides_embedded() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        let replacement = "a".repeat(64);
        std::fs::write(
            cache_dir.join("fallback_depotkeys.json"),
            format!(r#"{{"1": "{replacement}"}}"#),
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert_eq!(md.depot_key_hex("1").as_deref(), Some(replacement.as_str()));
    }

    #[test]
    fn legacy_python_provider_cache_is_reused() {
        let dir = tempfile::tempdir().unwrap();
        // A frozen Python install keeps its writable provider cache at
        // <data_dir>/_internal/sff/lua/fallback_depotkeys.json.
        let legacy_dir = dir.path().join("_internal").join("sff").join("lua");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_key = "b".repeat(64);
        std::fs::write(
            legacy_dir.join("fallback_depotkeys.json"),
            format!(r#"{{"2": "{legacy_key}"}}"#),
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert_eq!(md.depot_key_hex("2").as_deref(), Some(legacy_key.as_str()));
    }

    #[test]
    fn depot_key_empty_cache_entry_shadows_embedded() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        // Python `load_provider` merges whole validated entries
        // (`merged.update`), so an empty/invalid cached key shadows
        // the embedded seed and `get_key` then reports no key — a
        // stale embedded key must not leak through.
        std::fs::write(
            cache_dir.join("fallback_depotkeys.json"),
            r#"{"1": "", "2": {"key": "not-a-valid-key"}}"#,
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert_eq!(md.depot_key_hex("1"), None);
        assert_eq!(md.depot_key_hex("2"), None);
    }

    #[test]
    fn malformed_entries_skipped_per_entry() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        // games.json list form: non-object items, missing/falsy appid
        // and a numeric name are tolerated per entry; the good entry
        // (string appid) still merges.
        std::fs::write(
            cache_dir.join("games.json"),
            r#"["junk", 42, {"name": "No Appid"}, {"appid": 0, "drm": true},
                 {"appid": "1620", "drm": true}, {"appid": 8780, "name": 5}]"#,
        )
        .unwrap();
        // Names list form incl. [appid, name] pairs (`_normalize_name_data`).
        std::fs::write(
            cache_dir.join("games_appid.json"),
            r#"[[999000001, "Pair Game"], {"appid": 999000002, "name": "Object Game"},
                 {"appid": "bad", "name": "Skip Me"}, "junk", [1]]"#,
        )
        .unwrap();
        // Ryuu: only array values with >= 2 items count.
        std::fs::write(
            cache_dir.join("ryuu_flags.json"),
            r#"{"1620": [true], "8780": "nope", "570": [true, false]}"#,
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert!(md.drm_flag(1620));
        assert_eq!(md.app_name(1620).as_deref(), Some("Jagged Alliance 2 Gold"));
        // Pair-form and object-form names resolve.
        assert_eq!(md.app_name(999_000_001).as_deref(), Some("Pair Game"));
        assert_eq!(md.app_name(999_000_002).as_deref(), Some("Object Game"));
        // Cache ryuu [true, false] for 570 wins over the embedded
        // [false, false]; 8780's malformed ryuu entry is ignored and
        // it has no drm anywhere (pinned: in games.json.gz, not in
        // ryuu_flags.json.gz).
        assert!(md.drm_flag(570));
        assert!(!md.drm_flag(8780));
    }

    #[test]
    fn validate_provider_data_normalizes_and_sorts() {
        let data = serde_json::json!({
            "10": {"key": "ABCDEF", "name": "Root Game", "kind": "game",
                   "parent_appid": "5", "parent_name": "Dropped Parent"},
            "2": {"key": 123, "name": true, "kind": "depot",
                  "parent_appid": 400, "parent_name": 999},
            "bad-id": {"key": "abc"},
            "3": "PLAINKEY",
            "4": {"key": "k4", "name": ["non", "scalar"], "kind": "weird"},
            "5": {"key": "k5", "name": "x".repeat(200), "kind": "dlc"},
            "6": {"key": "k6", "name": "Kind Number", "kind": 123}
        });
        let entries = validate_provider_data(&data).unwrap();
        let text = provider_data_to_json_text(&entries);
        let written: serde_json::Value = serde_json::from_str(&text).unwrap();
        let get = |id: &str| written.get(id).expect("entry present");

        // Root kinds drop parent fields; key is lowercased.
        assert_eq!(get("10")["key"], "abcdef");
        assert!(get("10").get("parent_appid").is_none());
        assert!(get("10").get("parent_name").is_none());
        // Python str() coercion for scalar key/name/parent fields.
        assert_eq!(get("2")["key"], "123");
        assert_eq!(get("2")["name"], "True");
        assert_eq!(get("2")["parent_appid"], "400");
        assert_eq!(get("2")["parent_name"], "999");
        // Plain-string entries become {"key": ...} with defaults.
        assert_eq!(get("3")["key"], "plainkey");
        assert_eq!(get("3")["name"], "");
        assert_eq!(get("3")["kind"], "unknown");
        // Non-scalar name is dropped; unknown kind coerces to "unknown".
        assert_eq!(get("4")["name"], "");
        assert_eq!(get("4")["kind"], "unknown");
        // Names are capped at 160 chars (`_clean_text`).
        assert_eq!(get("5")["name"].as_str().unwrap().len(), 160);
        assert_eq!(get("5")["kind"], "dlc");
        // Numeric kind coerces via str() then falls back to "unknown".
        assert_eq!(get("6")["kind"], "unknown");
        // Invalid ids are skipped entirely.
        assert!(written.get("bad-id").is_none());
        // Non-object roots are rejected (Python ValueError).
        assert!(validate_provider_data(&serde_json::json!([])).is_err());

        // Written JSON keys are in numeric (not lexicographic) order.
        let pos = |id: &str| text.find(&format!("\"{id}\"")).unwrap();
        assert!(pos("2") < pos("3"));
        assert!(pos("3") < pos("4"));
        assert!(pos("4") < pos("5"));
        assert!(pos("5") < pos("6"));
        assert!(pos("6") < pos("10"));
    }

    #[tokio::test]
    async fn refresh_not_due_skips_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(dir.path());
        let attempt = now_epoch().to_string();
        settings.set_string(keys::PROVIDER_LAST_UPDATE_ATTEMPT, &attempt);

        let http = reqwest::Client::new();
        maybe_refresh(&http, dir.path(), &mut settings).await;

        // A fresh attempt means nothing is fetched or re-stamped.
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_ATTEMPT),
            Some(attempt)
        );
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_SUCCESS),
            None
        );
        assert!(
            !dir.path()
                .join("store_metadata")
                .join("fallback_depotkeys.json")
                .exists()
        );
    }

    #[tokio::test]
    async fn refresh_due_success_stamps_and_writes_cache() {
        let server = MockServer::start().await;
        let key = "c".repeat(64);
        Mock::given(method("GET"))
            .and(path("/fallback_depotkeys.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "42": {"key": key, "name": "Depot 42", "kind": "depot",
                       "parent_appid": "400", "parent_name": "Portal"}
            })))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(dir.path());
        let url = format!("{}/fallback_depotkeys.json", server.uri());

        let http = reqwest::Client::new();
        maybe_refresh_with_urls(&http, dir.path(), &mut settings, &[url]).await;

        let attempt = settings.get_string(keys::PROVIDER_LAST_UPDATE_ATTEMPT);
        assert!(attempt.is_some());
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_CHECK),
            attempt
        );
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_SUCCESS),
            attempt
        );
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_ERROR),
            Some(String::new())
        );

        let md = Metadata::load(dir.path());
        assert_eq!(md.depot_key_hex("42").as_deref(), Some(key.as_str()));
    }

    #[tokio::test]
    async fn refresh_due_failure_stamps_attempt_and_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/fallback_depotkeys.json"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let mut settings = test_settings(dir.path());
        let url = format!("{}/fallback_depotkeys.json", server.uri());

        let http = reqwest::Client::new();
        maybe_refresh_with_urls(&http, dir.path(), &mut settings, &[url]).await;

        let attempt = settings.get_string(keys::PROVIDER_LAST_UPDATE_ATTEMPT);
        assert!(attempt.is_some());
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_CHECK),
            attempt
        );
        assert_eq!(
            settings.get_string(keys::PROVIDER_LAST_UPDATE_SUCCESS),
            None
        );
        let err = settings
            .get_string(keys::PROVIDER_LAST_UPDATE_ERROR)
            .expect("error stamped");
        assert!(!err.is_empty(), "error must be recorded");
        assert!(
            !dir.path()
                .join("store_metadata")
                .join("fallback_depotkeys.json")
                .exists()
        );
    }
}
