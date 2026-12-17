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

//! Bundled store metadata (games/names/ryuu DRM flags): a packed
//! embedded base (binary-search point lookups over static bytes —
//! zero parse at startup) overlaid with the writable cache under
//! `<data_dir>/store_metadata/`. Port of
//! `sff/game_list_fallback.py` (store metadata). (games.json is the
//! one dataset with no embedded seed — see below.)
//!
//! The embedded packs (`names.pack`/`ryuu.pack`) are generated from
//! the gz seeds by `pack_embedded()` (see the pack-format section
//! below); regenerate with
//! `cargo run -p neomidra-providers --example pack_metadata`.
//! Cache layers parse into overlay maps only, so a Python-install
//! cache present in the data dir corrects embedded answers once the
//! background overlay load lands — never before, never blocking.
//!
//! There is deliberately no fallback depot-key database: depot keys
//! come from provider bundles (and, for the free cascade, the live
//! Trionine dump), never from a bundled key DB.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

// Embedded seeds, copied from `store_metadata/` in the Python tree.
// games.json deliberately has no embedded seed: its seed carried no
// `drm` field at all (ryuu_flags is the DRM source) and 99.8% of its
// names are duplicated in games_appid.json, so it loads from the
// writable cache only.
const EMBEDDED_GAMES_APPID_GZ: &[u8] = include_bytes!("../assets/games_appid.json.gz");
const EMBEDDED_SOFTWARE_APPID_GZ: &[u8] = include_bytes!("../assets/software_appid.json.gz");
const EMBEDDED_RYUU_FLAGS_GZ: &[u8] = include_bytes!("../assets/ryuu_flags.json.gz");
const EMBEDDED_NAMES_PACK: &[u8] = include_bytes!("../assets/names.pack");
const EMBEDDED_RYUU_PACK: &[u8] = include_bytes!("../assets/ryuu.pack");

/// Bundled store metadata: packed embedded base + writable-cache
/// overlays.
///
/// Precedence mirrors `sff/game_list_fallback.py` +
/// `sff/lua/provider.py`: the embedded pack is the base layer and
/// the writable cache under `<data_dir>/store_metadata/` (plain JSON
/// preferred over `.gz`, as in `_resolve_metadata_file`) overrides it
/// per entry. Existing Python-install cache files in the same data
/// dir are reused, including the legacy provider-cache locations.
/// games.json is the exception: no embedded seed, so a fresh install
/// takes games.json names/DRM only from a writable cache if one is
/// present (its names are covered by games_appid and its DRM was
/// always empty — ryuu_flags carries DRM).
pub struct Metadata {
    games: HashMap<u32, GameInfo>,
    cache_names: HashMap<u32, String>,
    cache_ryuu: HashMap<u32, bool>,
    embedded_names: &'static [u8],
    embedded_ryuu: &'static [u8],
}

/// Truly empty metadata (no embedded base, no overlays): the test/default
/// semantics `Metadata::default()` has always had. Production boot uses
/// [`Metadata::embedded`] instead.
impl Default for Metadata {
    fn default() -> Self {
        Self {
            games: HashMap::new(),
            cache_names: HashMap::new(),
            cache_ryuu: HashMap::new(),
            embedded_names: b"",
            embedded_ryuu: b"",
        }
    }
}

#[derive(Default)]
struct GameInfo {
    name: Option<String>,
    drm: Option<bool>,
}

impl Metadata {
    /// Embedded packed base only: no IO, no parse. Lookups answer
    /// from the static packs immediately; writable-cache overlays are
    /// empty until a [`Metadata::load`] (background task) lands them.
    pub fn embedded() -> Metadata {
        Self {
            games: HashMap::new(),
            cache_names: HashMap::new(),
            cache_ryuu: HashMap::new(),
            embedded_names: EMBEDDED_NAMES_PACK,
            embedded_ryuu: EMBEDDED_RYUU_PACK,
        }
    }

    /// Whether any writable-cache dataset file resolves under
    /// `<data_dir>/store_metadata/`. Lets the startup task skip the
    /// overlay parse entirely on fresh installs.
    pub fn cache_present(data_dir: &Path) -> bool {
        let store_dir = data_dir.join("store_metadata");
        [
            "games.json",
            "games_appid.json",
            "software_appid.json",
            "ryuu_flags.json",
        ]
        .iter()
        .any(|name| resolve_metadata_file(&store_dir, name).is_some())
    }

    /// Embedded packed base plus every writable-cache layer, merged in
    /// the historical order. Share the result behind an `Arc`; the
    /// cache parse is the only cost, mirroring Python's parse-once
    /// memoization in `ensure_loaded`.
    pub fn load(data_dir: &Path) -> Metadata {
        tracing::debug!(
            "datasets: loading metadata (packed embedded + cache under {})",
            data_dir.display()
        );
        let mut md = Metadata::embedded();
        let store_dir = data_dir.join("store_metadata");

        if let Some(path) = resolve_metadata_file(&store_dir, "games.json") {
            if let Some(reader) = file_reader(&path) {
                md.merge_games_reader(&format!("games.json ({})", path.display()), reader);
            }
        }

        for fname in ["games_appid.json", "software_appid.json"] {
            if let Some(path) = resolve_metadata_file(&store_dir, fname) {
                if let Some(reader) = file_reader(&path) {
                    merge_names_into(
                        &mut md.cache_names,
                        &format!("{fname} ({})", path.display()),
                        reader,
                    );
                }
            }
        }

        if let Some(path) = resolve_metadata_file(&store_dir, "ryuu_flags.json") {
            if let Some(reader) = file_reader(&path) {
                merge_ryuu_into(
                    &mut md.cache_ryuu,
                    &format!("ryuu_flags.json ({})", path.display()),
                    reader,
                );
            }
        }

        tracing::debug!(
            "datasets: loaded ({} cached games, {} cached names, {} cached ryuu flags; embedded {} names, {} ryuu flags)",
            md.games.len(),
            md.cache_names.len(),
            md.cache_ryuu.len(),
            packed_count(md.embedded_names),
            packed_count(md.embedded_ryuu)
        );
        md
    }

    /// Mirrors `get_game_drm`: Ryuu flags are the source of truth and
    /// overlay any `drm` field from games.json; unknown appids are
    /// not DRM-locked. Cache ryuu beats packed embedded ryuu; an
    /// explicit packed `false` still wins over `games.json` drm.
    pub fn drm_flag(&self, app_id: u32) -> bool {
        if let Some(drm) = self.cache_ryuu.get(&app_id) {
            return *drm;
        }
        if let Some(drm) = packed_drm(self.embedded_ryuu, app_id) {
            return drm;
        }
        warn_corrupt_pack_once(self.embedded_ryuu);
        self.games
            .get(&app_id)
            .and_then(|game| game.drm)
            .unwrap_or(false)
    }

    /// Mirrors `get_app_name`: the games.json (cache-loaded) name
    /// wins, then the appid->name caches (`games_appid.json` +
    /// `software_appid.json`), then the packed embedded names.
    pub fn app_name(&self, app_id: u32) -> Option<String> {
        if let Some(game) = self.games.get(&app_id) {
            if let Some(name) = &game.name {
                if !name.is_empty() {
                    return Some(name.clone());
                }
            }
        }
        if let Some(name) = self.cache_names.get(&app_id) {
            return Some(name.clone());
        }
        let packed = packed_name(self.embedded_names, app_id);
        if packed.is_none() {
            warn_corrupt_pack_once(self.embedded_names);
        }
        packed.map(str::to_string)
    }
}

// ── Packed embedded format (v1) ─────────────────────────────────────
// Little-endian throughout; reads go through `from_le_bytes` on
// slices, never transmute, so alignment is irrelevant.
//
// names pack: magic "NMPK", version u32, count u32, blob_len u32,
//   then count × {appid u32, offset u32} sorted by appid, then the
//   name blob. Entry i's length is offset[i+1] − offset[i] (last:
//   blob_len − offset).
// ryuu pack: magic "NRPK", version u32, count u32, then
//   count × {appid u32, drm u32} sorted by appid.

const PACK_VERSION: u32 = 1;
const NAMES_HEADER_LEN: usize = 16;
const RYUU_HEADER_LEN: usize = 12;

fn pack_u32(pack: &[u8], off: usize) -> Option<u32> {
    let bytes = pack.get(off..off + 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

/// Warn at most once per process when a non-empty embedded pack
/// fails validation (misses then behave as empty, never panic).
fn warn_corrupt_pack_once(pack: &[u8]) {
    if pack.is_empty() || packed_count(pack) > 0 {
        return;
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            "datasets: embedded packed metadata failed validation; treating it as empty"
        );
    });
}

/// Entry count from either pack header; 0 when the header is invalid
/// or the declared body does not fit in the slice.
pub(crate) fn packed_count(pack: &[u8]) -> u32 {
    let Some(version) = pack_u32(pack, 4) else {
        return 0;
    };
    if version != PACK_VERSION {
        return 0;
    }
    let Some(count) = pack_u32(pack, 8) else {
        return 0;
    };
    let body = (count as usize).checked_mul(8).unwrap_or(usize::MAX);
    if pack.starts_with(b"NMPK") {
        let Some(blob_len) = pack_u32(pack, 12) else {
            return 0;
        };
        let fits = NAMES_HEADER_LEN
            .checked_add(body)
            .and_then(|n| n.checked_add(blob_len as usize))
            .is_some_and(|total| total == pack.len());
        if fits { count } else { 0 }
    } else if pack.starts_with(b"NRPK") {
        let fits = RYUU_HEADER_LEN
            .checked_add(body)
            .is_some_and(|total| total == pack.len());
        if fits { count } else { 0 }
    } else {
        0
    }
}

fn pack_binary_search<F>(count: u32, mut appid_at: F, id: u32) -> Option<usize>
where
    F: FnMut(usize) -> Option<u32>,
{
    let (mut lo, mut hi) = (0usize, count as usize);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match appid_at(mid) {
            Some(mid_id) if mid_id < id => lo = mid + 1,
            Some(mid_id) if mid_id > id => hi = mid,
            Some(_) => return Some(mid),
            None => return None,
        }
    }
    None
}

/// Point lookup in a names pack. `None` on miss or invalid pack.
pub(crate) fn packed_name(pack: &[u8], id: u32) -> Option<&str> {
    if !pack.starts_with(b"NMPK") {
        return None;
    }
    let count = packed_count(pack);
    if count == 0 {
        return None;
    }
    let blob_len = pack_u32(pack, 12)? as usize;
    let index_start = NAMES_HEADER_LEN;
    let blob_start = index_start + count as usize * 8;
    let at = |field: usize| pack_u32(pack, index_start + field);
    let idx = pack_binary_search(count, |i| at(i * 8), id)?;
    let offset = at(idx * 8 + 4)? as usize;
    let end = if idx + 1 < count as usize {
        at((idx + 1) * 8 + 4)? as usize
    } else {
        blob_len
    };
    let blob = pack.get(blob_start..blob_start + blob_len)?;
    std::str::from_utf8(blob.get(offset..end)?).ok()
}

/// Point lookup in a ryuu pack; explicit `false` entries return `Some(false)`.
pub(crate) fn packed_drm(pack: &[u8], id: u32) -> Option<bool> {
    if !pack.starts_with(b"NRPK") {
        return None;
    }
    let count = packed_count(pack);
    if count == 0 {
        return None;
    }
    let idx = pack_binary_search(count, |i| pack_u32(pack, RYUU_HEADER_LEN + i * 8), id)?;
    let drm = pack_u32(pack, RYUU_HEADER_LEN + idx * 8 + 4)?;
    Some(drm != 0)
}

fn pack_names(names: &HashMap<u32, String>) -> Vec<u8> {
    let mut ids: Vec<u32> = names.keys().copied().collect();
    ids.sort_unstable();
    let blob_len: usize = ids.iter().map(|id| names[id].len()).sum();
    let mut out = Vec::with_capacity(NAMES_HEADER_LEN + ids.len() * 8 + blob_len);
    out.extend_from_slice(b"NMPK");
    out.extend_from_slice(&PACK_VERSION.to_le_bytes());
    out.extend_from_slice(&(ids.len() as u32).to_le_bytes());
    out.extend_from_slice(&(blob_len as u32).to_le_bytes());
    let mut offset: u32 = 0;
    for id in &ids {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += names[id].len() as u32;
    }
    for id in &ids {
        out.extend_from_slice(names[id].as_bytes());
    }
    out
}

fn pack_ryuu(flags: &HashMap<u32, bool>) -> Vec<u8> {
    let mut ids: Vec<u32> = flags.keys().copied().collect();
    ids.sort_unstable();
    let mut out = Vec::with_capacity(RYUU_HEADER_LEN + ids.len() * 8);
    out.extend_from_slice(b"NRPK");
    out.extend_from_slice(&PACK_VERSION.to_le_bytes());
    out.extend_from_slice(&(ids.len() as u32).to_le_bytes());
    for id in &ids {
        out.extend_from_slice(&id.to_le_bytes());
        out.extend_from_slice(&u32::from(flags[id]).to_le_bytes());
    }
    out
}

/// Tooling entry point: merge the embedded gz seeds through the same
/// readers `Metadata::load` uses, then emit the packed blobs.
/// Round-trip asserted — every merged entry must read back identical
/// through the packed readers. Returns `(names_pack, ryuu_pack)`.
#[doc(hidden)]
pub fn pack_embedded() -> (Vec<u8>, Vec<u8>) {
    let mut names_map: HashMap<u32, String> = HashMap::new();
    merge_names_into(
        &mut names_map,
        "embedded games_appid.json",
        gzip_reader(EMBEDDED_GAMES_APPID_GZ),
    );
    merge_names_into(
        &mut names_map,
        "embedded software_appid.json",
        gzip_reader(EMBEDDED_SOFTWARE_APPID_GZ),
    );
    let mut ryuu_map: HashMap<u32, bool> = HashMap::new();
    merge_ryuu_into(
        &mut ryuu_map,
        "embedded ryuu_flags.json",
        gzip_reader(EMBEDDED_RYUU_FLAGS_GZ),
    );
    let names = pack_names(&names_map);
    let ryuu = pack_ryuu(&ryuu_map);
    assert_eq!(
        packed_count(&names) as usize,
        names_map.len(),
        "names pack count mismatch"
    );
    assert_eq!(
        packed_count(&ryuu) as usize,
        ryuu_map.len(),
        "ryuu pack count mismatch"
    );
    for (id, name) in &names_map {
        assert_eq!(
            packed_name(&names, *id),
            Some(name.as_str()),
            "names round-trip mismatch at appid {id}"
        );
    }
    for (id, drm) in &ryuu_map {
        assert_eq!(
            packed_drm(&ryuu, *id),
            Some(*drm),
            "ryuu round-trip mismatch at appid {id}"
        );
    }
    (names, ryuu)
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
    // Read fully, then parse from the slice: `from_reader` on an
    // unbuffered file reads byte-by-byte (a multi-MB cache file took
    // ~100 s that way), while `from_slice` parses the same bytes in
    // well under a second.
    let mut bytes = Vec::new();
    let mut reader = reader;
    if let Err(err) = reader.read_to_end(&mut bytes) {
        tracing::warn!("Failed to load {label}: {err}");
        return None;
    }
    match serde_json::from_slice(&bytes) {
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

fn merge_names_into(out: &mut HashMap<u32, String>, label: &str, reader: impl Read) {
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
                insert_name_into(out, id, &name);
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
                insert_name_into(out, id, name);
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
fn insert_name_into(map: &mut HashMap<u32, String>, id: u32, name: &serde_json::Value) {
    if py_bool(name) {
        let text = py_str(name);
        if !text.is_empty() {
            map.insert(id, text);
        }
    }
}

// ── ryuu_flags.json (`_load_ryuu_flags`) ────────────────────────────

fn merge_ryuu_into(out: &mut HashMap<u32, bool>, label: &str, reader: impl Read) {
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
            out.insert(id, py_bool(&flags[0]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_metadata_loads() {
        let dir = tempfile::tempdir().unwrap();
        let md = Metadata::load(dir.path());
        // Pinned from the copied games_appid.json.gz /
        // ryuu_flags.json.gz: appid 400 is "Portal" with ryuu flags
        // [false, false]; appid 1900 ("Earth 2160") has ryuu flags
        // [true, false].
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
        // dicts (the entry dict wholesale replaces the cached one
        // field-by-field, like `{**base, **entry}`). Appid 1620
        // ("Jagged Alliance 2 Gold") is pinned from the copied
        // games_appid.json.gz and has no ryuu_flags entry, so no ryuu
        // overlay applies over the cache value (Python applies ryuu
        // flags over games.json after load).
        std::fs::write(
            cache_dir.join("games.json"),
            r#"[{"appid": 1620, "drm": true}]"#,
        )
        .unwrap();

        let md = Metadata::load(dir.path());
        assert!(md.drm_flag(1620));
        // The cache entry has no name, so the games_appid name survives.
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
        // it has no drm anywhere (no ryuu entry, no drm in its cache
        // games entry, and no embedded games.json seed).
        assert!(md.drm_flag(570));
        assert!(!md.drm_flag(8780));
    }

    /// Hand-built names pack (not via the writer): ids 10→"AB",
    /// 20→"CDE", 30→"F" over blob "ABCDEF".
    fn synthetic_names_pack() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"NMPK");
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&3u32.to_le_bytes());
        v.extend_from_slice(&6u32.to_le_bytes());
        for (id, off) in [(10u32, 0u32), (20, 2), (30, 5)] {
            v.extend_from_slice(&id.to_le_bytes());
            v.extend_from_slice(&off.to_le_bytes());
        }
        v.extend_from_slice(b"ABCDEF");
        v
    }

    /// Hand-built ryuu pack: (10, true), (30, false).
    fn synthetic_ryuu_pack() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"NRPK");
        v.extend_from_slice(&1u32.to_le_bytes());
        v.extend_from_slice(&2u32.to_le_bytes());
        for (id, drm) in [(10u32, 1u32), (30, 0)] {
            v.extend_from_slice(&id.to_le_bytes());
            v.extend_from_slice(&drm.to_le_bytes());
        }
        v
    }

    #[test]
    fn packed_name_boundaries() {
        let pack = synthetic_names_pack();
        assert_eq!(packed_name(&pack, 10), Some("AB"));
        assert_eq!(packed_name(&pack, 20), Some("CDE"));
        assert_eq!(packed_name(&pack, 30), Some("F")); // last entry: len from blob_len
        assert_eq!(packed_name(&pack, 0), None);
        assert_eq!(packed_name(&pack, 15), None);
        assert_eq!(packed_name(&pack, u32::MAX), None);
        assert_eq!(packed_count(&pack), 3);
    }

    #[test]
    fn packed_drm_present_and_absent() {
        let pack = synthetic_ryuu_pack();
        assert_eq!(packed_drm(&pack, 10), Some(true));
        assert_eq!(packed_drm(&pack, 30), Some(false)); // explicit false ≠ miss
        assert_eq!(packed_drm(&pack, 20), None);
    }

    #[test]
    fn embedded_answers_without_cache() {
        let md = Metadata::embedded();
        assert_eq!(md.app_name(400).as_deref(), Some("Portal"));
        assert!(md.drm_flag(1900));
        assert!(!md.drm_flag(400));
        // default() stays truly empty (existing state.rs test relies on this)
        assert_eq!(Metadata::default().app_name(400), None);
    }

    #[test]
    fn cache_overrides_packed() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        // Cache games_appid overrides packed Portal; cache ryuu flips 1900 off.
        std::fs::write(
            cache_dir.join("games_appid.json"),
            "{\"400\":\"Cached Portal\"}",
        )
        .unwrap();
        std::fs::write(cache_dir.join("ryuu_flags.json"), "{\"1900\":[false,0]}").unwrap();
        let md = Metadata::load(dir.path());
        assert_eq!(md.app_name(400).as_deref(), Some("Cached Portal"));
        assert!(!md.drm_flag(1900));
        // Untouched ids still answer from packed embedded (570 pinned
        // from the copied games_appid.json.gz).
        assert_eq!(md.app_name(570).as_deref(), Some("Dota 2"));
    }

    #[test]
    fn cache_present_detects_layers() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!Metadata::cache_present(dir.path()));
        let cache_dir = dir.path().join("store_metadata");
        std::fs::create_dir_all(&cache_dir).unwrap();
        std::fs::write(cache_dir.join("ryuu_flags.json.gz"), b"x").unwrap();
        assert!(Metadata::cache_present(dir.path()));
    }

    #[test]
    fn packed_corrupt_header_misses() {
        assert_eq!(packed_name(b"", 400), None);
        assert_eq!(packed_name(b"NMPK\x02\x00\x00\x00", 400), None); // bad version/short
        assert_eq!(packed_drm(b"XXXX", 400), None);
        assert_eq!(packed_count(b""), 0);
    }
}
