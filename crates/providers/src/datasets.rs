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
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// Embedded seeds, copied from `store_metadata/` in the Python tree plus
// `sff/lua/fallback_depotkeys.json.gz`. `dlc_appid.json.gz` and
// `topselling.json.gz` are copied alongside but deliberately not
// embedded: nothing consumes them through `Metadata` yet.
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
    pub fn load(data_dir: &Path) -> Metadata {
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
        self.depot_keys.get(depot_id).cloned()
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
fn py_bool(value: &serde_json::Value) -> bool {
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

#[derive(Deserialize)]
#[serde(untagged)]
enum GamesData {
    List(Vec<GameEntry>),
    Map(BTreeMap<String, GameEntry>),
}

#[derive(Deserialize, Default)]
struct GameEntry {
    #[serde(default)]
    appid: Option<serde_json::Value>,
    #[serde(default)]
    name: Option<serde_json::Value>,
    #[serde(default)]
    drm: Option<serde_json::Value>,
}

impl Metadata {
    fn merge_games_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<GamesData>(label, reader) else {
            return;
        };
        match data {
            GamesData::List(entries) => {
                for entry in entries {
                    if let Some(id) = entry.appid.as_ref().and_then(appid_of) {
                        self.merge_game_entry(id, entry);
                    }
                }
            }
            GamesData::Map(entries) => {
                for (key, entry) in entries {
                    if let Some(id) =
                        parse_appid_str(&key).or_else(|| entry.appid.as_ref().and_then(appid_of))
                    {
                        self.merge_game_entry(id, entry);
                    }
                }
            }
        }
    }

    /// Field-wise overlay like `{**base, **entry}` in
    /// `_merge_preserving_rich`: fields present in the newer entry
    /// win, absent fields keep the previous value.
    fn merge_game_entry(&mut self, id: u32, entry: GameEntry) {
        let slot = self.games.entry(id).or_default();
        if let Some(name) = &entry.name {
            slot.name = name.as_str().map(|s| s.to_string());
        }
        if let Some(drm) = &entry.drm {
            slot.drm = Some(py_bool(drm));
        }
    }
}

// ── appid -> name caches (`_normalize_name_data`) ───────────────────

#[derive(Deserialize)]
#[serde(untagged)]
enum NameData {
    Map(BTreeMap<String, NameVal>),
    List(Vec<NameItem>),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NameVal {
    Str(String),
    Obj {
        #[serde(default)]
        name: Option<String>,
    },
}

#[derive(Deserialize)]
struct NameItem {
    #[serde(default)]
    appid: Option<serde_json::Value>,
    #[serde(default)]
    app_id: Option<serde_json::Value>,
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(default)]
    name: Option<String>,
}

impl Metadata {
    fn merge_names_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<NameData>(label, reader) else {
            return;
        };
        let mut insert = |id: u32, name: String| {
            if !name.is_empty() {
                self.names.insert(id, name);
            }
        };
        match data {
            NameData::Map(entries) => {
                for (key, value) in entries {
                    let Some(id) = parse_appid_str(&key) else {
                        continue;
                    };
                    let name = match value {
                        NameVal::Str(s) => s,
                        NameVal::Obj { name } => name.unwrap_or_default(),
                    };
                    insert(id, name);
                }
            }
            NameData::List(items) => {
                for item in items {
                    // Python: appid = get("appid") or get("app_id") or get("id")
                    let raw = item
                        .appid
                        .as_ref()
                        .filter(|v| py_bool(v))
                        .or_else(|| item.app_id.as_ref().filter(|v| py_bool(v)))
                        .or_else(|| item.id.as_ref().filter(|v| py_bool(v)));
                    let (Some(raw), Some(name)) = (raw, item.name) else {
                        continue;
                    };
                    if let Some(id) = appid_of(raw) {
                        insert(id, name);
                    }
                }
            }
        }
    }
}

// ── ryuu_flags.json (`_load_ryuu_flags`) ────────────────────────────

impl Metadata {
    fn merge_ryuu_reader(&mut self, label: &str, reader: impl Read) {
        let Some(data) = parse_json::<BTreeMap<String, Vec<serde_json::Value>>>(label, reader)
        else {
            return;
        };
        for (key, value) in data {
            if value.len() < 2 {
                continue;
            }
            if let Some(id) = parse_appid_str(&key) {
                self.ryuu_drm.insert(id, py_bool(&value[0]));
            }
        }
    }
}

// ── fallback depot keys (`load_provider`/`get_key`) ─────────────────

#[derive(Deserialize)]
#[serde(untagged)]
enum DepotEntry {
    Str(String),
    Obj {
        #[serde(default)]
        key: Option<String>,
    },
}

/// Mirrors `is_valid_key`: exactly 64 hex chars and not all zeros.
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
        let Some(data) = parse_json::<BTreeMap<String, DepotEntry>>(label, reader) else {
            return;
        };
        for (id, entry) in data {
            let raw = match entry {
                DepotEntry::Str(s) => s,
                DepotEntry::Obj { key } => key.unwrap_or_default(),
            };
            if let Some(key) = valid_depot_key(&raw) {
                self.depot_keys.insert(id, key);
            }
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
    let attempted_at = now_epoch();
    let mut errors: Vec<String> = Vec::new();
    for url in urls {
        match fetch_provider_db(http, url).await {
            Ok(cleaned) => {
                let target = provider_cache_path(data_dir);
                match atomic_write_json(&target, &cleaned) {
                    Ok(()) => {
                        record_provider_update_attempt(settings, attempted_at, true, "");
                        return;
                    }
                    Err(err) => errors.push(format!("{}: {err}", target.display())),
                }
            }
            Err(err) => errors.push(format!("{url}: {err}")),
        }
    }
    let error = errors
        .iter()
        .filter(|e| !e.trim().is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("; ");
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

async fn fetch_provider_db(http: &reqwest::Client, url: &str) -> Result<serde_json::Value, String> {
    let resp = http
        .get(url)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    let data: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    validate_provider_data(&data)
}

/// Transliteration of `normalize_entry` + `validate_provider_data`:
/// the root must be an object; entries keep only
/// `key`/`name`/`kind` (+ parent fields for non-root kinds), keys are
/// trimmed/lowercased, names are single-line and capped at 160 chars.
fn validate_provider_data(data: &serde_json::Value) -> Result<serde_json::Value, String> {
    use serde_json::Value;
    let Value::Object(map) = data else {
        return Err("provider root must be an object".to_string());
    };
    const ALLOWED_KINDS: [&str; 6] = ["game", "software", "dlc", "depot", "dlc_depot", "unknown"];
    const ROOT_KINDS: [&str; 2] = ["game", "software"];

    let clean_text = |value: Option<&Value>| -> String {
        let text = value.and_then(|v| v.as_str()).unwrap_or("");
        text.replace('\r', " ")
            .replace('\n', " ")
            .trim()
            .chars()
            .take(160)
            .collect()
    };

    let mut cleaned = serde_json::Map::new();
    for (item_id, value) in map {
        if !is_valid_id(item_id) {
            continue;
        }
        let fields: &serde_json::Map<String, Value>;
        let mut owned: serde_json::Map<String, Value>;
        let key_raw: String;
        match value {
            Value::String(s) => {
                owned = serde_json::Map::new();
                key_raw = s.clone();
                owned.insert("key".to_string(), Value::String(key_raw));
                fields = &owned;
            }
            Value::Object(o) => fields = o,
            _ => continue,
        }
        let raw_key = fields
            .get("key")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        let mut kind = fields
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        if !ALLOWED_KINDS.contains(&kind.as_str()) {
            kind = "unknown".to_string();
        }
        let name = clean_text(fields.get("name"));
        let mut parent_appid = fields
            .get("parent_appid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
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
        cleaned.insert(item_id.clone(), Value::Object(out));
    }
    Ok(Value::Object(cleaned))
}

/// Atomic JSON write (temp file in the same directory, then rename),
/// mirroring `_atomic_json_write` / `atomic_save_provider`.
fn atomic_write_json(path: &Path, data: &serde_json::Value) -> Result<(), String> {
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
        let text = format!(
            "{}\n",
            serde_json::to_string_pretty(data).map_err(|e| e.to_string())?
        );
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
