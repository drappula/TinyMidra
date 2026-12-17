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

//! Managed/installed library scan over Steam library roots.
//!
//! Mirrors the scan behind Python's `get_installed_games_for`
//! (`_bridge__scan_installed_games` in `sff/gui/bridges/misc_bridge.py`
//! plus `_collect_steamidra_managed_sources` in
//! `sff/gui/web_bridge.py`), scoped to the `steam_paths` argument
//! (library roots as returned by `steam_path::libraries`):
//!
//! * *installed* — an ACF exists whose `installdir` folder is present
//!   under `<root>/steamapps/common/` (the brief's rule; Python's scan
//!   additionally lists ACFs with an empty `installdir`).
//! * *managed* — NeoMidra registered the game: a Lua for it sits in
//!   `<root>/config/stplug-in/` or a `saved_lua` root (numeric
//!   filename, or first `addappid(<id>)` in a non-numeric file,
//!   skipping the `letupdate_override` files), or a
//!   `<root>/depotcache/<id>.manifest` is present. The depotcache
//!   check is this port's addition per the Task 6 brief (Python's
//!   managed predicate is Lua-only); filenames there are normally
//!   `<depot>_<gid>.manifest`, so only an exact `<id>.manifest` counts.
//!
//! `list_games` enumerates the union of ACF, Lua-managed, and
//! exact-name manifest app ids and keeps the installed-or-managed
//! ones, sorted by readiness bucket: ready, update-needed, busy,
//! downloading, incomplete, not-downloaded (Python's library list sorts
//! ready-first too, then by add time, which this row does not carry).
//! Steam-tool entries (Proton, SteamVR, runtimes — Python's
//! `_STEAM_TOOL_APPIDS` and name regex) are filtered out in both
//! `list_games` paths and omitted from `installed_games_for`.

use crate::storage::acf::{self, AcfInfo};
use crate::storage::vdf::{self, VdfValue};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub use crate::storage::acf::{Reason, status_for};

/// Installed/managed state for one app id. `path` is the game's
/// install folder (`<root>/steamapps/common/<installdir>`) when its
/// ACF names one, else empty — even when the folder is currently
/// missing and `installed` is false.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledInfo {
    pub installed: bool,
    pub managed: bool,
    pub path: PathBuf,
}

/// One row of the library list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryGame {
    pub app_id: String,
    pub name: String,
    pub path: PathBuf,
    pub installed: bool,
    pub ready: bool,
    pub reason: Reason,
    pub online_fix: bool,
}

/// Sort bucket: ready, update-needed, busy, downloading, incomplete,
/// not downloaded.
pub fn sort_rank(game: &LibraryGame) -> u8 {
    if game.ready {
        0
    } else {
        match game.reason {
            Reason::Ready => 0,
            Reason::UpdateRequired => 1,
            Reason::Busy => 2,
            Reason::Downloading => 3,
            Reason::Incomplete => 4,
            Reason::NotDownloaded => 5,
        }
    }
}

fn is_installed(acf: &AcfInfo) -> bool {
    acf.install_path().map(|p| p.is_dir()).unwrap_or(false)
}

// ── Steam-tool filter ────────────────────────────────────────────

/// `_STEAM_TOOL_APPIDS` from `sff/gui/bridges/misc_bridge.py`:
/// Steam Play compat tools/runtimes — not real games.
const STEAM_TOOL_APPIDS: &[u64] = &[
    1420170, // Proton (rolling)
    858280,  // Proton 3.7
    930400,  // Proton 3.16
    961940,  // Proton 4.11
    1054830, // Proton 4.2
    1113280, // Proton 5.13
    1245040, // Proton 5.0
    1420150, // Proton 6.3
    1580130, // Proton 6.3-8
    1580140, // Proton 7.0
    1887720, // Proton 7.0
    2230260, // Proton 8.0
    2348590, // Proton 9.0
    2805730, // Proton 10.0
    1826330, // Proton Experimental
    228980,  // Steamworks Common Redistributables
    1070560, // Steam Linux Runtime (scout)
    1391110, // Steam Linux Runtime - Soldier
    1493710, // Steam Linux Runtime - Sniper
    1628350, // Steam Linux Runtime - Medic (Steam client itself)
];

/// Whether `needle` occurs in the ASCII-lowercased `lower` with the
/// requested word boundaries. Python's `\b` treats non-ASCII bytes of
/// a UTF-8 sequence as word characters, as does this check.
fn contains_word(lower: &str, needle: &str, need_before: bool, need_after: bool) -> bool {
    let bytes = lower.as_bytes();
    let is_word = |start: isize| -> bool {
        if start < 0 || start as usize >= bytes.len() {
            return false;
        }
        let b = bytes[start as usize];
        b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
    };
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(needle) {
        let at = pos + rel;
        let before_ok = !need_before || !is_word(at as isize - 1);
        let after_ok = !need_after || !is_word((at + needle.len()) as isize);
        if before_ok && after_ok {
            return true;
        }
        pos = at + 1;
    }
    false
}

/// Mirrors `_STEAM_TOOL_NAME_RE`
/// (`\bProton\b|Steam Linux Runtime|Steamworks Common Redistributables|SteamVR\b`,
/// case-insensitive) without a regex engine.
fn steam_tool_name_matches(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.contains("steam linux runtime")
        || lower.contains("steamworks common redistributables")
        || contains_word(&lower, "proton", true, true)
        || contains_word(&lower, "steamvr", false, true)
}

/// Mirrors `_is_steam_tool_entry` in `misc_bridge.py`.
fn is_steam_tool_entry(app_id: &str, name: &str) -> bool {
    if !app_id.is_empty() && app_id.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(id) = app_id.parse::<u64>() {
            if STEAM_TOOL_APPIDS.contains(&id) {
                return true;
            }
        }
    }
    steam_tool_name_matches(name)
}

// ── Lua managed scan ─────────────────────────────────────────────

/// Lua filenames Python never counts as a managed game.
const LUA_SKIP_NAMES: [&str; 2] = ["00_letupdate_override.lua", "letupdate_override.lua"];

/// One `addappid\s*\(\s*(\d+)` occurrence (Python's managed regex:
/// `\s` includes newlines, and no closing paren is required): the id
/// and, when a `)` follows, the trailing `-- comment` name.
fn addappid_occurrences(text: &str) -> Vec<(String, Option<String>)> {
    // ASCII-lowercasing preserves byte offsets, so positions found in
    // `lower` index `text` correctly.
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C);
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("addappid") {
        let at = pos + rel;
        let mut i = at + "addappid".len();
        let skip_ws = |i: &mut usize| {
            while *i < bytes.len() && is_ws(bytes[*i]) {
                *i += 1;
            }
        };
        skip_ws(&mut i);
        if bytes.get(i) != Some(&b'(') {
            pos = at + "addappid".len();
            continue;
        }
        i += 1;
        skip_ws(&mut i);
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if start == i {
            pos = at + "addappid".len();
            continue;
        }
        let app_id = text[start..i].to_string();
        // No closing paren is required to count the id (Python
        // managed regex); the comment name is read only when one is
        // present on the same `addappid(...)` call.
        let Some(close_rel) = lower[i..].find(')') else {
            out.push((app_id, None));
            pos = i;
            continue;
        };
        let close = i + close_rel;
        let mut comment = None;
        let mut j = close + 1;
        while j < bytes.len() && is_ws(bytes[j]) {
            j += 1;
        }
        if lower[j..].starts_with("--") {
            let line_end = text[j..].find('\n').map(|e| j + e).unwrap_or(text.len());
            let name = text[j + 2..line_end].trim();
            if !name.is_empty() {
                comment = Some(name.to_string());
            }
        }
        out.push((app_id, comment));
        pos = close + 1;
    }
    out
}

/// The game name from an `addappid(<app_id>) ... -- <name>` comment,
/// mirroring `_name_from_lua_comment` in `sff/lua/update_pins.py`.
fn lua_comment_name(text: &str, app_id: &str) -> Option<String> {
    for (id, comment) in addappid_occurrences(text) {
        if id != app_id {
            continue;
        }
        if let Some(name) = comment {
            let lowered = name.to_lowercase();
            if !lowered.starts_with("depot ") && !lowered.starts_with("shared from app") {
                return Some(name);
            }
        }
    }
    None
}

/// Lua files directly in `dir` and one level below it (Python scans
/// `*.lua` and `*/*.lua`), sorted for deterministic first-wins.
fn lua_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::debug!(
                "library scan: could not list lua dir {}: {err}",
                dir.display()
            );
            return files;
        }
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            match std::fs::read_dir(&path) {
                Ok(sub) => {
                    let mut sub: Vec<PathBuf> = sub
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.extension()
                                .map(|ext| ext.eq_ignore_ascii_case("lua"))
                                .unwrap_or(false)
                        })
                        .collect();
                    sub.sort();
                    files.extend(sub);
                }
                Err(err) => {
                    tracing::debug!(
                        "library scan: could not list lua dir {}: {err}",
                        path.display()
                    );
                }
            }
        } else if path
            .extension()
            .map(|ext| ext.eq_ignore_ascii_case("lua"))
            .unwrap_or(false)
        {
            files.push(path);
        }
    }
    files
}

fn remember_managed(
    managed: &mut HashMap<String, Option<String>>,
    app_id: String,
    name: Option<String>,
) {
    match managed.get_mut(&app_id) {
        None => {
            managed.insert(app_id, name);
        }
        Some(existing) if existing.is_none() => {
            *existing = name;
        }
        _ => {}
    }
}

fn read_lua_text(path: &Path) -> Option<String> {
    match std::fs::read(path) {
        Ok(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Err(err) => {
            tracing::debug!("library scan: could not read lua {}: {err}", path.display());
            None
        }
    }
}

/// Managed app ids from the given Lua directories, mapped to their
/// Lua-comment name when one is present. Python's
/// `_collect_steamidra_managed_sources` predicate: letupdate-override
/// files skipped; a numeric stem is the app id and counts without
/// reading the file; otherwise the first `addappid(<id>)` in the file
/// is the app id.
fn managed_lua_names_in_roots(roots: &[PathBuf]) -> HashMap<String, Option<String>> {
    let mut managed: HashMap<String, Option<String>> = HashMap::new();
    for dir in roots {
        for path in lua_files(dir) {
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if LUA_SKIP_NAMES.contains(&file_name.as_str()) {
                continue;
            }
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()) {
                // Numeric stems count even when unreadable; the file
                // is read only to look for a comment name.
                let name = read_lua_text(&path).and_then(|text| lua_comment_name(&text, &stem));
                remember_managed(&mut managed, stem, name);
                continue;
            }
            let Some(text) = read_lua_text(&path) else {
                continue;
            };
            let occurrences = addappid_occurrences(&text);
            let Some((app_id, _)) = occurrences.first() else {
                tracing::debug!(
                    "library scan: no addappid in {}; not a managed game lua",
                    path.display()
                );
                continue;
            };
            let app_id = app_id.clone();
            let name = lua_comment_name(&text, &app_id);
            remember_managed(&mut managed, app_id, name);
        }
    }
    managed
}

/// Whether two paths name the same directory (canonical form when
/// both exist, mirroring Python's `resolve()` comparison).
fn is_same_dir(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Managed app ids from every Lua root Python scans: the app's
/// `saved_lua` (`<exe-dir>/saved_lua` via `settings::data_dir()`),
/// `<cwd>/saved_lua` when it is a different existing directory, and
/// each library root's `config/stplug-in`.
fn managed_lua_names(steam_paths: &[PathBuf]) -> HashMap<String, Option<String>> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let exe_saved_lua = crate::settings::data_dir().join("saved_lua");
    roots.push(exe_saved_lua.clone());
    match std::env::current_dir() {
        Ok(cwd) => {
            let cwd_saved_lua = cwd.join("saved_lua");
            if cwd_saved_lua.exists() && !is_same_dir(&cwd_saved_lua, &exe_saved_lua) {
                roots.push(cwd_saved_lua);
            }
        }
        Err(err) => {
            tracing::debug!("library scan: cwd lookup failed ({err}); cwd saved_lua skipped");
        }
    }
    for root in steam_paths {
        roots.push(root.join("config").join("stplug-in"));
    }
    managed_lua_names_in_roots(&roots)
}

// ── Depotcache manifests ─────────────────────────────────────────

fn has_depotcache_manifest(steam_paths: &[PathBuf], app_id: &str) -> bool {
    steam_paths.iter().any(|root| {
        root.join("depotcache")
            .join(format!("{app_id}.manifest"))
            .is_file()
    })
}

/// App ids named by exact `<id>.manifest` files in any depotcache.
fn depotcache_app_ids(steam_paths: &[PathBuf]) -> HashSet<String> {
    let mut ids = HashSet::new();
    for root in steam_paths {
        let depotcache = root.join("depotcache");
        let entries = match std::fs::read_dir(&depotcache) {
            Ok(entries) => entries,
            // A missing depotcache is a fresh install, not a failure.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::debug!(
                    "library scan: could not list {}: {err}",
                    depotcache.display()
                );
                continue;
            }
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_manifest = path
                .extension()
                .map(|ext| ext.eq_ignore_ascii_case("manifest"))
                .unwrap_or(false);
            let stem = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            if is_manifest && !stem.is_empty() && stem.bytes().all(|b| b.is_ascii_digit()) {
                ids.insert(stem);
            }
        }
    }
    ids
}

// ── ACF scan ─────────────────────────────────────────────────────

fn app_id_from_manifest_name(file_name: &str) -> Option<String> {
    let lower = file_name.to_ascii_lowercase();
    let id = lower.strip_prefix("appmanifest_")?.strip_suffix(".acf")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| id.to_string())
}

/// Every parseable ACF across the library roots, keyed by app id,
/// first root winning (Python's scan de-duplicates by app id seen).
fn acf_map(steam_paths: &[PathBuf]) -> HashMap<String, AcfInfo> {
    let mut map: HashMap<String, AcfInfo> = HashMap::new();
    for root in steam_paths {
        let steamapps = root.join("steamapps");
        let entries = match std::fs::read_dir(&steamapps) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::debug!(
                    "library scan: could not list {}: {err}",
                    steamapps.display()
                );
                continue;
            }
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Some(file_name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
                continue;
            };
            let Some(app_id) = app_id_from_manifest_name(&file_name) else {
                continue;
            };
            if map.contains_key(&app_id) {
                tracing::debug!(
                    "library scan: duplicate ACF for {app_id} at {}; first root wins",
                    path.display()
                );
                continue;
            }
            if let Some(info) = acf::read_acf(&path, root) {
                map.insert(app_id, info);
            }
        }
    }
    map
}

// ── Online-fix launch options (read side; Task 8 reuses this) ────

/// The active SteamID3 (userdata folder name) from
/// `config/loginusers.vdf`: first `MostRecent=1` entry, else the
/// highest `Timestamp`, reduced to the low 32 bits. Mirrors
/// `_active_steamid3` in `sff/game/launch_options.py`.
pub(crate) fn active_steam_id3(steam_path: &Path) -> Option<String> {
    let cfg = steam_path.join("config").join("loginusers.vdf");
    if !cfg.is_file() {
        return None;
    }
    let text = match std::fs::read_to_string(&cfg) {
        Ok(text) => text,
        Err(err) => {
            tracing::debug!("library scan: could not read {}: {err}", cfg.display());
            return None;
        }
    };
    let doc = match vdf::parse(&text) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::debug!("library scan: could not parse {}: {err}", cfg.display());
            return None;
        }
    };
    let Some(users) = doc.get("users").and_then(VdfValue::as_table) else {
        tracing::debug!("library scan: no users table in {}", cfg.display());
        return None;
    };
    let flag = |entry: &VdfValue, key: &str| -> i64 {
        entry
            .get(key)
            .and_then(VdfValue::as_str)
            .map(|s| s.trim().parse::<i64>().unwrap_or(0))
            .unwrap_or(0)
    };
    let mut chosen: Option<String> = None;
    let mut chosen_ts: i64 = -1;
    for (sid64, entry) in users {
        if entry.as_table().is_none() {
            continue;
        }
        if flag(entry, "MostRecent") == 1 {
            chosen = Some(sid64.clone());
            break;
        }
        let ts = flag(entry, "Timestamp");
        if ts > chosen_ts {
            chosen_ts = ts;
            chosen = Some(sid64.clone());
        }
    }
    chosen
        .and_then(|sid| sid.parse::<u64>().ok())
        .map(|value| (value & 0xFFFF_FFFF).to_string())
}

/// `localconfig.vdf` for the active account (`userdata/<sid3>/config/`),
/// falling back to the first sorted userdata folder that has one.
/// Mirrors `_find_localconfig` in `sff/game/launch_options.py`.
pub(crate) fn find_localconfig(steam_path: &Path) -> Option<PathBuf> {
    let userdata = steam_path.join("userdata");
    if !userdata.is_dir() {
        return None;
    }
    if let Some(sid3) = active_steam_id3(steam_path) {
        let cfg = userdata.join(&sid3).join("config").join("localconfig.vdf");
        if cfg.is_file() {
            tracing::debug!(
                "library scan: using active user localconfig {}",
                cfg.display()
            );
            return Some(cfg);
        }
        tracing::debug!(
            "library scan: active user localconfig {} missing; falling back to first userdata folder",
            cfg.display()
        );
    }
    let mut dirs: Vec<PathBuf> = match std::fs::read_dir(&userdata) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect(),
        Err(err) => {
            tracing::debug!("library scan: could not list {}: {err}", userdata.display());
            return None;
        }
    };
    dirs.sort();
    let found = dirs
        .into_iter()
        .map(|dir| dir.join("config").join("localconfig.vdf"))
        .find(|cfg| cfg.is_file());
    match &found {
        Some(cfg) => tracing::debug!("library scan: using fallback localconfig {}", cfg.display()),
        None => tracing::debug!(
            "library scan: no localconfig.vdf under any userdata folder of {}",
            steam_path.display()
        ),
    }
    found
}

/// App ids whose `LaunchOptions` carry the exact `-onlinefix` token,
/// from one `localconfig.vdf` read. Mirrors `online_fix_map` in
/// `sff/game/launch_options.py` (case-insensitive navigation to
/// `UserLocalConfigStore/Software/Valve/Steam/apps/<id>`).
///
/// `online_fix::is_enabled(steam_path, app_id)` reuses this helper
/// rather than re-deriving the account/localconfig rules.
pub(crate) fn online_fix_apps(steam_path: &Path) -> HashSet<String> {
    let mut enabled = HashSet::new();
    let Some(cfg) = find_localconfig(steam_path) else {
        return enabled;
    };
    let text = match std::fs::read_to_string(&cfg) {
        Ok(text) => text,
        Err(err) => {
            tracing::debug!("failed to read {}: {err}", cfg.display());
            return enabled;
        }
    };
    let doc = match vdf::parse(&text) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::debug!("failed to parse {}: {err}", cfg.display());
            return enabled;
        }
    };
    let Some(apps) = doc
        .get("UserLocalConfigStore")
        .and_then(|node| node.get("Software"))
        .and_then(|node| node.get("Valve"))
        .and_then(|node| node.get("Steam"))
        .and_then(|node| node.get("apps"))
        .and_then(VdfValue::as_table)
    else {
        tracing::debug!(
            "library scan: no apps table in {}; no online-fix state readable",
            cfg.display()
        );
        return enabled;
    };
    for (app_id, block) in apps {
        if let Some(options) = block.get("LaunchOptions").and_then(VdfValue::as_str) {
            if options
                .split_whitespace()
                .any(|token| token == "-onlinefix")
            {
                enabled.insert(app_id.clone());
            }
        }
    }
    enabled
}

// ── Public API ───────────────────────────────────────────────────

/// `{installed, managed, path}` for each requested app id.
///
/// Unlike Python's `get_installed_games_for`, which omits ids its scan
/// did not find, every requested id gets an entry (neither installed
/// nor managed means `InstalledInfo { installed: false, managed:
/// false, path: "" }`) — except Steam-tool entries (see
/// `is_steam_tool_entry`), which are omitted entirely, as in
/// Python's scan.
pub fn installed_games_for(
    steam_paths: &[PathBuf],
    app_ids: &[String],
) -> HashMap<String, InstalledInfo> {
    tracing::debug!(
        "library scan: installed_games_for {} app id(s) over {} root(s)",
        app_ids.len(),
        steam_paths.len()
    );
    let lua_managed = managed_lua_names(steam_paths);
    let mut out = HashMap::new();
    for app_id in app_ids {
        let acf = acf::find_acf(steam_paths, app_id);
        let acf_name = acf
            .as_ref()
            .and_then(|acf| acf.name.as_deref())
            .unwrap_or("");
        if is_steam_tool_entry(app_id, acf_name) {
            continue;
        }
        let installed = acf.as_ref().map(is_installed).unwrap_or(false);
        let managed =
            lua_managed.contains_key(app_id) || has_depotcache_manifest(steam_paths, app_id);
        let path = acf
            .as_ref()
            .and_then(AcfInfo::install_path)
            .unwrap_or_default();
        out.insert(
            app_id.clone(),
            InstalledInfo {
                installed,
                managed,
                path,
            },
        );
    }
    out
}

/// Every app id that is installed or managed across `steam_paths`,
/// with its ACF readiness and online-fix state. The name comes from
/// the ACF, else the Lua comment, else `App {id}`. Sorted ready
/// first, then by name (case-insensitive), then app id.
pub fn list_games(steam_paths: &[PathBuf]) -> Vec<LibraryGame> {
    tracing::debug!(
        "library scan: list_games over {} root(s)",
        steam_paths.len()
    );
    let acfs = acf_map(steam_paths);
    let lua_managed = managed_lua_names(steam_paths);
    let manifests = depotcache_app_ids(steam_paths);
    let mut online_fix: HashSet<String> = HashSet::new();
    for root in steam_paths {
        online_fix.extend(online_fix_apps(root));
    }

    let mut candidate_ids: HashSet<String> = HashSet::new();
    candidate_ids.extend(acfs.keys().cloned());
    candidate_ids.extend(lua_managed.keys().cloned());
    candidate_ids.extend(manifests.iter().cloned());

    let mut games = Vec::new();
    for app_id in candidate_ids {
        let acf = acfs.get(&app_id);
        // Python placement: the ACF branch checks tool-ness against
        // the ACF name; the managed tail checks the id alone.
        let is_tool = match acf {
            Some(acf) => is_steam_tool_entry(&app_id, acf.name.as_deref().unwrap_or("")),
            None => is_steam_tool_entry(&app_id, ""),
        };
        if is_tool {
            continue;
        }
        let installed = acf.map(is_installed).unwrap_or(false);
        let managed = lua_managed.contains_key(&app_id) || manifests.contains(&app_id);
        if !installed && !managed {
            continue;
        }
        let name = acf
            .and_then(|acf| acf.name.clone())
            .or_else(|| lua_managed.get(&app_id).cloned().flatten())
            .unwrap_or_else(|| format!("App {app_id}"));
        let (ready, reason) = acf::readiness(acf);
        let online_fix = online_fix.contains(&app_id);
        games.push(LibraryGame {
            path: acf.and_then(AcfInfo::install_path).unwrap_or_default(),
            app_id,
            name,
            installed,
            ready,
            reason,
            online_fix,
        });
    }
    tracing::debug!("library scan: list_games found {} game(s)", games.len());
    games.sort_by(|a, b| {
        sort_rank(a)
            .cmp(&sort_rank(b))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.app_id.cmp(&b.app_id))
    });
    games
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::acf::{Reason, status_for};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn make_tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(root.join("steamapps/common")).unwrap();
        fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        fs::create_dir_all(root.join("depotcache")).unwrap();
        fs::create_dir_all(root.join("userdata/1234/config")).unwrap();
        (dir, root)
    }

    fn write_acf(
        root: &Path,
        app_id: &str,
        name: Option<&str>,
        installdir: Option<&str>,
        flags: u64,
        downloaded: u64,
        total: u64,
    ) {
        let mut text = String::from("\"AppState\"\n{\n");
        text.push_str(&format!("\t\"appid\"\t\t\"{app_id}\"\n"));
        if let Some(name) = name {
            text.push_str(&format!("\t\"name\"\t\t\"{name}\"\n"));
        }
        if let Some(installdir) = installdir {
            text.push_str(&format!("\t\"installdir\"\t\t\"{installdir}\"\n"));
        }
        text.push_str(&format!(
            "\t\"StateFlags\"\t\t\"{flags}\"\n\t\"BytesDownloaded\"\t\t\"{downloaded}\"\n\t\"BytesToDownload\"\t\t\"{total}\"\n}}\n"
        ));
        fs::write(
            root.join("steamapps")
                .join(format!("appmanifest_{app_id}.acf")),
            text,
        )
        .unwrap();
    }

    fn write_localconfig(root: &Path, app_id: &str, options: &str) {
        let text = format!(
            "\"UserLocalConfigStore\"\n{{\n\t\"Software\"\n\t{{\n\t\t\"Valve\"\n\t\t{{\n\t\t\t\"Steam\"\n\t\t\t{{\n\t\t\t\t\"apps\"\n\t\t\t\t{{\n\t\t\t\t\t\"{app_id}\"\n\t\t\t\t\t{{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"{options}\"\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n"
        );
        fs::write(root.join("userdata/1234/config/localconfig.vdf"), text).unwrap();
    }

    #[test]
    fn acf_reason_mapping_matches_python() {
        let (_dir, root) = make_tree();
        let paths = vec![root.clone()];

        // No ACF at all -> not downloaded.
        assert_eq!(status_for(&paths, "400"), (false, Reason::NotDownloaded));

        // StateFlags 4 (fully installed), bytes complete -> ready.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            4,
            100,
            100,
        );
        assert_eq!(status_for(&paths, "400"), (true, Reason::Ready));

        // StateDownloading (1048576) is part of Python's busy mask:
        // `_readiness` reports Busy for it, never the (wire-only)
        // Downloading reason.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            4 | 1_048_576,
            50,
            100,
        );
        assert_eq!(status_for(&paths, "400"), (false, Reason::Busy));

        // Python precedence: update-required beats the busy bits.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            2 | 1_048_576,
            50,
            100,
        );
        assert_eq!(status_for(&paths, "400"), (false, Reason::UpdateRequired));

        // Uninstalled beats update-required.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            1 | 2,
            0,
            0,
        );
        assert_eq!(status_for(&paths, "400"), (false, Reason::NotDownloaded));

        // Another busy bit (StateValidating 131072) -> busy.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            4 | 131_072,
            50,
            100,
        );
        assert_eq!(status_for(&paths, "400"), (false, Reason::Busy));

        // Files missing (32) -> incomplete.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            4 | 32,
            100,
            100,
        );
        assert_eq!(status_for(&paths, "400"), (false, Reason::Incomplete));

        // Fully installed flag but bytes still outstanding -> incomplete.
        write_acf(&root, "400", Some("Test Game"), Some("Game400"), 4, 50, 100);
        assert_eq!(status_for(&paths, "400"), (false, Reason::Incomplete));

        // No fully-installed bit -> incomplete.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            0,
            100,
            100,
        );
        assert_eq!(status_for(&paths, "400"), (false, Reason::Incomplete));

        // Reason keys are the JS label keys.
        assert_eq!(Reason::NotDownloaded.key(), "not_downloaded");
        assert_eq!(Reason::Downloading.key(), "downloading");
        assert_eq!(Reason::UpdateRequired.key(), "update_required");
        assert_eq!(Reason::Busy.key(), "busy");
        assert_eq!(Reason::Incomplete.key(), "incomplete");
        assert_eq!(Reason::Ready.key(), "ready");

        // ACF is found in a later library root too.
        let (_dir2, root2) = make_tree();
        write_acf(&root2, "401", Some("Other"), Some("Game401"), 4, 10, 10);
        let both = vec![root.clone(), root2.clone()];
        assert_eq!(status_for(&both, "401"), (true, Reason::Ready));
    }

    #[test]
    fn installed_and_managed_detection() {
        let (_dir, root) = make_tree();
        let paths = vec![root.clone()];

        // 400: ACF with existing installdir + stplug-in Lua.
        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            4,
            100,
            100,
        );
        fs::create_dir_all(root.join("steamapps/common/Game400")).unwrap();
        fs::write(
            root.join("config/stplug-in/400.lua"),
            "addappid(400)\naddappid(4001,1,\"key\")\n",
        )
        .unwrap();
        // 401: depotcache manifest only, no ACF.
        fs::write(root.join("depotcache/401.manifest"), "manifest").unwrap();
        // 403: Lua under a non-numeric name, appid from first addappid.
        fs::write(
            root.join("config/stplug-in/named.lua"),
            "addappid(403) -- Lua Game\naddappid(4031,1,\"key\")\n",
        )
        .unwrap();
        // The letupdate override Lua never counts as managed.
        fs::write(
            root.join("config/stplug-in/00_letupdate_override.lua"),
            "addappid(999)\n",
        )
        .unwrap();

        let map = installed_games_for(
            &paths,
            &[
                "400".to_string(),
                "401".to_string(),
                "402".to_string(),
                "403".to_string(),
                "999".to_string(),
            ],
        );

        let info400 = &map["400"];
        assert!(info400.installed);
        assert!(info400.managed);
        assert_eq!(info400.path, root.join("steamapps/common/Game400"));

        let info401 = &map["401"];
        assert!(!info401.installed);
        assert!(info401.managed);

        // 402: nothing on disk -> neither.
        let info402 = &map["402"];
        assert!(!info402.installed);
        assert!(!info402.managed);

        assert!(map["403"].managed);
        assert!(!map["403"].installed);
        assert!(!map["999"].managed);
    }

    #[test]
    fn list_games_carries_status_and_online_fix() {
        let (_dir, root) = make_tree();
        let paths = vec![root.clone()];

        write_acf(
            &root,
            "400",
            Some("Test Game"),
            Some("Game400"),
            4,
            100,
            100,
        );
        fs::create_dir_all(root.join("steamapps/common/Game400")).unwrap();
        fs::write(
            root.join("config/stplug-in/400.lua"),
            "addappid(400) -- Lua Game Name\n",
        )
        .unwrap();
        write_localconfig(&root, "400", "-onlinefix -windowed");

        let games = list_games(&paths);
        assert_eq!(games.len(), 1);
        let game = &games[0];
        assert_eq!(game.app_id, "400");
        assert_eq!(game.name, "Test Game"); // ACF name wins over Lua comment
        assert!(game.installed);
        assert!(game.ready);
        assert_eq!(game.reason, Reason::Ready);
        assert!(game.online_fix);
        assert_eq!(game.path, root.join("steamapps/common/Game400"));

        // Without an ACF name, the Lua comment name is used.
        write_acf(&root, "400", None, Some("Game400"), 4, 100, 100);
        let games = list_games(&paths);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "Lua Game Name");

        // Without either, the fallback is `App {id}`.
        fs::write(root.join("config/stplug-in/400.lua"), "addappid(400)\n").unwrap();
        let games = list_games(&paths);
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].name, "App 400");
    }

    #[test]
    fn steam_tool_entries_are_excluded() {
        let (_dir, root) = make_tree();
        let paths = vec![root.clone()];

        // 1628350 is a Steam-tool appid (Steam Linux Runtime - Medic)
        // with an ACF, an install folder, and a managed Lua.
        write_acf(
            &root,
            "1628350",
            Some("Steam Linux Runtime - Medic"),
            Some("SteamLinuxRuntime"),
            4,
            10,
            10,
        );
        fs::create_dir_all(root.join("steamapps/common/SteamLinuxRuntime")).unwrap();
        fs::write(
            root.join("config/stplug-in/1628350.lua"),
            "addappid(1628350)\n",
        )
        .unwrap();
        // 777777 is not a tool appid, but its ACF name matches the
        // tool name regex (`\bProton\b`).
        write_acf(
            &root,
            "777777",
            Some("Proton 9.0"),
            Some("Game777777"),
            4,
            10,
            10,
        );
        fs::create_dir_all(root.join("steamapps/common/Game777777")).unwrap();

        assert!(list_games(&paths).is_empty());

        let map = installed_games_for(&paths, &["1628350".to_string(), "777777".to_string()]);
        assert!(!map.contains_key("1628350"));
        assert!(!map.contains_key("777777"));
    }

    #[test]
    fn managed_lua_names_scans_saved_lua_root() {
        let dir = tempfile::tempdir().unwrap();
        let saved = dir.path().join("saved_lua");
        fs::create_dir_all(saved.join("sub")).unwrap();
        // Numeric stem counts even with unreadable (non-UTF-8) content.
        fs::write(saved.join("555.lua"), [0xFF, 0xFE, 0x00, 0x9F]).unwrap();
        // Named file: first addappid wins …
        fs::write(saved.join("named.lua"), "addappid(\n556)\n").unwrap();
        // … nested one level down, like Python's */*.lua glob.
        fs::write(saved.join("sub/558.lua"), "addappid(558)\n").unwrap();
        // The letupdate override never counts.
        fs::write(saved.join("00_letupdate_override.lua"), "addappid(557)\n").unwrap();

        let managed = managed_lua_names_in_roots(&[saved]);
        assert!(managed.contains_key("555"));
        assert!(managed.contains_key("556"));
        assert!(managed.contains_key("558"));
        assert!(!managed.contains_key("557"));
    }
}
