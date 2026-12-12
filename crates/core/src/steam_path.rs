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
// NeoMidra is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with NeoMidra.  If not, see <https://www.gnu.org/licenses/>.

//! Steam installation discovery and library-folder resolution.
//!
//! [`validate`] mirrors `validate_steam_path` in `sff/steam_path.py`.
//! [`find`] tries the saved setting first (validated), then the Windows
//! registry mirror of `find_steam_path_from_registry` in
//! `sff/registry_access.py` (validated): like Python, the registry probe
//! yields its first readable value only, so a stale HKCU value does not
//! fall through to the HKLM lookup. Python's Linux finder candidates are
//! not ported (Windows-only v1), and neither is its interactive manual
//! prompt; `find` returns `None` for the caller to handle.
//!
//! [`libraries`] returns the primary Steam path first, followed by the
//! existing directories listed in `libraryfolders.vdf`, de-duplicated.
//! Python (`sff/core/storage/vdf.py`) reads
//! `<steam>/config/libraryfolders.vdf`, which is where modern Steam
//! writes it; `<steam>/steamapps/libraryfolders.vdf` (the location named
//! in the port plan, and where very old Steam versions wrote it) is
//! tried as a fallback when the config file is absent or unreadable.

use crate::settings::Settings;
use crate::storage::vdf::{self, VdfValue};
use std::path::{Path, PathBuf};

/// Whether `path` looks like a Steam root: it is a directory containing a
/// `steamapps` directory. Mirrors `validate_steam_path`, which checks
/// `<path>/steamapps` is a directory (all failures are simply `false`).
pub fn validate(path: &Path) -> bool {
    path.is_dir() && path.join("steamapps").is_dir()
}

/// Resolve the Steam path: the saved setting when it still validates,
/// otherwise the registry candidate when that validates, otherwise
/// `None`.
pub fn find(settings: &Settings) -> Option<PathBuf> {
    if let Some(saved) = settings.steam_path() {
        if validate(&saved) {
            return Some(saved);
        }
    }
    let candidate = find_steam_path_from_registry()?;
    validate(&candidate).then_some(candidate)
}

/// All Steam library folders for the install rooted at `steam_path`:
/// `steam_path` itself first, then each existing directory named by a
/// `libraryfolders.vdf` entry, in file order, de-duplicated. A missing
/// or unparseable `libraryfolders.vdf` yields just `[steam_path]`.
pub fn libraries(steam_path: &Path) -> Vec<PathBuf> {
    let mut result = vec![steam_path.to_path_buf()];
    let folders = match read_libraryfolders(steam_path) {
        Some(folders) => folders,
        None => return result,
    };
    for (key, library) in &folders {
        // Python's `_iter_real_libraries` skips `contentstatsid` and any
        // entry that is not a table; `get("path")` on a non-table entry
        // is `None`, so those are skipped by the lookup below.
        if key.eq_ignore_ascii_case("contentstatsid") {
            continue;
        }
        let Some(raw) = library.get("path").and_then(VdfValue::as_str) else {
            continue;
        };
        let candidate = PathBuf::from(raw);
        if !candidate.is_dir() {
            continue;
        }
        if result.iter().any(|p| is_same_path(p, &candidate)) {
            continue;
        }
        result.push(candidate);
    }
    result
}

/// The numbered entries of the first readable, parseable
/// `libraryfolders.vdf` (config first, then steamapps), or `None` when
/// neither file can be read and parsed.
fn read_libraryfolders(steam_path: &Path) -> Option<Vec<(String, VdfValue)>> {
    let candidates = [
        steam_path.join("config").join("libraryfolders.vdf"),
        steam_path.join("steamapps").join("libraryfolders.vdf"),
    ];
    for path in &candidates {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                tracing::warn!("Failed to read {}: {err}", path.display());
                continue;
            }
        };
        match vdf::parse(&text) {
            Ok(doc) => {
                if let Some(folders) = doc
                    .get("libraryfolders")
                    .and_then(VdfValue::as_table)
                    .cloned()
                {
                    return Some(folders);
                }
                // Parseable but no libraryfolders table: try the next
                // candidate location rather than shadowing it.
            }
            Err(err) => {
                tracing::warn!("Failed to parse {}: {err}", path.display());
            }
        }
    }
    None
}

/// Path equality that also matches different spellings of the same
/// directory (e.g. forward slashes in the VDF vs backslashes from the
/// registry), via canonicalization when both paths exist.
fn is_same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

/// Mirror of `find_steam_path_from_registry` in
/// `sff/registry_access.py`: HKCU `SOFTWARE\Valve\Steam` value
/// `SteamPath`, then HKLM `SOFTWARE\WOW6432Node\Valve\Steam` value
/// `InstallPath`; the first value that can be read wins, unvalidated
/// (callers validate via [`validate`]).
#[cfg(windows)]
fn find_steam_path_from_registry() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let lookup = [
        (HKEY_CURRENT_USER, r"SOFTWARE\Valve\Steam", "SteamPath"),
        (
            HKEY_LOCAL_MACHINE,
            r"SOFTWARE\WOW6432Node\Valve\Steam",
            "InstallPath",
        ),
    ];
    for (hive, key_path, value_name) in lookup {
        let key = RegKey::predef(hive);
        let Ok(subkey) = key.open_subkey(key_path) else {
            continue;
        };
        let value: Result<String, _> = subkey.get_value(value_name);
        if let Ok(value) = value {
            return Some(PathBuf::from(value));
        }
    }
    None
}

#[cfg(not(windows))]
fn find_steam_path_from_registry() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use std::path::Path;
    use std::sync::Once;

    static MOCK_KEYRING: Once = Once::new();

    // `Settings::load` touches the OS keyring via the secret store; swap in
    // keyring's in-memory mock (empty, so lookups miss and the file fallback
    // in the temp data dir is used) so tests never touch the real
    // credential manager, mirroring the settings/secrets tests.
    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(
                keyring::mock::default_credential_builder(),
            );
        });
    }

    fn vdf_path(p: &Path) -> String {
        // Forward slashes keep the fixture free of VDF escape concerns.
        p.to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn stale_saved_path_rejected() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap(); // no steamapps/ inside
        let mut s = Settings::load(dir.path());
        s.set_string("steam_path", dir.path().to_str().unwrap());
        assert!(!validate(dir.path()));
        assert!(!validate(&dir.path().join("nonexistent")));
        // Deterministic on any machine: `find` may fall through to the
        // registry and return a real Steam install, but it must never
        // return the stale saved path.
        match find(&s) {
            None => {}
            Some(p) => assert!(validate(&p), "find must never return the stale path"),
        }
    }

    #[test]
    fn valid_saved_path_wins() {
        force_mock_keyring();
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("steamapps")).unwrap();
        assert!(validate(root.path()));

        let data = tempfile::tempdir().unwrap();
        let mut s = Settings::load(data.path());
        s.set_string("steam_path", root.path().to_str().unwrap());
        assert_eq!(find(&s), Some(root.path().to_path_buf()));
    }

    #[test]
    fn libraries_includes_primary_and_vdf_entries() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("steamapps")).unwrap();
        let lib2 = tempfile::tempdir().unwrap();
        let missing = root.path().join("does-not-exist");
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"2\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"contentstatsid\"\t\t\"12345\"\n}}\n",
            vdf_path(root.path()),
            vdf_path(lib2.path()),
            vdf_path(&missing)
        );
        std::fs::write(
            root.path().join("steamapps").join("libraryfolders.vdf"),
            vdf,
        )
        .unwrap();
        // Primary first, the existing second library next, the missing
        // entry dropped, and entry "0" (the primary itself) de-duplicated.
        assert_eq!(
            libraries(root.path()),
            vec![root.path().to_path_buf(), lib2.path().to_path_buf()]
        );
    }

    #[test]
    fn libraries_reads_config_libraryfolders_vdf() {
        // Python's `sff/core/storage/vdf.py` reads
        // `<steam>/config/libraryfolders.vdf` (the location modern Steam
        // writes); `libraries` must find the file there too.
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("steamapps")).unwrap();
        // No libraryfolders.vdf anywhere yet: just the primary.
        assert_eq!(libraries(root.path()), vec![root.path().to_path_buf()]);

        let lib2 = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("config")).unwrap();
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            vdf_path(root.path()),
            vdf_path(lib2.path())
        );
        std::fs::write(
            root.path().join("config").join("libraryfolders.vdf"),
            vdf,
        )
        .unwrap();
        assert_eq!(
            libraries(root.path()),
            vec![root.path().to_path_buf(), lib2.path().to_path_buf()]
        );
    }
}
