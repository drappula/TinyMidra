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

//! Game removal modes.
//!
//! Transliteration of `_bridge_delete_game` in
//! `sff/gui/bridges/misc_bridge.py` (plus `remove_lua_from_steam` in
//! `sff/steam_tools_compat.py`):
//!
//! * [`RemoveMode::Files`] — delete the game folder, then the game's
//!   ACF (so Steam lists it as not installed). The Lua and manifests
//!   stay so a reinstall reuses them. A missing folder is success and
//!   leaves the ACF untouched; an empty `game_path` is an error.
//! * [`RemoveMode::AppList`] — unregister only: delete the stplug-in
//!   Lua (and the stray `config/<app>.lua`), plus the `saved_lua`
//!   copies. ACF, manifests, and game files stay on disk.
//! * [`RemoveMode::Manifests`] — the AppList Lua removal, then purge
//!   this game's `.manifest` files (staging dir first, then
//!   `depotcache` and `config/depotcache`), clear `saved_lua`, and
//!   delete the ACF. The game folder stays.
//! * [`RemoveMode::Full`] — Manifests plus deleting the game folder.
//!
//! Deviations from Python, deliberate:
//!
//! * The SLSsteam `config.yaml` cleanup in the manifests/full path is
//!   skipped: it is Linux-only and this port is Windows-only in v1.
//! * Manifest purge also deletes an exact `<depot>.manifest` beside
//!   Python's `<depot>_*.manifest` glob (the Task 7 brief fixture is
//!   `400.manifest`, and Task 6 counts that name as managed).
//! * Purge depot ids are also read from the stplug-in Lua before it
//!   is deleted; Python reads only the cwd `saved_lua` copy.
//! * Python's `(False, msg)` returns become `Err`s (invalid app id,
//!   Files mode without a game path, Files-mode folder deletion
//!   failure); every other failure is swallowed with a
//!   `tracing::debug!`, mirroring Python's logged-and-continue steps.
//!   An unusable `steam_path` (empty or not a directory) is also an
//!   error, per the brief. Missing files are never errors.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// Removal depth, mirroring Python's `full|manifests|files|applist`
/// mode strings (see module docs).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RemoveMode {
    Full,
    Manifests,
    Files,
    AppList,
}

/// Errors returned by [`delete_game`]. The first three mirror the
/// Python bridge's `(False, msg)` early returns; the last is the
/// Files-mode folder deletion failure Python reports instead of
/// continuing. Everything else is best-effort and returns `Ok`.
#[derive(Debug)]
pub enum RemoveError {
    /// `steam_path` is empty or is not a directory.
    InvalidSteamPath(PathBuf),
    /// `app_id` is empty or is not all ASCII digits.
    InvalidAppId(String),
    /// Files mode was given no recorded install folder.
    NoGamePath,
    /// The game folder exists but could not be deleted (Files mode).
    FolderRemovalFailed {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for RemoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSteamPath(path) => {
                write!(f, "invalid Steam path: {}", path.display())
            }
            Self::InvalidAppId(app_id) => write!(f, "invalid app id: {app_id:?}"),
            Self::NoGamePath => {
                write!(f, "no install folder is recorded for this game")
            }
            Self::FolderRemovalFailed { path, source } => {
                write!(
                    f,
                    "could not delete game folder {}: {source}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for RemoveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::FolderRemovalFailed { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Normalize an app id the way Python's `int(app_id)` does for the
/// filenames it builds: ASCII digits only, leading zeros dropped.
/// Returns `None` for anything else.
fn normalize_app_id(app_id: &str) -> Option<String> {
    if app_id.is_empty() || !app_id.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = app_id.trim_start_matches('0');
    Some(if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    })
}

fn remove_file_quiet(path: &Path) {
    if path.exists() {
        if let Err(err) = std::fs::remove_file(path) {
            tracing::debug!("delete_game: could not remove {}: {err}", path.display());
        }
    }
}

/// The `saved_lua/<app>.lua` copies Python clears: the cwd copy and
/// the app-data-dir copy (`root_folder(outside_internal=True)` in
/// Python, `settings::data_dir()` here), de-duplicated.
fn saved_lua_paths(app_id: &str) -> Vec<PathBuf> {
    let mut paths = BTreeSet::new();
    match std::env::current_dir() {
        Ok(cwd) => {
            paths.insert(cwd.join("saved_lua").join(format!("{app_id}.lua")));
        }
        Err(err) => {
            tracing::debug!("delete_game: cwd lookup failed: {err}");
        }
    }
    paths.insert(
        crate::settings::data_dir()
            .join("saved_lua")
            .join(format!("{app_id}.lua")),
    );
    paths.into_iter().collect()
}

fn remove_saved_lua(app_id: &str) {
    for path in saved_lua_paths(app_id) {
        remove_file_quiet(&path);
    }
}

/// Mirror of `remove_lua_from_steam`: delete
/// `config/stplug-in/<app>.lua` and sweep the stray
/// `config/<app>.lua`. (Python's Linux Steam-stop wrapper is a no-op
/// off Linux.)
fn remove_lua_from_steam(steam_path: &Path, app_id: &str) {
    remove_file_quiet(
        &steam_path
            .join("config")
            .join("stplug-in")
            .join(format!("{app_id}.lua")),
    );
    remove_file_quiet(&steam_path.join("config").join(format!("{app_id}.lua")));
}

/// Delete the first `appmanifest_<app>.acf` found across the Steam
/// libraries, mirroring Python's `get_steam_libs` loop (which stops
/// at the first existing ACF, success or failure).
fn remove_acf(steam_path: &Path, app_id: &str) {
    for lib in crate::steam_path::libraries(steam_path) {
        let acf = lib
            .join("steamapps")
            .join(format!("appmanifest_{app_id}.acf"));
        if acf.exists() {
            if let Err(err) = std::fs::remove_file(&acf) {
                tracing::debug!(
                    "delete_game: ACF removal failed for {}: {err}",
                    acf.display()
                );
            }
            break;
        }
    }
}

/// Depot ids from Lua `text`, mirroring the depot lists in Python's
/// `parse_lua_contents`: keyless `addappid(<id>)` lines plus keyed
/// `addappid(<id>,<slot>,"<key>")` lines, or empty when the Lua has
/// no keyed entry (Python's parse returns `None` then).
fn lua_depot_ids(text: &str) -> Vec<String> {
    let mut no_key: Vec<String> = Vec::new();
    let mut keyed: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.trim_start().strip_prefix("addappid") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('(') else {
            continue;
        };
        let rest = rest.trim_start();
        let id_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
        if id_len == 0 {
            continue;
        }
        let id = &rest[..id_len];
        let after = rest[id_len..].trim_start();
        if after.starts_with(')') {
            no_key.push(id.to_string());
        } else if let Some(after) = after.strip_prefix(',') {
            // Keyed form: `addappid(id, <slot>, "<key>")`.
            let after = after.trim_start();
            let slot_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
            if slot_len == 0 {
                continue;
            }
            let Some(after) = after[slot_len..].trim_start().strip_prefix(',') else {
                continue;
            };
            let after = after.trim_start();
            let Some(quote) = after.chars().next() else {
                continue;
            };
            if quote != '"' && quote != '\'' {
                continue;
            }
            let Some(key_end) = after[1..].find(quote) else {
                continue;
            };
            let key = &after[1..1 + key_end];
            if key.is_empty() || key.chars().any(char::is_whitespace) {
                continue;
            }
            if after[1 + key_end + 1..].trim_start().starts_with(')') {
                keyed.push(id.to_string());
            }
        }
    }
    if keyed.is_empty() {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for id in keyed.into_iter().chain(no_key) {
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    ids
}

fn lua_depot_ids_in_file(path: &Path) -> Vec<String> {
    match std::fs::read(path) {
        Ok(bytes) => lua_depot_ids(&String::from_utf8_lossy(&bytes)),
        Err(err) => {
            tracing::debug!(
                "delete_game: could not read depot lua {}: {err}",
                path.display()
            );
            Vec::new()
        }
    }
}

/// Purge `<depot>_*.manifest` (and exact `<depot>.manifest`, see
/// module docs) for the app and its depots: staging dir first (so a
/// watcher cannot refill depotcache mid-delete), then `depotcache`
/// and `config/depotcache`. Per-file failures are swallowed.
fn purge_manifests(steam_path: &Path, app_id: &str, depot_ids: &[String]) {
    let mut depots: Vec<String> = vec![app_id.to_string()];
    for depot in depot_ids {
        if !depots.contains(depot) {
            depots.push(depot.clone());
        }
    }
    let dirs = [
        crate::settings::data_dir().join("manifests"),
        steam_path.join("depotcache"),
        steam_path.join("config").join("depotcache"),
    ];
    let mut purged = 0usize;
    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!("delete_game: could not list {}: {err}", dir.display());
                continue;
            }
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
                continue;
            };
            let hit = depots.iter().any(|depot| {
                name == format!("{depot}.manifest")
                    || (name.starts_with(&format!("{depot}_")) && name.ends_with(".manifest"))
            });
            if hit && path.is_file() {
                match std::fs::remove_file(&path) {
                    Ok(()) => purged += 1,
                    Err(err) => {
                        tracing::debug!(
                            "delete_game: manifest removal failed for {}: {err}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
    if purged > 0 {
        tracing::debug!("delete_game: purged {purged} manifest file(s) for {app_id}");
    }
}

/// Remove a game from the library and, depending on `mode`, its
/// manifests and/or files. See the module docs for the exact
/// per-mode file effects.
pub fn delete_game(
    steam_path: &Path,
    app_id: &str,
    game_path: &Path,
    mode: RemoveMode,
) -> Result<(), RemoveError> {
    if steam_path.as_os_str().is_empty() || !steam_path.is_dir() {
        return Err(RemoveError::InvalidSteamPath(steam_path.to_path_buf()));
    }
    let Some(app_id) = normalize_app_id(app_id) else {
        return Err(RemoveError::InvalidAppId(app_id.to_string()));
    };
    tracing::debug!(
        "delete_game: mode={mode:?} app={app_id} steam={}",
        steam_path.display()
    );

    match mode {
        RemoveMode::Files => {
            if game_path.as_os_str().is_empty() {
                return Err(RemoveError::NoGamePath);
            }
            if !game_path.is_dir() {
                // Already gone; Python leaves the ACF untouched here.
                tracing::debug!(
                    "delete_game: game folder {} already gone; ACF left untouched",
                    game_path.display()
                );
                return Ok(());
            }
            std::fs::remove_dir_all(game_path).map_err(|source| {
                RemoveError::FolderRemovalFailed {
                    path: game_path.to_path_buf(),
                    source,
                }
            })?;
            // Dropping the ACF makes Steam list the game as not
            // installed; Lua and manifests stay for a reinstall.
            remove_acf(steam_path, &app_id);
            Ok(())
        }
        RemoveMode::AppList => {
            remove_lua_from_steam(steam_path, &app_id);
            remove_saved_lua(&app_id);
            Ok(())
        }
        RemoveMode::Manifests | RemoveMode::Full => {
            // Read depot ids before any Lua is deleted. Python reads
            // only the cwd saved_lua copy for the purge; the
            // stplug-in/data-dir reads are additive (module docs).
            let mut depot_ids = lua_depot_ids_in_file(
                &steam_path
                    .join("config")
                    .join("stplug-in")
                    .join(format!("{app_id}.lua")),
            );
            for path in saved_lua_paths(&app_id) {
                depot_ids.extend(lua_depot_ids_in_file(&path));
            }

            remove_lua_from_steam(steam_path, &app_id);
            // Python also unpins depots/AppID from SLSsteam's
            // config.yaml here; skipped (Linux-only, Windows v1).

            purge_manifests(steam_path, &app_id, &depot_ids);
            // After the purge: it reads the saved Lua for depots.
            remove_saved_lua(&app_id);
            remove_acf(steam_path, &app_id);

            if mode == RemoveMode::Full && !game_path.as_os_str().is_empty() && game_path.is_dir() {
                if let Err(err) = std::fs::remove_dir_all(game_path) {
                    tracing::debug!(
                        "delete_game: folder removal failed for {}: {err}",
                        game_path.display()
                    );
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    /// Tempdir Steam tree: game folder, `steamapps/appmanifest_400.acf`,
    /// `depotcache/400.manifest` (+ gid/depot forms), and
    /// `config/stplug-in/400.lua`. A `401` game sits alongside to prove
    /// nothing unrelated is touched.
    fn make_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        let game = root.join("steamapps/common/Game400");
        fs::create_dir_all(&game).unwrap();
        fs::write(game.join("game.dat"), "payload").unwrap();
        fs::write(
            root.join("steamapps/appmanifest_400.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"400\"\n}\n",
        )
        .unwrap();
        fs::write(
            root.join("steamapps/appmanifest_401.acf"),
            "\"AppState\"\n{\n\t\"appid\"\t\t\"401\"\n}\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        fs::write(
            root.join("config/stplug-in/400.lua"),
            "addappid(400)\naddappid(4001,1,\"key\")\n",
        )
        .unwrap();
        // Stray Lua next to stplug-in (Python sweeps this on remove).
        fs::write(root.join("config/400.lua"), "addappid(400)\n").unwrap();
        fs::create_dir_all(root.join("depotcache")).unwrap();
        fs::write(root.join("depotcache/400.manifest"), "m").unwrap();
        fs::write(root.join("depotcache/400_12345.manifest"), "m").unwrap();
        fs::write(root.join("depotcache/4001_777.manifest"), "m").unwrap();
        fs::write(root.join("depotcache/401.manifest"), "m").unwrap();
        fs::create_dir_all(root.join("config/depotcache")).unwrap();
        fs::write(root.join("config/depotcache/400_999.manifest"), "m").unwrap();
        (dir, root, game)
    }

    fn lua(root: &Path) -> PathBuf {
        root.join("config/stplug-in/400.lua")
    }
    fn stray_lua(root: &Path) -> PathBuf {
        root.join("config/400.lua")
    }
    fn acf(root: &Path) -> PathBuf {
        root.join("steamapps/appmanifest_400.acf")
    }

    #[test]
    fn remove_full_deletes_files_manifests_and_entry() {
        let (_dir, root, game) = make_tree();
        delete_game(&root, "400", &game, RemoveMode::Full).unwrap();
        assert!(!lua(&root).exists());
        assert!(!stray_lua(&root).exists());
        assert!(!acf(&root).exists());
        assert!(!root.join("depotcache/400.manifest").exists());
        assert!(!root.join("depotcache/400_12345.manifest").exists());
        assert!(!root.join("depotcache/4001_777.manifest").exists());
        assert!(!root.join("config/depotcache/400_999.manifest").exists());
        assert!(!game.exists());
        // Unrelated game untouched.
        assert!(root.join("steamapps/appmanifest_401.acf").exists());
        assert!(root.join("depotcache/401.manifest").exists());
    }

    #[test]
    fn remove_manifests_only_keeps_game_files() {
        let (_dir, root, game) = make_tree();
        delete_game(&root, "400", &game, RemoveMode::Manifests).unwrap();
        assert!(!lua(&root).exists());
        assert!(!stray_lua(&root).exists());
        assert!(!acf(&root).exists());
        assert!(!root.join("depotcache/400.manifest").exists());
        assert!(!root.join("depotcache/400_12345.manifest").exists());
        assert!(!root.join("depotcache/4001_777.manifest").exists());
        assert!(!root.join("config/depotcache/400_999.manifest").exists());
        assert!(game.join("game.dat").exists());
        assert!(root.join("depotcache/401.manifest").exists());
    }

    #[test]
    fn remove_files_only_keeps_manifests() {
        let (_dir, root, game) = make_tree();
        delete_game(&root, "400", &game, RemoveMode::Files).unwrap();
        assert!(!game.exists());
        assert!(!acf(&root).exists());
        assert!(lua(&root).exists());
        assert!(stray_lua(&root).exists());
        assert!(root.join("depotcache/400.manifest").exists());
        assert!(root.join("depotcache/400_12345.manifest").exists());
        assert!(root.join("depotcache/4001_777.manifest").exists());
    }

    #[test]
    fn remove_applist_only_removes_lua_registration() {
        // Python parity (deviates from the brief sketch): `applist`
        // removes the stplug-in Lua (and saved_lua), keeping the ACF,
        // manifests, and game files on disk.
        let (_dir, root, game) = make_tree();
        delete_game(&root, "400", &game, RemoveMode::AppList).unwrap();
        assert!(!lua(&root).exists());
        assert!(!stray_lua(&root).exists());
        assert!(acf(&root).exists());
        assert!(root.join("depotcache/400.manifest").exists());
        assert!(game.join("game.dat").exists());
    }

    #[test]
    fn remove_missing_files_are_not_errors() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        let missing_game = root.join("steamapps/common/Nope");
        for mode in [
            RemoveMode::Full,
            RemoveMode::Manifests,
            RemoveMode::Files,
            RemoveMode::AppList,
        ] {
            assert!(
                delete_game(&root, "400", &missing_game, mode).is_ok(),
                "{mode:?} with missing files must be Ok"
            );
        }
        // Full with no recorded game path: Python's `if game_path` guard.
        assert!(delete_game(&root, "400", Path::new(""), RemoveMode::Full).is_ok());
        assert!(delete_game(&root, "400", Path::new(""), RemoveMode::Manifests).is_ok());
        assert!(delete_game(&root, "400", Path::new(""), RemoveMode::AppList).is_ok());
    }

    #[test]
    fn remove_rejects_unusable_inputs() {
        let (_dir, root, game) = make_tree();
        let missing_steam = root.join("does-not-exist");
        assert!(matches!(
            delete_game(&missing_steam, "400", &game, RemoveMode::Full),
            Err(RemoveError::InvalidSteamPath(_))
        ));
        assert!(matches!(
            delete_game(Path::new(""), "400", &game, RemoveMode::Full),
            Err(RemoveError::InvalidSteamPath(_))
        ));
        assert!(matches!(
            delete_game(&root, "abc", &game, RemoveMode::Full),
            Err(RemoveError::InvalidAppId(_))
        ));
        assert!(matches!(
            delete_game(&root, "", &game, RemoveMode::Full),
            Err(RemoveError::InvalidAppId(_))
        ));
        // Files mode needs a recorded install folder (Python parity).
        assert!(matches!(
            delete_game(&root, "400", Path::new(""), RemoveMode::Files),
            Err(RemoveError::NoGamePath)
        ));
        // Nothing was deleted by the rejected calls above except where
        // the call itself was well-formed up to the failing check.
        assert!(lua(&root).exists());
        assert!(acf(&root).exists());
        assert!(game.join("game.dat").exists());
    }
}
