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

//! AppManifest (ACF) parsing and download-readiness status.
//!
//! Bit values are `AppState` from `sff/core/storage/acf.py`. The reason
//! precedence is `_readiness` in `sff/gui/bridges/fixes_bridge.py`,
//! transliterated exactly: uninstalled beats update-required, which
//! beats the busy bits, which beat files-missing/corrupt, which beat
//! not-fully-installed, which beats an incomplete byte count.
//!
//! Python folds `StateDownloading` into its busy mask and reports
//! `"busy"` for it; its `"downloading"` reason text is never emitted
//! by `_readiness`. [`Reason::Downloading`] is kept (with its
//! `"downloading"` key) for wire/JS-label parity, but
//! [`status_for`] never returns it.

use crate::storage::vdf::{self, VdfValue};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

// `AppState` flag values from `sff/core/storage/acf.py` (only the bits
// the readiness precedence reads).
const STATE_UNINSTALLED: u64 = 1;
const STATE_UPDATE_REQUIRED: u64 = 2;
const STATE_FULLY_INSTALLED: u64 = 4;
const STATE_FILES_MISSING: u64 = 32;
const STATE_FILES_CORRUPT: u64 = 128;
const STATE_UPDATE_RUNNING: u64 = 256;
const STATE_UPDATE_PAUSED: u64 = 512;
const STATE_UPDATE_STARTED: u64 = 1024;
const STATE_UNINSTALLING: u64 = 2048;
const STATE_RECONFIGURING: u64 = 65_536;
const STATE_VALIDATING: u64 = 131_072;
const STATE_ADDING_FILES: u64 = 262_144;
const STATE_PREALLOCATING: u64 = 524_288;
const STATE_DOWNLOADING: u64 = 1_048_576;
const STATE_STAGING: u64 = 2_097_152;
const STATE_COMMITTING: u64 = 4_194_304;

/// Python `_BUSY_FLAGS` verbatim, including `StateDownloading`
/// (see module docs).
const BUSY_FLAGS: u64 = STATE_DOWNLOADING
    | STATE_UPDATE_RUNNING
    | STATE_UPDATE_PAUSED
    | STATE_UPDATE_STARTED
    | STATE_VALIDATING
    | STATE_RECONFIGURING
    | STATE_ADDING_FILES
    | STATE_PREALLOCATING
    | STATE_STAGING
    | STATE_COMMITTING
    | STATE_UNINSTALLING;

/// Why a game is or is not ready to use. The six variants are the
/// reasons Python's `_readiness`/`_REASON_TEXT` and the JS labels in
/// `fixes.js`/`library_simple.js` use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    NotDownloaded,
    Downloading,
    UpdateRequired,
    Busy,
    Incomplete,
    Ready,
}

impl Reason {
    /// The wire/JS key: `not_downloaded`, `downloading`,
    /// `update_required`, `busy`, `incomplete`, or `ready`.
    pub fn key(&self) -> &'static str {
        match self {
            Reason::NotDownloaded => "not_downloaded",
            Reason::Downloading => "downloading",
            Reason::UpdateRequired => "update_required",
            Reason::Busy => "busy",
            Reason::Incomplete => "incomplete",
            Reason::Ready => "ready",
        }
    }
}

/// The fields of one parsed `appmanifest_<id>.acf` this crate reads.
pub(crate) struct AcfInfo {
    pub library_root: PathBuf,
    pub name: Option<String>,
    pub installdir: Option<String>,
    pub state_flags: u64,
    pub bytes_downloaded: u64,
    pub bytes_total: u64,
    /// False when the `AppState` table is absent or empty; Python's
    /// `_readiness` treats that like a missing ACF.
    pub has_app_state: bool,
    /// `InstalledDepots` as depot -> manifest gid digit strings
    /// (Python `_installed_manifest_map` in `fixes_bridge.py`).
    pub installed_depots: HashMap<String, String>,
}

impl AcfInfo {
    /// `<root>/steamapps/common/<installdir>` when the ACF names one.
    /// Require a single plain folder component so a corrupt/hostile ACF
    /// cannot escape `steamapps/common` via absolute or parent paths.
    pub fn install_path(&self) -> Option<PathBuf> {
        let dir = self.installdir.as_deref()?;
        if dir.is_empty() || dir.ends_with('.') || dir.ends_with(' ') || dir.contains(':') {
            return None;
        }
        let mut components = Path::new(dir).components();
        match (components.next(), components.next()) {
            (Some(std::path::Component::Normal(_)), None) => {
                Some(self.library_root.join("steamapps").join("common").join(dir))
            }
            _ => None,
        }
    }
}

/// Python `_as_int`: parse an integer string, else 0.
fn as_int(value: Option<&VdfValue>) -> u64 {
    value
        .and_then(VdfValue::as_str)
        .map(|s| s.trim().parse::<u64>().unwrap_or(0))
        .unwrap_or(0)
}

/// Read and parse one ACF file. `None` when unreadable or unparseable
/// (Python's `_read_acf` likewise skips such files and tries the next
/// library).
pub(crate) fn read_acf(path: &Path, library_root: &Path) -> Option<AcfInfo> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) => {
            tracing::debug!("failed to read {}: {err}", path.display());
            return None;
        }
    };
    let doc = match vdf::parse(&text) {
        Ok(doc) => doc,
        Err(err) => {
            tracing::debug!("failed to parse {}: {err}", path.display());
            return None;
        }
    };
    let app_state = doc.get("AppState");
    let has_app_state = app_state
        .and_then(VdfValue::as_table)
        .map(|entries| !entries.is_empty())
        .unwrap_or(false);
    let field = |key: &str| {
        app_state
            .and_then(|state| state.get(key))
            .and_then(VdfValue::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    // Python `_installed_manifest_map`: digit depot keys whose
    // sub-table carries a digit `manifest` gid.
    let mut installed_depots: HashMap<String, String> = HashMap::new();
    if let Some(entries) = app_state
        .and_then(|state| state.get("InstalledDepots"))
        .and_then(VdfValue::as_table)
    {
        for (depot, entry) in entries {
            if depot.is_empty() || !depot.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if let Some(gid) = entry.get("manifest").and_then(VdfValue::as_str) {
                // Python `_installed_manifest_map` does not strip:
                // the digit gate applies to the raw value.
                if !gid.is_empty() && gid.bytes().all(|b| b.is_ascii_digit()) {
                    installed_depots.insert(depot.clone(), gid.to_string());
                }
            }
        }
    }
    Some(AcfInfo {
        library_root: library_root.to_path_buf(),
        name: field("name"),
        installdir: field("installdir"),
        state_flags: as_int(app_state.and_then(|state| state.get("StateFlags"))),
        bytes_downloaded: as_int(app_state.and_then(|state| state.get("BytesDownloaded"))),
        bytes_total: as_int(app_state.and_then(|state| state.get("BytesToDownload"))),
        has_app_state,
        installed_depots,
    })
}

/// The first parseable ACF for `app_id` across `steam_paths` (library
/// roots, in order), mirroring `_read_acf` in `fixes_bridge.py`.
pub(crate) fn find_acf(steam_paths: &[PathBuf], app_id: &str) -> Option<AcfInfo> {
    for root in steam_paths {
        let path = root
            .join("steamapps")
            .join(format!("appmanifest_{app_id}.acf"));
        if path.is_file() {
            if let Some(info) = read_acf(&path, root) {
                return Some(info);
            }
        }
    }
    None
}

/// Transliteration of Python `_readiness`, minus its byte counts.
pub(crate) fn readiness(acf: Option<&AcfInfo>) -> (bool, Reason) {
    let Some(acf) = acf.filter(|acf| acf.has_app_state) else {
        return (false, Reason::NotDownloaded);
    };
    let flags = acf.state_flags;
    if flags & STATE_UNINSTALLED != 0 {
        return (false, Reason::NotDownloaded);
    }
    if flags & STATE_UPDATE_REQUIRED != 0 {
        return (false, Reason::UpdateRequired);
    }
    if flags & BUSY_FLAGS != 0 {
        return (false, Reason::Busy);
    }
    if flags & (STATE_FILES_MISSING | STATE_FILES_CORRUPT) != 0 {
        return (false, Reason::Incomplete);
    }
    if flags & STATE_FULLY_INSTALLED == 0 {
        return (false, Reason::Incomplete);
    }
    if acf.bytes_total > 0 && acf.bytes_downloaded < acf.bytes_total {
        return (false, Reason::Incomplete);
    }
    (true, Reason::Ready)
}

/// `(ready, reason)` for `app_id` from the ACF found under
/// `steam_paths` (library roots). No ACF anywhere (or an empty
/// `AppState`) reports `(false, Reason::NotDownloaded)`.
pub fn status_for(steam_paths: &[PathBuf], app_id: &str) -> (bool, Reason) {
    readiness(find_acf(steam_paths, app_id).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Component;

    fn info(installdir: &str) -> AcfInfo {
        AcfInfo {
            library_root: PathBuf::from("steam"),
            name: None,
            installdir: Some(installdir.to_string()),
            state_flags: 0,
            bytes_downloaded: 0,
            bytes_total: 0,
            has_app_state: true,
            installed_depots: HashMap::new(),
        }
    }

    #[test]
    fn install_path_accepts_plain_folder_name() {
        assert_eq!(
            info("Portal").install_path(),
            Some(PathBuf::from("steam/steamapps/common/Portal"))
        );
    }

    #[test]
    fn install_path_rejects_escaping_or_multi_component_installdir() {
        for bad in [
            "",
            ".",
            "..",
            "..\\..\\Windows",
            "../outside",
            "Portal/..",
            "Portal/sub",
            "C:\\Windows",
            "/etc",
            "Portal.",
            "Portal ",
            "Portal:ads",
        ] {
            assert_eq!(info(bad).install_path(), None, "installdir {bad:?}");
        }
    }

    #[test]
    fn install_path_requires_single_normal_component() {
        let path = info("Portal").install_path().unwrap();
        let components: Vec<_> = path.components().collect();
        assert!(matches!(components.last(), Some(Component::Normal(_))));
    }
}
