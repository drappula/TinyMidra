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

//! Update pins: the global LetUpdate override migration, per-game
//! `setManifestid` pin toggling, and the new-game auto-update default.
//!
//! Transliterates:
//!
//! * `migrate_old_format` in `sff/game/update_prompt_override.py` —
//!   rewrites an old-format `00_LetUpdate_override.lua` (inverted
//!   `should_keep_pin` logic / `pinned_depots` name) to the new
//!   `skipmanifestpin` template with an empty depot list. App startup
//!   runs it unconditionally (`Main_gui.py`); the
//!   `let_update_helper_disabled` opt-out gates only the missing-helper
//!   install in [`ensure_helper_installed`].
//! * `install_with_exclusions` / `_render_override_body` from the same
//!   module — the rendered override body is byte-identical to
//!   Python's.
//! * `set_game_allow_update` in `sff/lua/update_pins.py` — discovers
//!   pinned games under `<steam>/config/stplug-in` (`*.lua` and one
//!   level of `*/*.lua`), preserves every other game's current
//!   allow-update state, comments/uncomments `setManifestid` pin
//!   lines, and rewrites the global override's auto-update depot
//!   list (redistributable depots excluded).
//! * `apply_new_game_update_default` in
//!   `sff/game/auto_update_defaults.py` — here the caller folds
//!   Python's `auto_enable_new_games_enabled()` gate (Windows-only;
//!   absent setting ⇒ false) and the `was_registered` check into the
//!   `enabled` argument.
//!
//! Deviations from Python, deliberate:
//!
//! * Discovery's display-name lookup (Lua comment plus the local
//!   store-metadata catalog) and its name sort are omitted: they do
//!   not affect which files are rewritten or the global depot union,
//!   so candidates keep Python's glob order (first pinned file per
//!   app id wins, exactly as in Python).
//! * Lua files are decoded utf-8-sig → utf-8 → cp1252 → lossy, like
//!   `_read_text`; an unreadable file is skipped (logged) instead of
//!   propagating as in Python's `discover_games`.
//! * [`set_game_allow_update`] / [`apply_new_game_update_default`]
//!   return an [`AllowUpdateOutcome`] mirroring the subset of
//!   Python's result dict (`ok` / `target_found` / `changed_games` /
//!   `changed_lines` / `errors`) that callers consume; write
//!   failures are both logged and recorded in `errors` instead of
//!   being discarded into debug logs. On-disk contents are unchanged.
//! * `migrate_override_format` returns `false` for a non-UTF-8
//!   override (Python raises `UnicodeDecodeError`, which its startup
//!   caller catches and ignores).
//! * Shared-depot `setManifestid` conflicts are resolved so an
//!   uninstalled app cannot override an installed app's pin for the
//!   same depot id; startup repairs existing conflicting files.
//! * `steam_path` is not `~`-expanded.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Global override filename in `config/stplug-in`; the `00_` prefix
/// forces it to load before any per-game `.lua` (Python's
/// `OVERRIDE_FILENAME`).
const OVERRIDE_FILENAME: &str = "00_LetUpdate_override.lua";

/// Lua filenames Python never counts as a game lua (`_SKIP_NAMES` in
/// `sff/lua/update_pins.py`); any name containing
/// `letupdate_override` is skipped too.
const SKIP_NAMES: [&str; 2] = ["00_letupdate_override.lua", "letupdate_override.lua"];

/// Steamworks/redistributable depots that never enter the override's
/// auto-update list (`_REDIST_DEPOTS` in `sff/lua/update_pins.py`).
const REDIST_DEPOTS: &[u64] = &[
    1004, 1005, 1006, 228500, 228980, 228981, 228982, 228983, 228984, 228985, 228986, 228987,
    228988, 228989, 228990, 229000, 229001, 229002, 229003, 229004, 229005, 229006, 229007, 229010,
    229011, 229012, 229020, 229021, 229030, 229031, 229032, 229033, 229040, 229060, 229080,
];

pub(crate) fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

// ── Global override file ─────────────────────────────────────────

fn stplugin_dir(steam_path: &Path) -> PathBuf {
    steam_path.join("config").join("stplug-in")
}

fn override_path(steam_path: &Path) -> PathBuf {
    stplugin_dir(steam_path).join(OVERRIDE_FILENAME)
}

/// The override body for `excluded_depots` (digit strings), byte-
/// identical to Python's `_render_override_body`: ids are parsed,
/// de-duplicated and sorted numerically.
fn render_override_body(excluded: &HashSet<String>) -> String {
    let mut depot_ids: BTreeSet<u64> = BTreeSet::new();
    for depot in excluded {
        if is_digits(depot) {
            if let Ok(id) = depot.parse::<u64>() {
                depot_ids.insert(id);
            }
        }
    }
    let depot_json = format!(
        "[{}]",
        depot_ids
            .iter()
            .map(|id| id.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    let depot_lines = if depot_ids.is_empty() {
        "    -- No depots selected for auto-update.".to_string()
    } else {
        depot_ids
            .iter()
            .map(|id| format!("    [{id}] = true,"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    format!(
        r#"-- 00_LetUpdate_override.lua
-- Tells LumaCore which depots auto-update. Depots IN this list
-- call skipmanifestpin so the fallback scanner skips them and
-- Steam pulls the latest manifest. Depots NOT in this list keep
-- their setManifestid pins (locked to a specific version).
--
-- STEAMIDRA_EXCLUDED_DEPOTS: {depot_json}
--
-- Managed by NeoMidra. Toggle in Settings to remove.

local original_setManifestid = _originals and (_originals.setManifestid or _originals.setmanifestid) or setManifestid

local auto_update_depots = {{
{depot_lines}
}}

for depot_id in pairs(auto_update_depots) do
    if skipmanifestpin then skipmanifestpin(depot_id) end
end

local function should_auto_update(depot_id)
    local numeric_id = tonumber(depot_id)
    return numeric_id ~= nil and auto_update_depots[numeric_id] == true
end

local function route_set_manifest(depot_id, manifest_id, size)
    if should_auto_update(depot_id) then
        if skipmanifestpin then skipmanifestpin(depot_id) end
        return nil
    end
    if original_setManifestid then
        return original_setManifestid(depot_id, manifest_id, size)
    end
    return nil
end

function setManifestid(depot_id, manifest_id, size)
    return route_set_manifest(depot_id, manifest_id, size)
end

function setmanifestid(depot_id, manifest_id, size)
    return route_set_manifest(depot_id, manifest_id, size)
end
"#
    )
}

/// Install the global LetUpdate helper at startup when it is
/// missing, mirroring the bridge's `_ensure_steam_dirs_and_update_lock`
/// tail: Python checks `_override_path(steam_path).exists()` and only
/// then calls `install(steam_path)` (empty exclusion list). Returns
/// `true` when a helper was installed, `false` when one already
/// exists or the write failed (the failure is error-logged here, as
/// Python's `install` logs it).
pub fn ensure_helper_installed(steam_path: &Path) -> bool {
    if override_path(steam_path).exists() {
        return false;
    }
    match install_with_exclusions(steam_path, &HashSet::new()) {
        Ok(()) => true,
        Err(err) => {
            tracing::error!("update_prompt_override.ensure failed: {err}");
            false
        }
    }
}

/// Install the global override with `excluded` as its auto-update
/// depot list. Success is logged here; callers log and/or record IO
/// failures.
fn install_with_exclusions(steam_path: &Path, excluded: &HashSet<String>) -> std::io::Result<()> {
    let target = override_path(steam_path);
    let body = render_override_body(excluded);
    crate::fs_atomic::write_atomic(&target, body.as_bytes())?;
    tracing::info!("update_prompt_override: installed {}", target.display());
    Ok(())
}

/// Rewrite an old-format `00_LetUpdate_override.lua` to the new
/// `skipmanifestpin` template (empty depot list). Returns `true` if
/// a migration was performed, `false` if the file is already in the
/// new format, missing, or unreadable.
pub fn migrate_override_format(steam_path: &Path) -> bool {
    let target = override_path(steam_path);
    if !target.exists() {
        tracing::debug!(
            "update_prompt_override.migrate: no override at {}; nothing to migrate",
            target.display()
        );
        return false;
    }
    let text = match std::fs::read_to_string(&target) {
        Ok(text) => text,
        Err(err) => {
            tracing::debug!(
                "update_prompt_override.migrate: could not read {}: {err}",
                target.display()
            );
            return false;
        }
    };
    // Old format: "should_keep_pin(depot_id) and original_setManifestid"
    // without any "skipmanifestpin"; or the old "pinned_depots" name
    // without "auto_update_depots".
    let is_old = !text.contains("skipmanifestpin")
        && text.contains("should_keep_pin(depot_id) and original_setManifestid");
    let has_old_name = text.contains("pinned_depots") && !text.contains("auto_update_depots");
    if !is_old && !has_old_name {
        tracing::debug!(
            "update_prompt_override.migrate: {} is already in the new format",
            target.display()
        );
        return false;
    }
    tracing::info!("Migrating old-format 00_LetUpdate_override.lua to new template");
    // Don't preserve the old depot list — it had inverted logic.
    match install_with_exclusions(steam_path, &HashSet::new()) {
        Ok(()) => true,
        Err(err) => {
            tracing::error!("update_prompt_override.install failed: {err}");
            false
        }
    }
}

// ── Lua file reading / pin line matching ─────────────────────────

/// Windows-1252 mappings for bytes 0x80..=0x9F; `None` marks the
/// bytes Python's cp1252 codec rejects (0x81, 0x8D, 0x8F, 0x90, 0x9D).
const CP1252_HIGH: [Option<char>; 32] = [
    Some('\u{20AC}'), // 0x80 €
    None,             // 0x81 undefined
    Some('\u{201A}'), // 0x82 ‚
    Some('\u{0192}'), // 0x83 ƒ
    Some('\u{201E}'), // 0x84 „
    Some('\u{2026}'), // 0x85 …
    Some('\u{2020}'), // 0x86 †
    Some('\u{2021}'), // 0x87 ‡
    Some('\u{02C6}'), // 0x88 ˆ
    Some('\u{2030}'), // 0x89 ‰
    Some('\u{0160}'), // 0x8A Š
    Some('\u{2039}'), // 0x8B ‹
    Some('\u{0152}'), // 0x8C Œ
    None,             // 0x8D undefined
    Some('\u{017D}'), // 0x8E Ž
    None,             // 0x8F undefined
    None,             // 0x90 undefined
    Some('\u{2018}'), // 0x91 '
    Some('\u{2019}'), // 0x92 '
    Some('\u{201C}'), // 0x93 "
    Some('\u{201D}'), // 0x94 "
    Some('\u{2022}'), // 0x95 •
    Some('\u{2013}'), // 0x96 –
    Some('\u{2014}'), // 0x97 —
    Some('\u{02DC}'), // 0x98 ˜
    Some('\u{2122}'), // 0x99 ™
    Some('\u{0161}'), // 0x9A š
    Some('\u{203A}'), // 0x9B ›
    Some('\u{0153}'), // 0x9C œ
    None,             // 0x9D undefined
    Some('\u{017E}'), // 0x9E ž
    Some('\u{0178}'), // 0x9F Ÿ
];

fn decode_cp1252(bytes: &[u8]) -> Option<String> {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            0x80..=0x9F => out.push(CP1252_HIGH[(byte - 0x80) as usize]?),
            // 0x00..=0x7F is ASCII; 0xA0..=0xFF is Latin-1, where the
            // byte value is the code point.
            _ => out.push(byte as char),
        }
    }
    Some(out)
}

/// Mirror Python's `_read_text`: utf-8-sig, then utf-8, then cp1252,
/// then utf-8 with replacement.
fn decode_lua_bytes(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    match decode_cp1252(bytes) {
        Some(text) => text,
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Read a Lua file with the underlying IO error surfaced, for callers
/// (discovery, the apply path) that log or record failures.
pub(crate) fn read_lua_text_result(path: &Path) -> std::io::Result<String> {
    Ok(decode_lua_bytes(&std::fs::read(path)?))
}

pub(crate) fn skip_ws(line: &str, start: usize) -> usize {
    let mut i = start;
    while let Some(c) = line[i..].chars().next() {
        if c.is_whitespace() {
            i += c.len_utf8();
        } else {
            break;
        }
    }
    i
}

pub(crate) fn has_set_manifestid_at(line: &str, start: usize) -> bool {
    line[start..]
        .get(.."setManifestid".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("setManifestid"))
}

/// If `line` ends its indent with `setManifestid\s*(` (Python's
/// `_ACTIVE_PIN_RE`), the byte length of the leading whitespace.
fn active_pin_indent(line: &str) -> Option<usize> {
    let indent = skip_ws(line, 0);
    if !has_set_manifestid_at(line, indent) {
        return None;
    }
    let after = skip_ws(line, indent + "setManifestid".len());
    line[after..].starts_with('(').then_some(indent)
}

/// If `line` is a commented pin (Python's `_COMMENTED_PIN_RE`:
/// `^(\s*)--\s*(setManifestid\s*\()`), the byte length of the
/// leading whitespace.
pub(crate) fn commented_pin_indent(line: &str) -> Option<usize> {
    let indent = skip_ws(line, 0);
    let mut i = indent;
    if !line[i..].starts_with("--") {
        return None;
    }
    i = skip_ws(line, i + 2);
    if !has_set_manifestid_at(line, i) {
        return None;
    }
    let after = skip_ws(line, i + "setManifestid".len());
    line[after..].starts_with('(').then_some(indent)
}

/// The depot id of a pin line (Python's `_PIN_DEPOT_RE`:
/// `^\s*(?:--\s*)?setManifestid\s*\(\s*(\d+)`).
fn pin_depot(line: &str) -> Option<String> {
    let mut i = skip_ws(line, 0);
    if line[i..].starts_with("--") {
        i = skip_ws(line, i + 2);
    }
    if !has_set_manifestid_at(line, i) {
        return None;
    }
    i = skip_ws(line, i + "setManifestid".len());
    if !line[i..].starts_with('(') {
        return None;
    }
    i = skip_ws(line, i + 1);
    let start = i;
    while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        i += 1;
    }
    (i > start).then(|| line[start..i].to_string())
}

/// `(active, commented)` pin counts, mirroring `_count_pins`
/// (commented lines take precedence, as in Python's if/elif).
fn count_pins(text: &str) -> (usize, usize) {
    let (mut active, mut commented) = (0, 0);
    for line in text.lines() {
        if commented_pin_indent(line).is_some() {
            commented += 1;
        } else if active_pin_indent(line).is_some() {
            active += 1;
        }
    }
    (active, commented)
}

/// Rewrite pin lines per `_rewrite_pin_lines`: allowing updates
/// comments active pins (`-- ` after the indent, already-commented
/// lines untouched); locking strips the comment from commented pins
/// exactly like Python (all leading `-`, then whitespace, removed
/// after the indent). Lines are rejoined with `\n`, preserving only
/// a trailing newline. Returns the new text and the change count.
fn rewrite_pin_lines(text: &str, allow_update: bool) -> (String, usize) {
    let mut changed = 0;
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if allow_update {
            if commented_pin_indent(line).is_some() {
                out.push(line.to_string());
                continue;
            }
            match active_pin_indent(line) {
                Some(indent) => {
                    out.push(format!("{}-- {}", &line[..indent], &line[indent..]));
                    changed += 1;
                }
                None => out.push(line.to_string()),
            }
            continue;
        }
        match commented_pin_indent(line) {
            Some(indent) => {
                let rest = line[indent..].trim_start_matches('-').trim_start();
                out.push(format!("{}{rest}", &line[..indent]));
                changed += 1;
            }
            None => out.push(line.to_string()),
        }
    }
    let ending = if text.ends_with('\n') { "\n" } else { "" };
    (format!("{}{ending}", out.join("\n")), changed)
}

// ── Shared-depot pin conflicts ────────────────────────────────────

/// Lua `setManifestid` pins are global by depot id. Different apps
/// sharing a depot id with different manifests conflict; keep the
/// installed app's pin and comment conflicting pins on uninstalled
/// apps. Returns the normalized `(depot, gid)` when `line` is an
/// active pin.
fn active_pin_depot_gid(line: &str) -> Option<(String, String)> {
    let indent = active_pin_indent(line)?;
    let mut i = indent + "setManifestid".len();
    i = skip_ws(line, i);
    if !line[i..].starts_with('(') {
        return None;
    }
    i = skip_ws(line, i + 1);
    let depot_start = i;
    while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        i += 1;
    }
    if i == depot_start {
        return None;
    }
    let depot = line[depot_start..i].trim_start_matches('0');
    i = skip_ws(line, i);
    if !line[i..].starts_with(',') {
        return None;
    }
    i = skip_ws(line, i + 1);
    if line[i..].starts_with('"') || line[i..].starts_with('\'') {
        i += 1;
    }
    let gid_start = i;
    while line[i..].starts_with(|c: char| c.is_ascii_digit()) {
        i += 1;
    }
    if i == gid_start {
        return None;
    }
    let gid = line[gid_start..i].trim_start_matches('0');
    Some((
        if depot.is_empty() { "0" } else { depot }.to_string(),
        if gid.is_empty() { "0" } else { gid }.to_string(),
    ))
}

fn comment_lines_at(text: &str, indices: &HashSet<usize>) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if indices.contains(&index)
            && let Some(indent) = active_pin_indent(line)
        {
            out.push(format!("{}-- {}", &line[..indent], &line[indent..]));
        } else {
            out.push((*line).to_string());
        }
    }
    let ending = if text.ends_with('\n') { "\n" } else { "" };
    format!("{}{ending}", out.join("\n"))
}

fn app_is_installed(steam_path: &Path, app_id: &str) -> bool {
    crate::steam_path::libraries(steam_path)
        .iter()
        .any(|library| {
            library
                .join("steamapps")
                .join(format!("appmanifest_{app_id}.acf"))
                .is_file()
        })
}

/// One active pin discovered in a stplug-in Lua file.
struct ActivePinRef {
    app_id: String,
    path: PathBuf,
    gid: String,
    line_idx: usize,
}

fn active_pin_refs(app_id: &str, path: &Path, text: &str) -> Vec<(String, ActivePinRef)> {
    text.lines()
        .enumerate()
        .filter_map(|(line_idx, line)| {
            active_pin_depot_gid(line).map(|(depot, gid)| {
                (
                    depot,
                    ActivePinRef {
                        app_id: app_id.to_string(),
                        path: path.to_path_buf(),
                        gid,
                        line_idx,
                    },
                )
            })
        })
        .collect()
}

/// Sanitize a Lua text about to be installed for `app_id` against
/// conflicting active pins in OTHER stplug-in Lua files:
/// * if an installed app already pins the depot differently, comment
///   this app's conflicting pin;
/// * otherwise, if this app is installed, comment the conflicting pin
///   in the uninstalled other app's Lua;
/// * if neither app is installed, existing pins win and this pin is
///   commented.
pub fn sanitize_shared_depot_pins(steam_path: &Path, app_id: &str, lua_text: &str) -> String {
    let Some(root) = stplugin_root(steam_path) else {
        return lua_text.to_string();
    };
    if !root.is_dir() {
        return lua_text.to_string();
    }
    let target_pins = active_pin_refs(app_id, Path::new(""), lua_text);
    if target_pins.is_empty() {
        return lua_text.to_string();
    }

    let mut other_texts: HashMap<PathBuf, String> = HashMap::new();
    let mut other_pins: HashMap<String, Vec<ActivePinRef>> = HashMap::new();
    for path in lua_candidates(&root) {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_digits(stem) || stem == app_id {
            continue;
        }
        let text = match read_lua_text_result(&path) {
            Ok(text) => text,
            Err(err) => {
                tracing::debug!("update_pins: could not read {}: {err}", path.display());
                continue;
            }
        };
        for (depot, reference) in active_pin_refs(stem, &path, &text) {
            other_pins.entry(depot).or_default().push(reference);
        }
        other_texts.insert(path, text);
    }

    let target_installed = app_is_installed(steam_path, app_id);
    let mut target_comment: HashSet<usize> = HashSet::new();
    let mut other_edits: HashMap<PathBuf, HashSet<usize>> = HashMap::new();
    for (depot, pin) in target_pins {
        let Some(others) = other_pins.get(&depot) else {
            continue;
        };
        let conflicts: Vec<&ActivePinRef> = others.iter().filter(|o| o.gid != pin.gid).collect();
        if conflicts.is_empty() {
            continue;
        }
        let any_installed = conflicts
            .iter()
            .any(|o| app_is_installed(steam_path, &o.app_id));
        if any_installed || !target_installed {
            target_comment.insert(pin.line_idx);
            tracing::warn!(
                "update_pins: shared depot {depot} conflict for app {app_id}; keeping existing pin and commenting this app's pin"
            );
        } else {
            for other in conflicts {
                if other_edits
                    .entry(other.path.clone())
                    .or_default()
                    .insert(other.line_idx)
                {
                    tracing::warn!(
                        "update_pins: shared depot {depot} conflict between installed app {app_id} and uninstalled app {}; commenting the latter's pin",
                        other.app_id
                    );
                }
            }
        }
    }

    for (path, indices) in other_edits {
        let Some(text) = other_texts.get(&path) else {
            continue;
        };
        let rewritten = comment_lines_at(text, &indices);
        if let Err(err) = crate::fs_atomic::write_atomic(&path, rewritten.as_bytes()) {
            tracing::warn!("update_pins: could not rewrite {}: {err}", path.display());
        }
    }
    comment_lines_at(lua_text, &target_comment)
}

/// Startup repair for existing conflicting Lua pins: for each depot
/// with multiple active gids, if exactly one gid is used by installed
/// apps, comment conflicting pins on uninstalled apps. Returns the
/// number of lines commented.
pub fn resolve_shared_depot_conflicts(steam_path: &Path) -> usize {
    let Some(root) = stplugin_root(steam_path) else {
        return 0;
    };
    if !root.is_dir() {
        return 0;
    }
    let mut files: HashMap<PathBuf, String> = HashMap::new();
    let mut pins: HashMap<String, Vec<ActivePinRef>> = HashMap::new();
    for path in lua_candidates(&root) {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !is_digits(stem) {
            continue;
        }
        let text = match read_lua_text_result(&path) {
            Ok(text) => text,
            Err(err) => {
                tracing::debug!("update_pins: could not read {}: {err}", path.display());
                continue;
            }
        };
        for (depot, reference) in active_pin_refs(stem, &path, &text) {
            pins.entry(depot).or_default().push(reference);
        }
        files.insert(path, text);
    }

    let mut edits: HashMap<PathBuf, HashSet<usize>> = HashMap::new();
    let mut commented = 0usize;
    for (depot, entries) in pins {
        let gids: HashSet<&String> = entries.iter().map(|e| &e.gid).collect();
        if gids.len() < 2 {
            continue;
        }
        let installed: Vec<&ActivePinRef> = entries
            .iter()
            .filter(|e| app_is_installed(steam_path, &e.app_id))
            .collect();
        if installed.is_empty() {
            continue;
        }
        let installed_gids: HashSet<&String> = installed.iter().map(|e| &e.gid).collect();
        if installed_gids.len() != 1 {
            tracing::warn!(
                "update_pins: shared depot {depot} is pinned differently by multiple installed apps; leaving pins untouched"
            );
            continue;
        }
        let keep_gid = installed[0].gid.clone();
        for entry in &entries {
            if entry.gid == keep_gid || app_is_installed(steam_path, &entry.app_id) {
                continue;
            }
            if edits
                .entry(entry.path.clone())
                .or_default()
                .insert(entry.line_idx)
            {
                commented += 1;
                tracing::warn!(
                    "update_pins: commenting conflicting shared-depot {depot} pin in uninstalled app {}",
                    entry.app_id
                );
            }
        }
    }
    for (path, indices) in edits {
        if let Some(text) = files.get(&path) {
            let rewritten = comment_lines_at(text, &indices);
            if let Err(err) = crate::fs_atomic::write_atomic(&path, rewritten.as_bytes()) {
                tracing::warn!("update_pins: could not rewrite {}: {err}", path.display());
            }
        }
    }
    commented
}

// ── Game discovery ───────────────────────────────────────────────

/// The stplug-in root for `steam_path`, or `None` when `steam_path`
/// is empty or not a directory (Python's `stplugin_root`, minus
/// `~` expansion).
fn stplugin_root(steam_path: &Path) -> Option<PathBuf> {
    if steam_path.as_os_str().is_empty() || !steam_path.is_dir() {
        return None;
    }
    Some(stplugin_dir(steam_path))
}

fn looks_like_game_lua(path: &Path) -> bool {
    let is_lua = path
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("lua"))
        .unwrap_or(false);
    if !is_lua {
        return false;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    !SKIP_NAMES.contains(&name.as_str()) && !name.contains("letupdate_override")
}

/// The first `addappid\s*\(\s*(\d+)` id in `text` (case-insensitive,
/// whitespace may span lines), mirroring `_ADDAPPID_RE`.
fn first_addappid(text: &str) -> Option<String> {
    // ASCII-lowercasing preserves byte offsets, so positions found
    // in `lower` index `text` correctly.
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let is_ws = |b: u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C);
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("addappid") {
        let at = pos + rel;
        let mut i = at + "addappid".len();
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
            return Some(text[start..i].to_string());
        }
        pos = i;
    }
    None
}

/// A Lua file's app id: its numeric stem (trimmed), else the first
/// `addappid(<id>)` in its text, else empty (Python's
/// `_appid_from_lua`).
fn app_id_from_lua(path: &Path, text: &str) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = stem.trim();
    if is_digits(stem) {
        return stem.to_string();
    }
    first_addappid(text).unwrap_or_default()
}

/// Candidate Lua files under the stplug-in root: `*.lua` directly in
/// it (sorted by file name, case-insensitive), then `*/*.lua` one
/// level down (sorted by full path, case-insensitive) — Python's
/// `discover_games` glob order.
fn lua_candidates(root: &Path) -> Vec<PathBuf> {
    let is_lua_file = |p: &Path| {
        p.is_file()
            && p.extension()
                .map(|ext| ext.eq_ignore_ascii_case("lua"))
                .unwrap_or(false)
    };
    let name_key = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    };
    let path_key = |p: &Path| p.to_string_lossy().to_lowercase();

    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::debug!("update_pins: could not list {}: {err}", root.display());
            return Vec::new();
        }
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();

    let mut top: Vec<PathBuf> = entries.iter().filter(|p| is_lua_file(p)).cloned().collect();
    top.sort_by(|a, b| {
        name_key(a)
            .cmp(&name_key(b))
            .then_with(|| path_key(a).cmp(&path_key(b)))
    });

    let mut nested: Vec<PathBuf> = Vec::new();
    for dir in entries.iter().filter(|p| p.is_dir()) {
        match std::fs::read_dir(dir) {
            Ok(sub) => {
                nested.extend(sub.flatten().map(|e| e.path()).filter(|p| is_lua_file(p)));
            }
            Err(err) => {
                tracing::debug!("update_pins: could not list {}: {err}", dir.display());
            }
        }
    }
    nested.sort_by(|a, b| path_key(a).cmp(&path_key(b)));

    top.extend(nested);
    top
}

/// One pinned game discovered under the stplug-in root.
struct DiscoveredGame {
    app_id: String,
    path: PathBuf,
    /// True when the game has commented pins only (Python's
    /// `allow_update = active == 0 and commented > 0`).
    allow_update: bool,
    pin_depots: HashSet<String>,
}

/// Pinned games under the stplug-in root, mirroring `discover_games`:
/// the first file (in candidate order) naming an app id wins, and
/// files with no pin lines neither count nor block a later file for
/// the same app.
fn discover_games(steam_path: &Path) -> Vec<DiscoveredGame> {
    let Some(root) = stplugin_root(steam_path) else {
        tracing::debug!(
            "update_pins: no stplug-in root under {} (empty or not a directory)",
            steam_path.display()
        );
        return Vec::new();
    };
    if !root.is_dir() {
        tracing::debug!(
            "update_pins: stplug-in dir {} does not exist; no pinned games",
            root.display()
        );
        return Vec::new();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut games = Vec::new();
    for path in lua_candidates(&root) {
        if !looks_like_game_lua(&path) {
            continue;
        }
        let text = match read_lua_text_result(&path) {
            Ok(text) => text,
            Err(err) => {
                tracing::debug!("update_pins: could not read {}: {err}", path.display());
                continue;
            }
        };
        let app_id = app_id_from_lua(&path, &text);
        if app_id.is_empty() {
            tracing::debug!("update_pins: no app id in {}; skipping", path.display());
            continue;
        }
        if seen.contains(&app_id) {
            tracing::debug!(
                "update_pins: duplicate lua for app {app_id} at {}; first file wins",
                path.display()
            );
            continue;
        }
        let (active, commented) = count_pins(&text);
        if active == 0 && commented == 0 {
            tracing::debug!(
                "update_pins: no setManifestid pins in {}; skipping",
                path.display()
            );
            continue;
        }
        let pin_depots: HashSet<String> = text.lines().filter_map(pin_depot).collect();
        seen.insert(app_id.clone());
        games.push(DiscoveredGame {
            allow_update: active == 0 && commented > 0,
            app_id,
            path,
            pin_depots,
        });
    }
    games
}

/// One per-game (or global-override) write failure recorded in an
/// [`AllowUpdateOutcome`]. For the global override `app_id` is empty
/// and `path` is the override file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinWriteError {
    pub app_id: String,
    pub path: PathBuf,
    pub message: String,
}

/// Result of [`set_game_allow_update`] /
/// [`apply_new_game_update_default`], mirroring the subset of
/// Python's result dict that callers consume (`ok`, `target_found`,
/// `changed_games`/`changed_lines`, `errors`). Callers derive
/// "applied" as `ok && target_found` (Python's `auto_update_defaults`
/// does the same).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowUpdateOutcome {
    /// Python's `ok`: false for an invalid app id or no pinned Lua
    /// (with `errors` empty — no write was attempted) and when any
    /// per-game/global write failed; true when the target was found
    /// and written without errors, and for a disabled new-game
    /// default (`reason=setting_off` in Python).
    pub ok: bool,
    /// A pinned game Lua was found for `target_app_id` (false for an
    /// invalid app id, no pinned Lua, or a disabled new-game default).
    pub target_found: bool,
    /// The trimmed app id the call targeted.
    pub target_app_id: String,
    /// Game Lua files actually rewritten (successful writes only).
    pub changed_games: usize,
    /// Pin lines changed across those rewritten files.
    pub changed_lines: usize,
    /// The global override was (re)written successfully.
    pub global_override: bool,
    /// Per-game / global failures (also logged), in encounter order.
    pub errors: Vec<PinWriteError>,
}

impl AllowUpdateOutcome {
    fn empty(ok: bool, target_app_id: &str) -> Self {
        Self {
            ok,
            target_found: false,
            target_app_id: target_app_id.to_string(),
            changed_games: 0,
            changed_lines: 0,
            global_override: false,
            errors: Vec::new(),
        }
    }

    /// Invalid app id or no pinned Lua: Python reports
    /// `{ok: False, target_found: False}` (`update_pins.py`).
    fn not_found(target_app_id: &str) -> Self {
        Self::empty(false, target_app_id)
    }

    /// Disabled new-game default: Python reports
    /// `{ok: True, reason: "setting_off"}` (`auto_update_defaults.py`).
    fn disabled(target_app_id: &str) -> Self {
        Self::empty(true, target_app_id)
    }
}

/// Internal result of [`apply_selection`], threaded into
/// [`AllowUpdateOutcome`] by `set_game_allow_update`.
struct ApplyOutcome {
    changed_games: usize,
    changed_lines: usize,
    global_override: bool,
    errors: Vec<PinWriteError>,
}

/// Apply an allow-update selection to every discovered game and
/// rewrite the global override (Python's `apply_selection`).
/// Failures are logged and recorded in the returned errors; disk
/// contents are identical to the previous log-and-skip behaviour.
fn apply_selection(steam_path: &Path, allowed: &HashSet<String>) -> ApplyOutcome {
    tracing::debug!(
        "update_pins: applying allow-update selection ({} allowed) under {}",
        allowed.len(),
        steam_path.display()
    );
    let games = discover_games(steam_path);
    let mut changed_games = 0;
    let mut changed_lines = 0;
    let mut errors: Vec<PinWriteError> = Vec::new();
    for game in &games {
        let text = match read_lua_text_result(&game.path) {
            Ok(text) => text,
            Err(err) => {
                tracing::debug!("update_pins: could not read {}: {err}", game.path.display());
                errors.push(PinWriteError {
                    app_id: game.app_id.clone(),
                    path: game.path.clone(),
                    message: err.to_string(),
                });
                continue;
            }
        };
        let (new_text, changed) = rewrite_pin_lines(&text, allowed.contains(&game.app_id));
        if changed > 0 && new_text != text {
            match crate::fs_atomic::write_atomic(&game.path, new_text.as_bytes()) {
                Ok(()) => {
                    tracing::debug!(
                        "update_pins: rewrote pins in {} ({changed} line(s))",
                        game.path.display()
                    );
                    changed_games += 1;
                    changed_lines += changed;
                }
                Err(err) => {
                    tracing::debug!(
                        "update_pins: could not write {}: {err}",
                        game.path.display()
                    );
                    errors.push(PinWriteError {
                        app_id: game.app_id.clone(),
                        path: game.path.clone(),
                        message: err.to_string(),
                    });
                }
            }
        }
    }

    let mut auto_update_depots: HashSet<String> = HashSet::new();
    for game in &games {
        if !allowed.contains(&game.app_id) {
            continue;
        }
        for depot in &game.pin_depots {
            let is_redist = depot
                .parse::<u64>()
                .map(|id| REDIST_DEPOTS.contains(&id))
                .unwrap_or(true);
            if is_digits(depot) && !is_redist {
                auto_update_depots.insert(depot.clone());
            }
        }
    }
    let global_override = match install_with_exclusions(steam_path, &auto_update_depots) {
        Ok(()) => true,
        Err(err) => {
            tracing::error!("update_prompt_override.install failed: {err}");
            tracing::debug!("update_pins: could not write 00_LetUpdate_override.lua");
            errors.push(PinWriteError {
                app_id: String::new(),
                path: override_path(steam_path),
                message: err.to_string(),
            });
            false
        }
    };
    ApplyOutcome {
        changed_games,
        changed_lines,
        global_override,
        errors,
    }
}

// ── Public API ───────────────────────────────────────────────────

/// Set whether `app_id` may auto-update: when `allow` is true the
/// game's `setManifestid` pins are commented out and its depots join
/// the global override's auto-update list; when false the pins are
/// restored and its depots leave the list. Every other discovered
/// game's current state is preserved. Invalid app ids and games
/// with no pinned Lua are no-ops reported as
/// `{ ok: false, target_found: false, .. }` (Python's result dict).
pub fn set_game_allow_update(steam_path: &Path, app_id: &str, allow: bool) -> AllowUpdateOutcome {
    let target = app_id.trim();
    tracing::debug!(
        "update_pins: set_game_allow_update app={target} allow={allow} under {}",
        steam_path.display()
    );
    if !is_digits(target) {
        tracing::debug!("update_pins: invalid app id {target:?}; no-op");
        return AllowUpdateOutcome::not_found(target);
    }
    let games = discover_games(steam_path);
    if !games.iter().any(|game| game.app_id == target) {
        tracing::debug!(
            "update_pins: no pinned lua for app {target} under {}; no-op",
            steam_path.display()
        );
        return AllowUpdateOutcome::not_found(target);
    }
    let mut selected: HashSet<String> = games
        .iter()
        .filter(|game| game.allow_update)
        .map(|game| game.app_id.clone())
        .collect();
    if allow {
        selected.insert(target.to_string());
    } else {
        selected.remove(target);
    }
    let applied = apply_selection(steam_path, &selected);
    let ok = applied.errors.is_empty();
    AllowUpdateOutcome {
        ok,
        target_found: true,
        target_app_id: target.to_string(),
        changed_games: applied.changed_games,
        changed_lines: applied.changed_lines,
        global_override: applied.global_override,
        errors: applied.errors,
    }
}

/// Apply the new-game auto-update default: when `enabled` (the
/// caller-computed result of Python's
/// `auto_enable_new_games_enabled()` — Windows-only, absent setting
/// ⇒ false — combined with the not-previously-registered check),
/// allow updates for the newly registered game. The app id is
/// validated first (Python's invalid-first order): an invalid id
/// reports `{ ok: false, target_found: false, .. }` even when
/// `enabled` is false, while a disabled valid target reports
/// `{ ok: true, target_found: false, .. }`.
pub fn apply_new_game_update_default(
    steam_path: &Path,
    app_id: &str,
    enabled: bool,
) -> AllowUpdateOutcome {
    let target = app_id.trim();
    if !is_digits(target) {
        tracing::debug!("update_pins: new-game default: invalid app id {target:?}; no-op");
        return AllowUpdateOutcome::not_found(target);
    }
    if !enabled {
        tracing::debug!("update_pins: new-game default disabled for app {target}; no-op");
        return AllowUpdateOutcome::disabled(target);
    }
    set_game_allow_update(steam_path, app_id, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    /// The new-format override body, transcribed from Python's
    /// `_render_override_body` in `sff/game/update_prompt_override.py`
    /// (template tokens substituted per case).
    const EXPECTED_TEMPLATE: &str = r#"-- 00_LetUpdate_override.lua
-- Tells LumaCore which depots auto-update. Depots IN this list
-- call skipmanifestpin so the fallback scanner skips them and
-- Steam pulls the latest manifest. Depots NOT in this list keep
-- their setManifestid pins (locked to a specific version).
--
-- STEAMIDRA_EXCLUDED_DEPOTS: __DEPOT_JSON__
--
-- Managed by NeoMidra. Toggle in Settings to remove.

local original_setManifestid = _originals and (_originals.setManifestid or _originals.setmanifestid) or setManifestid

local auto_update_depots = {
__DEPOT_LINES__
}

for depot_id in pairs(auto_update_depots) do
    if skipmanifestpin then skipmanifestpin(depot_id) end
end

local function should_auto_update(depot_id)
    local numeric_id = tonumber(depot_id)
    return numeric_id ~= nil and auto_update_depots[numeric_id] == true
end

local function route_set_manifest(depot_id, manifest_id, size)
    if should_auto_update(depot_id) then
        if skipmanifestpin then skipmanifestpin(depot_id) end
        return nil
    end
    if original_setManifestid then
        return original_setManifestid(depot_id, manifest_id, size)
    end
    return nil
end

function setManifestid(depot_id, manifest_id, size)
    return route_set_manifest(depot_id, manifest_id, size)
end

function setmanifestid(depot_id, manifest_id, size)
    return route_set_manifest(depot_id, manifest_id, size)
end
"#;

    fn expected_override_body(depot_json: &str, depot_lines: &str) -> String {
        EXPECTED_TEMPLATE
            .replace("__DEPOT_JSON__", depot_json)
            .replace("__DEPOT_LINES__", depot_lines)
    }

    fn make_tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        (dir, root)
    }

    fn stplugin(root: &std::path::Path) -> PathBuf {
        root.join("config/stplug-in")
    }

    fn read(path: &std::path::Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn override_migration_rewrites_old_format_only() {
        let (_dir, root) = make_tree();
        let override_path = stplugin(&root).join("00_LetUpdate_override.lua");
        let empty_body = expected_override_body("[]", "    -- No depots selected for auto-update.");

        // No override file at all -> nothing to migrate.
        assert!(!migrate_override_format(&root));

        // Old format (inverted `should_keep_pin` logic, `pinned_depots`
        // name, no `skipmanifestpin`) -> rewritten to the new template
        // with an empty depot list (the old list is not preserved).
        let old_body = "local original_setManifestid = setManifestid\nlocal pinned_depots = {\n    [654321] = true,\n}\n\nfunction setManifestid(depot_id, manifest_id, size)\n    if should_keep_pin(depot_id) and original_setManifestid then\n        return original_setManifestid(depot_id, manifest_id, size)\n    end\nend\n";
        fs::write(&override_path, old_body).unwrap();
        assert!(migrate_override_format(&root));
        assert_eq!(read(&override_path), empty_body);

        // Already new format -> untouched, returns false.
        let new_body = expected_override_body("[654321]", "    [654321] = true,");
        fs::write(&override_path, &new_body).unwrap();
        assert!(!migrate_override_format(&root));
        assert_eq!(read(&override_path), new_body);

        // The `pinned_depots` name alone (without `auto_update_depots`)
        // also triggers migration, even when `skipmanifestpin` appears.
        fs::write(
            &override_path,
            "local pinned_depots = {}\n-- skipmanifestpin\n",
        )
        .unwrap();
        assert!(migrate_override_format(&root));
        assert_eq!(read(&override_path), empty_body);
    }

    #[test]
    fn ensure_helper_installed_only_when_missing() {
        let (_dir, root) = make_tree();
        let override_path = stplugin(&root).join("00_LetUpdate_override.lua");
        let empty_body = expected_override_body("[]", "    -- No depots selected for auto-update.");

        // Missing helper -> installed with the empty-exclusion body
        // (Python `install(steam_path)`), returns true.
        assert!(ensure_helper_installed(&root));
        assert_eq!(read(&override_path), empty_body);

        // Already present -> untouched, returns false (even a
        // hand-written body the startup ensure must not fight).
        fs::write(&override_path, "-- user edit\n").unwrap();
        assert!(!ensure_helper_installed(&root));
        assert_eq!(read(&override_path), "-- user edit\n");
    }

    #[test]
    fn allow_update_false_pins_game_lua_and_override() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        let override_path = plugin.join("00_LetUpdate_override.lua");

        // Game A: one active pin and one indented commented pin.
        let a_original = "addappid(654320)\naddappid(654321)\nsetManifestid(654321,\"18446744073709551614\")\n    --setManifestid(654321, \"999\")\n";
        let a_path = plugin.join("654320.lua");
        fs::write(&a_path, a_original).unwrap();
        // Game B (in a subdirectory): already allowed (commented pin).
        fs::create_dir_all(plugin.join("sub")).unwrap();
        let b_original = "addappid(654322)\n-- setManifestid(654323,\"111\")\n";
        let b_path = plugin.join("sub/654322.lua");
        fs::write(&b_path, b_original).unwrap();
        // Game C: allowed, but its depot is a redistributable depot.
        let c_original = "addappid(654324)\n-- setManifestid(228980,\"222\")\n";
        let c_path = plugin.join("654324.lua");
        fs::write(&c_path, c_original).unwrap();
        // Game D: no pins at all.
        let d_original = "addappid(654325)\n";
        let d_path = plugin.join("654325.lua");
        fs::write(&d_path, d_original).unwrap();
        // Decoy: letupdate-override-named files are never game luas.
        let decoy_original = "addappid(999999)\nsetManifestid(999999,\"333\")\n";
        let decoy_path = plugin.join("foo_letupdate_override.lua");
        fs::write(&decoy_path, decoy_original).unwrap();

        // Invalid app ids and unpinned games are no-ops (no override
        // is written either).
        set_game_allow_update(&root, "not-a-number", true);
        set_game_allow_update(&root, "654325", false);
        assert!(!override_path.exists());
        assert_eq!(read(&d_path), d_original);

        // allow=false: A's pins are all active (its commented pin is
        // uncommented too, as Python's rewrite does), B stays allowed
        // and is the only exclusion; C's redist depot never reaches
        // the override.
        set_game_allow_update(&root, "654320", false);
        let a_pinned = "addappid(654320)\naddappid(654321)\nsetManifestid(654321,\"18446744073709551614\")\n    setManifestid(654321, \"999\")\n";
        assert_eq!(read(&a_path), a_pinned);
        assert_eq!(
            read(&override_path),
            expected_override_body("[654323]", "    [654323] = true,")
        );
        assert_eq!(read(&b_path), b_original);
        assert_eq!(read(&c_path), c_original);
        assert_eq!(read(&decoy_path), decoy_original);

        // allow=true: A's active pins are commented out and its depot
        // joins the override exclusions alongside B's.
        set_game_allow_update(&root, "654320", true);
        let a_allowed = "addappid(654320)\naddappid(654321)\n-- setManifestid(654321,\"18446744073709551614\")\n    -- setManifestid(654321, \"999\")\n";
        assert_eq!(read(&a_path), a_allowed);
        assert_eq!(
            read(&override_path),
            expected_override_body(
                "[654321,654323]",
                "    [654321] = true,\n    [654323] = true,"
            )
        );
        assert_eq!(read(&decoy_path), decoy_original);

        // allow=false again: both of A's pin lines become active
        // (indentation preserved, comment markers stripped) and its
        // depot leaves the override.
        set_game_allow_update(&root, "654320", false);
        assert_eq!(read(&a_path), a_pinned);
        assert_eq!(
            read(&override_path),
            expected_override_body("[654323]", "    [654323] = true,")
        );
    }

    #[test]
    fn new_game_default_applies_when_enabled() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        let override_path = plugin.join("00_LetUpdate_override.lua");

        let lua_original = "addappid(654320)\nsetManifestid(654321,\"18446744073709551614\")\n";
        let lua_path = plugin.join("654320.lua");
        fs::write(&lua_path, lua_original).unwrap();

        // Disabled: the pinned lua is untouched and no override is
        // written.
        apply_new_game_update_default(&root, "654320", false);
        assert_eq!(read(&lua_path), lua_original);
        assert!(!override_path.exists());

        // Enabled: the new game's pin is commented out and its depot
        // lands in the override's auto-update list.
        apply_new_game_update_default(&root, "654320", true);
        assert_eq!(
            read(&lua_path),
            "addappid(654320)\n-- setManifestid(654321,\"18446744073709551614\")\n"
        );
        assert_eq!(
            read(&override_path),
            expected_override_body("[654321]", "    [654321] = true,")
        );

        // Invalid app ids are a no-op; surrounding whitespace is
        // trimmed like Python's `str.strip`.
        apply_new_game_update_default(&root, "bogus", true);
        apply_new_game_update_default(&root, " 654320 ", true);
        assert_eq!(
            read(&lua_path),
            "addappid(654320)\n-- setManifestid(654321,\"18446744073709551614\")\n"
        );
        assert_eq!(
            read(&override_path),
            expected_override_body("[654321]", "    [654321] = true,")
        );

        // A cp1252-encoded lua (Python `_read_text` fallback) keeps
        // its non-ASCII characters when rewritten as utf-8.
        let cp1252_path = plugin.join("654326.lua");
        fs::write(
            &cp1252_path,
            b"addappid(654326) -- caf\xE9 \x93pin\x94\nsetManifestid(654327,\"1\")\n",
        )
        .unwrap();
        apply_new_game_update_default(&root, "654326", true);
        assert_eq!(
            read(&cp1252_path),
            "addappid(654326) -- caf\u{e9} \u{201c}pin\u{201d}\n-- setManifestid(654327,\"1\")\n"
        );
        assert_eq!(
            read(&override_path),
            expected_override_body(
                "[654321,654327]",
                "    [654321] = true,\n    [654327] = true,"
            )
        );
    }

    #[test]
    fn allow_update_outcome_reports_found_counts_and_disabled() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        let override_path = plugin.join("00_LetUpdate_override.lua");

        let lua_path = plugin.join("700100.lua");
        fs::write(
            &lua_path,
            "addappid(700100)\nsetManifestid(700101,\"1\")\nsetManifestid(700102,\"2\")\n",
        )
        .unwrap();

        // Disabled (new-game default): nothing applied, but not an error.
        let outcome = apply_new_game_update_default(&root, " 700100 ", false);
        assert!(outcome.ok);
        assert!(!outcome.target_found);
        assert_eq!(outcome.target_app_id, "700100");
        assert_eq!(outcome.changed_games, 0);
        assert_eq!(outcome.changed_lines, 0);
        assert!(!outcome.global_override);
        assert!(outcome.errors.is_empty());
        assert!(!override_path.exists());

        // Invalid id: Python reports `ok: False` (errors stays empty,
        // no files touched).
        let outcome = set_game_allow_update(&root, "not-a-number", true);
        assert!(!outcome.ok);
        assert!(!outcome.target_found);
        assert_eq!(outcome.target_app_id, "not-a-number");
        assert!(!outcome.global_override);
        assert!(!override_path.exists());

        // Invalid id is validated before the enabled/setting check, so
        // even a disabled new-game default reports `ok: False`.
        let outcome = apply_new_game_update_default(&root, "bogus", false);
        assert!(!outcome.ok);
        assert!(!outcome.target_found);
        assert_eq!(outcome.target_app_id, "bogus");

        // Numeric id with no pinned lua: Python `ok: False`, not found,
        // no override written.
        let outcome = set_game_allow_update(&root, "700999", true);
        assert!(!outcome.ok);
        assert!(!outcome.target_found);
        assert_eq!(outcome.target_app_id, "700999");
        assert!(!override_path.exists());

        // Enabling with two active pins changes one game / two lines
        // and writes the global override.
        let outcome = set_game_allow_update(&root, "700100", true);
        assert!(outcome.ok, "errors: {:?}", outcome.errors);
        assert!(outcome.target_found);
        assert_eq!(outcome.target_app_id, "700100");
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 2);
        assert!(outcome.global_override);
        assert!(outcome.errors.is_empty());

        // Locking again restores both pins (again one game / two lines).
        let outcome = set_game_allow_update(&root, "700100", false);
        assert!(outcome.ok);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 2);
        assert!(outcome.global_override);

        // Already locked: target is still found, but nothing changes;
        // the global override is still rewritten.
        let outcome = set_game_allow_update(&root, "700100", false);
        assert!(outcome.ok);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 0);
        assert_eq!(outcome.changed_lines, 0);
        assert!(outcome.global_override);
        assert!(outcome.errors.is_empty());

        // New-game default when enabled reports the applied outcome.
        let outcome = apply_new_game_update_default(&root, "700100", true);
        assert!(outcome.ok);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 2);
        assert!(outcome.global_override);
    }

    #[test]
    fn global_override_failure_is_recorded_in_outcome() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        let override_path = plugin.join("00_LetUpdate_override.lua");

        let lua_path = plugin.join("700300.lua");
        fs::write(&lua_path, "addappid(700300)\nsetManifestid(700301,\"1\")\n").unwrap();
        // A directory at the override destination makes the rename fail.
        fs::create_dir_all(&override_path).unwrap();

        let outcome = set_game_allow_update(&root, "700300", true);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 1);
        assert!(!outcome.global_override);
        assert!(!outcome.ok);
        assert_eq!(outcome.errors.len(), 1);
        assert_eq!(outcome.errors[0].app_id, "");
        assert_eq!(outcome.errors[0].path, override_path);
        assert!(!outcome.errors[0].message.is_empty());
        // The blocking directory is untouched and the game pin still toggled.
        assert!(override_path.is_dir());
        assert_eq!(
            read(&lua_path),
            "addappid(700300)\n-- setManifestid(700301,\"1\")\n"
        );
    }

    #[test]
    fn named_lua_file_addappid_whitespace_variants_discovered() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        let override_path = plugin.join("00_LetUpdate_override.lua");

        // Non-numeric filename: the app id comes from the first
        // `addappid(...)`, with whitespace (including newlines) around
        // the argument, mirroring Python's `_ADDAPPID_RE`.
        let title_path = plugin.join("title.lua");
        fs::write(
            &title_path,
            "-- some game\naddappid(\n    700001\n)\nsetManifestid(700011,\"1\")\n",
        )
        .unwrap();
        let other_path = plugin.join("other.lua");
        fs::write(
            &other_path,
            "AddAppId \t(\r\n\t700002)\nsetManifestid(700012,\"2\")\n",
        )
        .unwrap();

        // Direct scanner checks for the whitespace variants.
        assert_eq!(first_addappid("addappid(\n123)"), Some("123".to_string()));
        assert_eq!(
            first_addappid("addappid \t(\r\n\t456)"),
            Some("456".to_string())
        );
        assert_eq!(first_addappid("no pins here"), None);

        let outcome = apply_new_game_update_default(&root, "700001", true);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 1);
        assert_eq!(
            read(&title_path),
            "-- some game\naddappid(\n    700001\n)\n-- setManifestid(700011,\"1\")\n"
        );

        let outcome = set_game_allow_update(&root, "700002", true);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 1);
        // (`\r\n` inside the whitespace is normalized to `\n` by the
        // line rewrite, as before.)
        assert_eq!(
            read(&other_path),
            "AddAppId \t(\n\t700002)\n-- setManifestid(700012,\"2\")\n"
        );
        assert_eq!(
            read(&override_path),
            expected_override_body(
                "[700011,700012]",
                "    [700011] = true,\n    [700012] = true,"
            )
        );
    }

    #[test]
    fn override_migration_is_old_trigger_alone() {
        let (_dir, root) = make_tree();
        let override_path = stplugin(&root).join("00_LetUpdate_override.lua");
        let empty_body = expected_override_body("[]", "    -- No depots selected for auto-update.");

        // `is_old` alone: `should_keep_pin(depot_id) and
        // original_setManifestid` present, but no `skipmanifestpin` and
        // no `pinned_depots` name anywhere.
        let old_body = "local original_setManifestid = setManifestid\nfunction setManifestid(depot_id, manifest_id, size)\n    if should_keep_pin(depot_id) and original_setManifestid then\n        return original_setManifestid(depot_id, manifest_id, size)\n    end\nend\n";
        assert!(!old_body.contains("skipmanifestpin"));
        assert!(!old_body.contains("pinned_depots"));
        fs::write(&override_path, old_body).unwrap();
        assert!(migrate_override_format(&root));
        assert_eq!(read(&override_path), empty_body);
    }

    #[test]
    fn undefined_cp1252_bytes_fall_back_to_lossy_and_still_toggle() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        let lua_path = plugin.join("700200.lua");

        // 0x81 / 0x9D are undefined in cp1252: strict cp1252 decoding
        // fails, so Python's `_read_text` falls back to lossy utf-8.
        assert_eq!(decode_cp1252(&[0x81]), None);
        assert_eq!(decode_cp1252(&[0x9D]), None);
        fs::write(
            &lua_path,
            b"addappid(700200) -- \x81 \x9D\nsetManifestid(700201,\"1\")\n",
        )
        .unwrap();

        let outcome = apply_new_game_update_default(&root, "700200", true);
        assert!(outcome.ok);
        assert!(outcome.target_found);
        assert_eq!(outcome.changed_games, 1);
        assert_eq!(outcome.changed_lines, 1);
        // The undefined bytes are written back as U+FFFD replacements
        // and the pin still toggles (no panic, no skipped file).
        assert_eq!(
            read(&lua_path),
            "addappid(700200) -- \u{fffd} \u{fffd}\n-- setManifestid(700201,\"1\")\n"
        );
    }

    fn mark_installed(root: &std::path::Path, app_id: &str) {
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::write(
            root.join("steamapps")
                .join(format!("appmanifest_{app_id}.acf")),
            "",
        )
        .unwrap();
    }

    #[test]
    fn shared_depot_conflict_preserves_installed_game_pin() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        mark_installed(&root, "271590");
        let installed = "addappid(271590)\nsetManifestid(1899671,\"1485889209049850950\")\n";
        let installed_path = plugin.join("271590.lua");
        fs::write(&installed_path, installed).unwrap();

        let target = "addappid(12210)\nsetManifestid(1899671,\"1313721849634300954\")\n";
        let sanitized = sanitize_shared_depot_pins(&root, "12210", target);
        assert!(
            sanitized.contains("-- setManifestid(1899671,\"1313721849634300954\")"),
            "{sanitized}"
        );
        assert!(
            !sanitized
                .lines()
                .any(|line| line.trim_start().starts_with("setManifestid(1899671")),
            "conflicting pin must not stay active: {sanitized}"
        );
        assert_eq!(read(&installed_path), installed, "installed game untouched");
    }

    #[test]
    fn shared_depot_conflict_lets_installed_target_win() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        mark_installed(&root, "400");
        let other = "addappid(500)\nsetManifestid(4001,\"999\")\n";
        let other_path = plugin.join("500.lua");
        fs::write(&other_path, other).unwrap();

        let target = "addappid(400)\nsetManifestid(4001,\"123\")\n";
        let sanitized = sanitize_shared_depot_pins(&root, "400", target);
        assert_eq!(sanitized, target, "installed target keeps its pin");
        assert!(
            read(&other_path).contains("-- setManifestid(4001,\"999\")"),
            "uninstalled conflicting pin comment out: {}",
            read(&other_path)
        );
    }

    #[test]
    fn startup_resolver_comments_only_uninstalled_conflicts() {
        let (_dir, root) = make_tree();
        let plugin = stplugin(&root);
        mark_installed(&root, "271590");
        let installed = "addappid(271590)\nsetManifestid(1899671,\"1485889209049850950\")\n";
        let uninstalled = "addappid(12210)\nsetManifestid(1899671,\"1313721849634300954\")\n";
        let installed_path = plugin.join("271590.lua");
        let uninstalled_path = plugin.join("12210.lua");
        fs::write(&installed_path, installed).unwrap();
        fs::write(&uninstalled_path, uninstalled).unwrap();

        assert_eq!(resolve_shared_depot_conflicts(&root), 1);
        assert_eq!(read(&installed_path), installed);
        assert_eq!(
            read(&uninstalled_path),
            "addappid(12210)\n-- setManifestid(1899671,\"1313721849634300954\")\n"
        );
        // Idempotent: nothing left to comment.
        assert_eq!(resolve_shared_depot_conflicts(&root), 0);
    }
}
