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

//! Steam installation discovery and library-folder resolution.
//!
//! [`validate`] mirrors `validate_steam_path` in `sff/steam_path.py`.
//! [`find`] tries the saved setting first (validated), then the Windows
//! registry candidates mirroring `find_steam_path_from_registry` in
//! `sff/registry_access.py`, validating *each* candidate in order: a
//! stale HKCU value falls through to the HKLM lookup. This is a
//! deliberate deviation from Python, whose registry probe collapses
//! both hives into its first readable value only (aligned instead with
//! the per-probe validation shape of Python's own
//! `steam_path.py:_platform_probes`/`_first_valid_path`). Python's
//! Linux finder candidates are not ported (Windows-only v1), and
//! neither is its interactive manual prompt; `find` returns `None` for
//! the caller to handle.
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
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Whether `path` looks like a Steam root: it is a directory containing a
/// `steamapps` directory. Mirrors `validate_steam_path`, which checks
/// `<path>/steamapps` is a directory (all failures are simply `false`).
pub fn validate(path: &Path) -> bool {
    path.is_dir() && path.join("steamapps").is_dir()
}

/// Resolve the Steam path: the saved setting when it still validates,
/// otherwise the first registry candidate (in the lookup-table order)
/// that validates, otherwise `None`. Each registry candidate is
/// validated individually, so a stale HKCU value falls through to HKLM
/// (deliberate deviation from Python's first-readable collapse; see the
/// module docs).
pub fn find(settings: &Settings) -> Option<PathBuf> {
    #[cfg(windows)]
    let reader = WinRegReader;
    #[cfg(not(windows))]
    let reader = NullReader;
    find_with(settings.steam_path(), &reader)
}

/// Candidate selection behind the [`RegistryReader`] seam: the saved
/// setting when it validates (the registry is not read at all),
/// otherwise the first registry lookup whose value validates, read
/// lazily in [`REGISTRY_LOOKUPS`] order, otherwise `None`.
pub(crate) fn find_with<R: RegistryReader>(saved: Option<PathBuf>, reader: &R) -> Option<PathBuf> {
    match saved {
        Some(saved) if validate(&saved) => {
            tracing::debug!("steam_path: using saved Steam path {}", saved.display());
            return Some(saved);
        }
        Some(saved) => {
            tracing::debug!(
                "steam_path: saved Steam path {} does not validate; trying registry",
                saved.display()
            );
        }
        None => {
            tracing::debug!("steam_path: no saved Steam path; trying registry");
        }
    }
    for lookup in REGISTRY_LOOKUPS {
        match reader.read(lookup) {
            Some(candidate) if validate(&candidate) => {
                tracing::debug!(
                    "steam_path: registry candidate {} validates",
                    candidate.display()
                );
                return Some(candidate);
            }
            Some(candidate) => {
                tracing::debug!(
                    "steam_path: registry candidate {} ({:?} {} {}) does not validate",
                    candidate.display(),
                    lookup.hive,
                    lookup.key,
                    lookup.value
                );
            }
            None => {
                tracing::debug!(
                    "steam_path: no value at {:?} {} {}",
                    lookup.hive,
                    lookup.key,
                    lookup.value
                );
            }
        }
    }
    tracing::debug!("steam_path: no valid Steam path found");
    None
}

/// All Steam library folders for the install rooted at `steam_path`:
/// `steam_path` itself first, then each existing directory named by a
/// `libraryfolders.vdf` entry, in file order, de-duplicated. A missing
/// or unparseable `libraryfolders.vdf` yields just `[steam_path]`.
pub fn libraries(steam_path: &Path) -> Vec<PathBuf> {
    let mut result = vec![steam_path.to_path_buf()];
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(dedupe_key(steam_path));
    let folders = match read_libraryfolders(steam_path) {
        Some(folders) => folders,
        None => return result,
    };
    for candidate in folders {
        if !candidate.is_dir() {
            tracing::debug!(
                "steam_path: libraryfolders entry {} is not a directory; skipping",
                candidate.display()
            );
            continue;
        }
        // First spelling wins: `candidate` is pushed verbatim, only its
        // normalized key is remembered. (Duplicates — entry 0 naming
        // the primary root itself — are the expected case, not logged.)
        if seen.insert(dedupe_key(&candidate)) {
            result.push(candidate);
        }
    }
    result
}

/// Pure extraction of library paths from a parsed `libraryfolders.vdf`
/// document, in file order (duplicate keys kept, matching the storage
/// parser's `Vec` table). Mirrors Python's `_iter_real_libraries`:
/// entries whose key is `contentstatsid` (ASCII case-insensitive) are
/// skipped, as are non-table entries, entries without a `path`, and
/// entries whose `path` is not a string. Nested tables (e.g. `apps`)
/// are never consulted. No numeric-key requirement is imposed.
/// Returns an empty vec when the document has no `libraryfolders`
/// table; file selection is [`read_libraryfolders`]' job, not this
/// function's.
fn libraryfolder_paths(doc: &VdfValue) -> Vec<PathBuf> {
    let Some(entries) = doc.get("libraryfolders").and_then(VdfValue::as_table) else {
        return vec![];
    };
    entries
        .iter()
        .filter(|(key, _)| !key.eq_ignore_ascii_case("contentstatsid"))
        .filter_map(|(_, library)| library.get("path").and_then(VdfValue::as_str))
        .map(PathBuf::from)
        .collect()
}

/// The raw library paths from the first `libraryfolders.vdf` (config
/// first, then steamapps) that reads, parses, and contains a
/// `libraryfolders` table, or `None` when neither file qualifies.
/// Read/parse failures of a candidate are warned about and the next
/// location is tried; a parseable file without the table likewise
/// falls through rather than shadowing the fallback location.
fn read_libraryfolders(steam_path: &Path) -> Option<Vec<PathBuf>> {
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
                if doc
                    .get("libraryfolders")
                    .and_then(VdfValue::as_table)
                    .is_some()
                {
                    return Some(libraryfolder_paths(&doc));
                }
                // Parseable but no libraryfolders table: try the next
                // candidate location rather than shadowing it.
                tracing::debug!(
                    "steam_path: no libraryfolders table in {}; trying next candidate",
                    path.display()
                );
            }
            Err(err) => {
                tracing::warn!("Failed to parse {}: {err}", path.display());
            }
        }
    }
    None
}

/// Normalized identity key for de-duplicating library paths: existing
/// paths are canonicalized first (resolving `.`/`..`, junctions and
/// 8.3 names), non-existent ones (e.g. an unconditional primary that
/// does not exist) fall back to lexical normalization. Either way,
/// `\\?\` / `\\?\UNC\` extended-length prefixes are stripped,
/// separators are unified to `\`, trailing `\` is trimmed (the `C:\`
/// root keeps its separator), and — on Windows only, where NTFS is
/// case-insensitive — the key is case-folded. Key-only transform: the
/// spelling kept in [`libraries`] output is never altered. Note the
/// lexical fallback cannot resolve `.`/`..` in a non-existent path.
fn dedupe_key(path: &Path) -> String {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let mut s = resolved.to_string_lossy().replace('/', "\\");
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        s = format!(r"\\{rest}");
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = rest.to_owned();
    }
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    #[cfg(windows)]
    {
        s = s.to_uppercase();
    }
    s
}

/// Registry hive to read a [`RegistryLookup`] from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Hive {
    CurrentUser,
    LocalMachine,
}

/// One registry value to probe: `value` under `key` in `hive`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RegistryLookup {
    pub(crate) hive: Hive,
    pub(crate) key: &'static str,
    pub(crate) value: &'static str,
}

/// The registry probes [`find`] tries, in order, mirroring
/// `find_steam_path_from_registry` in `sff/registry_access.py`: HKCU
/// `SOFTWARE\Valve\Steam` value `SteamPath`, then HKLM
/// `SOFTWARE\WOW6432Node\Valve\Steam` value `InstallPath`.
pub(crate) const REGISTRY_LOOKUPS: [RegistryLookup; 2] = [
    RegistryLookup {
        hive: Hive::CurrentUser,
        key: r"SOFTWARE\Valve\Steam",
        value: "SteamPath",
    },
    RegistryLookup {
        hive: Hive::LocalMachine,
        key: r"SOFTWARE\WOW6432Node\Valve\Steam",
        value: "InstallPath",
    },
];

/// Reads the candidate path for one [`RegistryLookup`], or `None` when
/// the value cannot be read. The seam that keeps the real registry
/// (and its tests) deterministic offline.
pub(crate) trait RegistryReader {
    fn read(&self, lookup: RegistryLookup) -> Option<PathBuf>;
}

/// The production [`RegistryReader`]: the only `winreg` call-site.
#[cfg(windows)]
struct WinRegReader;

#[cfg(windows)]
impl RegistryReader for WinRegReader {
    fn read(&self, lookup: RegistryLookup) -> Option<PathBuf> {
        use winreg::RegKey;
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

        let hive = match lookup.hive {
            Hive::CurrentUser => HKEY_CURRENT_USER,
            Hive::LocalMachine => HKEY_LOCAL_MACHINE,
        };
        let subkey = RegKey::predef(hive).open_subkey(lookup.key).ok()?;
        let value: String = subkey.get_value(lookup.value).ok()?;
        Some(PathBuf::from(value))
    }
}

/// Non-Windows [`RegistryReader`]: no registry, never yields a path.
#[cfg(not(windows))]
struct NullReader;

#[cfg(not(windows))]
impl RegistryReader for NullReader {
    fn read(&self, _lookup: RegistryLookup) -> Option<PathBuf> {
        None
    }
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
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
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
        std::fs::write(root.path().join("config").join("libraryfolders.vdf"), vdf).unwrap();
        assert_eq!(
            libraries(root.path()),
            vec![root.path().to_path_buf(), lib2.path().to_path_buf()]
        );
    }

    // ---- Registry probe seam (D1) ----

    struct FakeReader {
        hkcu: Option<PathBuf>,
        hklm: Option<PathBuf>,
        hkcu_reads: std::cell::Cell<usize>,
        hklm_reads: std::cell::Cell<usize>,
    }

    impl FakeReader {
        fn new(hkcu: Option<PathBuf>, hklm: Option<PathBuf>) -> Self {
            Self {
                hkcu,
                hklm,
                hkcu_reads: std::cell::Cell::new(0),
                hklm_reads: std::cell::Cell::new(0),
            }
        }
    }

    impl RegistryReader for FakeReader {
        fn read(&self, lookup: RegistryLookup) -> Option<PathBuf> {
            match lookup.hive {
                Hive::CurrentUser => {
                    self.hkcu_reads.set(self.hkcu_reads.get() + 1);
                    self.hkcu.clone()
                }
                Hive::LocalMachine => {
                    self.hklm_reads.set(self.hklm_reads.get() + 1);
                    self.hklm.clone()
                }
            }
        }
    }

    fn valid_steam_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("steamapps")).unwrap();
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    fn stale_steam_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-a-steam-root");
        (dir, path)
    }

    #[test]
    fn registry_lookups_match_python_hives() {
        assert_eq!(REGISTRY_LOOKUPS.len(), 2);
        assert_eq!(REGISTRY_LOOKUPS[0].hive, Hive::CurrentUser);
        assert_eq!(REGISTRY_LOOKUPS[0].key, r"SOFTWARE\Valve\Steam");
        assert_eq!(REGISTRY_LOOKUPS[0].value, "SteamPath");
        assert_eq!(REGISTRY_LOOKUPS[1].hive, Hive::LocalMachine);
        assert_eq!(REGISTRY_LOOKUPS[1].key, r"SOFTWARE\WOW6432Node\Valve\Steam");
        assert_eq!(REGISTRY_LOOKUPS[1].value, "InstallPath");
    }

    #[test]
    fn find_with_saved_valid_wins_without_registry_reads() {
        let (_ds, saved) = valid_steam_root();
        let (_dh, hkcu) = valid_steam_root();
        let (_dl, hklm) = valid_steam_root();
        let reader = FakeReader::new(Some(hkcu), Some(hklm));
        assert_eq!(find_with(Some(saved.clone()), &reader), Some(saved));
        assert_eq!(reader.hkcu_reads.get(), 0);
        assert_eq!(reader.hklm_reads.get(), 0);
    }

    #[test]
    fn find_with_saved_stale_hkcu_stale_falls_through_to_hklm() {
        let (_ds, saved) = stale_steam_root();
        let (_dh, hkcu) = stale_steam_root();
        let (_dl, hklm) = valid_steam_root();
        let reader = FakeReader::new(Some(hkcu), Some(hklm.clone()));
        assert_eq!(find_with(Some(saved), &reader), Some(hklm));
        assert_eq!(reader.hkcu_reads.get(), 1);
        assert_eq!(reader.hklm_reads.get(), 1);
    }

    #[test]
    fn find_with_hkcu_valid_wins_without_hklm_read() {
        let (_dh, hkcu) = valid_steam_root();
        let (_dl, hklm) = valid_steam_root();
        let reader = FakeReader::new(Some(hkcu.clone()), Some(hklm));
        assert_eq!(find_with(None, &reader), Some(hkcu));
        assert_eq!(reader.hkcu_reads.get(), 1);
        assert_eq!(reader.hklm_reads.get(), 0);
    }

    #[test]
    fn find_with_hkcu_unreadable_falls_through_to_hklm() {
        let (_dl, hklm) = valid_steam_root();
        let reader = FakeReader::new(None, Some(hklm.clone()));
        assert_eq!(find_with(None, &reader), Some(hklm));
        assert_eq!(reader.hkcu_reads.get(), 1);
        assert_eq!(reader.hklm_reads.get(), 1);
    }

    #[test]
    fn find_with_all_stale_or_absent_returns_none() {
        let (_ds, saved) = stale_steam_root();
        let (_dh, hkcu) = stale_steam_root();
        let reader = FakeReader::new(Some(hkcu), None);
        assert_eq!(find_with(Some(saved), &reader), None);
        assert_eq!(find_with(None, &reader), None);
    }

    // ---- Pure VDF extraction (D3) ----

    fn paths_from_vdf(text: &str) -> Vec<PathBuf> {
        let doc = crate::storage::vdf::parse(text).unwrap();
        libraryfolder_paths(&doc)
    }

    #[test]
    fn libraryfolder_paths_duplicate_keys_preserved_in_file_order() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\"C:/Lib0\"\n\t}\n\t\"0\"\n\t{\n\t\t\"path\"\t\"C:/LibDup\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\"C:/Lib1\"\n\t}\n}\n";
        assert_eq!(
            paths_from_vdf(text),
            vec![
                PathBuf::from("C:/Lib0"),
                PathBuf::from("C:/LibDup"),
                PathBuf::from("C:/Lib1")
            ]
        );
    }

    #[test]
    fn libraryfolder_paths_contentstatsid_case_variant_skipped() {
        // Even a table-shaped ContentStatsID carrying a `path` is skipped:
        // the key filter runs before `path` extraction.
        let text = "\"libraryfolders\"\n{\n\t\"ContentStatsID\"\n\t{\n\t\t\"path\"\t\"C:/ShouldSkip\"\n\t}\n\t\"CONTENTSTATSID\"\t\"999\"\n\t\"0\"\n\t{\n\t\t\"path\"\t\"C:/Good\"\n\t}\n}\n";
        assert_eq!(paths_from_vdf(text), vec![PathBuf::from("C:/Good")]);
    }

    #[test]
    fn libraryfolder_paths_non_table_entry_skipped() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\t\"C:/NotATable\"\n\t\"1\"\n\t{\n\t\t\"path\"\t\"C:/Good\"\n\t}\n}\n";
        assert_eq!(paths_from_vdf(text), vec![PathBuf::from("C:/Good")]);
    }

    #[test]
    fn libraryfolder_paths_missing_or_non_string_path_skipped() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"apps\"\n\t\t{\n\t\t\t\"1\"\t\"2\"\n\t\t}\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\n\t\t{\n\t\t\t\"nested\"\t\"x\"\n\t\t}\n\t}\n\t\"2\"\n\t{\n\t\t\"path\"\t\"C:/Good\"\n\t}\n}\n";
        assert_eq!(paths_from_vdf(text), vec![PathBuf::from("C:/Good")]);
    }

    #[test]
    fn libraryfolder_paths_nested_apps_ignored() {
        let text = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\"C:/Lib0\"\n\t\t\"apps\"\n\t\t{\n\t\t\t\"228980\"\n\t\t\t{\n\t\t\t\t\"path\"\t\"C:/Nested/Secret\"\n\t\t\t}\n\t\t}\n\t}\n}\n";
        assert_eq!(paths_from_vdf(text), vec![PathBuf::from("C:/Lib0")]);
    }

    #[test]
    fn libraryfolder_paths_empty_table_yields_no_paths() {
        let text = "\"libraryfolders\"\n{\n}\n";
        assert_eq!(paths_from_vdf(text), Vec::<PathBuf>::new());
        // No `libraryfolders` table at all also yields nothing (pure layer).
        assert_eq!(paths_from_vdf("\"other\"\t\"x\"\n"), Vec::<PathBuf>::new());
    }

    // ---- Normalized dedupe keys (D2) ----

    #[cfg(windows)]
    #[test]
    fn dedupe_key_normalizes_case_separators_trailing_slash_and_prefix() {
        assert_eq!(
            dedupe_key(Path::new(r"C:\Steam")),
            dedupe_key(Path::new("c:/steam/"))
        );
        assert_eq!(
            dedupe_key(Path::new(r"\\?\C:\Steam")),
            dedupe_key(Path::new(r"C:\Steam"))
        );
        // Root keeps its trailing separator.
        assert_eq!(dedupe_key(Path::new(r"C:\")), dedupe_key(Path::new("c:/")));
    }

    #[test]
    fn libraries_dedupes_trailing_slash_variant_of_primary() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("steamapps")).unwrap();
        let lib2 = tempfile::tempdir().unwrap();
        let trailing = format!("{}/", vdf_path(root.path()));
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            trailing,
            vdf_path(lib2.path())
        );
        std::fs::write(
            root.path().join("steamapps").join("libraryfolders.vdf"),
            vdf,
        )
        .unwrap();
        assert_eq!(
            libraries(root.path()),
            vec![root.path().to_path_buf(), lib2.path().to_path_buf()]
        );
    }

    #[cfg(windows)]
    #[test]
    fn libraries_dedupes_uppercase_variant_of_primary() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("steamapps")).unwrap();
        let lib2 = tempfile::tempdir().unwrap();
        let upper = root.path().to_string_lossy().to_uppercase();
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            vdf_path(Path::new(&upper)),
            vdf_path(lib2.path())
        );
        std::fs::write(
            root.path().join("steamapps").join("libraryfolders.vdf"),
            vdf,
        )
        .unwrap();
        assert_eq!(
            libraries(root.path()),
            vec![root.path().to_path_buf(), lib2.path().to_path_buf()]
        );
    }

    #[test]
    fn libraries_dedupes_dotdot_variant() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("steamapps")).unwrap();
        let lib = root.path().join("lib");
        std::fs::create_dir(&lib).unwrap();
        let dotdot = format!("{}/../lib", vdf_path(&lib));
        let vdf = format!(
            "\"libraryfolders\"\n{{\n\t\"0\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n\t\"1\"\n\t{{\n\t\t\"path\"\t\t\"{}\"\n\t}}\n}}\n",
            vdf_path(&lib),
            dotdot
        );
        std::fs::write(
            root.path().join("steamapps").join("libraryfolders.vdf"),
            vdf,
        )
        .unwrap();
        assert_eq!(libraries(root.path()), vec![root.path().to_path_buf(), lib]);
    }
}
