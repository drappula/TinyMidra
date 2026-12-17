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

//! The LC Online Fix launch-option toggle: whether an app's Steam
//! `LaunchOptions` carry the exact `-onlinefix` token, and adding or
//! removing that token.
//!
//! Transliterates `sff/game/launch_options.py`
//! (`online_fix_enabled` / `toggle_online_fix` / `set_launch_options`
//! token rules — not `sff/game/online_fix.py`, which has no
//! LaunchOptions logic):
//!
//! * the active account is the first `MostRecent=1` entry in
//!   `config/loginusers.vdf`, else the highest `Timestamp`, reduced
//!   to the low 32 bits (the `userdata/<sid3>` folder name);
//! * the edited file is that user's
//!   `userdata/<sid3>/config/localconfig.vdf`, falling back to the
//!   first sorted userdata folder that has one;
//! * navigation to `UserLocalConfigStore/Software/Valve/Steam/apps`
//!   is case-insensitive, reusing the key casing Steam already chose
//!   and creating missing levels with the canonical casing
//!   (`apps` lowercase, the parents capitalised);
//! * tokens are whitespace-split, `-onlinefix` is appended when
//!   enabling (never duplicated) or every occurrence removed when
//!   disabling, and the result is joined with single spaces.
//!
//! The account/localconfig lookup and the read side are shared with
//! [`crate::library`] (`online_fix_apps`), which implements the same
//! Python rules for the library scan.
//!
//! Deviation: Python refuses to write while Steam is running. Here
//! the caller is responsible for closing Steam first (the app layer,
//! Task 25); this module only edits files. The whole document is
//! re-rendered via [`crate::storage::vdf::render`] and written
//! through a sibling temp file renamed over the destination.

use crate::library;
use crate::storage::vdf::{self, VdfValue};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Serializes the read-modify-write of `localconfig.vdf` so concurrent
/// toggles of different apps cannot overwrite each other's changes.
static LOCALCONFIG_LOCK: Mutex<()> = Mutex::new(());

/// The launch-option token this toggle manages.
const ONLINE_FIX_FLAG: &str = "-onlinefix";

/// `(lookup label, canonical casing)` from the document root down to
/// the `apps` table, mirroring `_navigate_apps` in `launch_options.py`.
const APPS_PATH: [(&str, &str); 5] = [
    ("UserLocalConfigStore", "UserLocalConfigStore"),
    ("Software", "Software"),
    ("Valve", "Valve"),
    ("Steam", "Steam"),
    ("apps", "apps"),
];

/// Errors returned by [`set_enabled`].
#[derive(Debug)]
pub enum OnlineFixError {
    /// No `localconfig.vdf` exists under any userdata folder.
    LocalConfigNotFound { steam_path: PathBuf },
    /// The localconfig file could not be read.
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    /// The localconfig file could not be parsed as VDF.
    Parse {
        path: PathBuf,
        source: vdf::VdfError,
    },
    /// A level on the path to `apps/<appid>/LaunchOptions` exists but
    /// is not a table.
    InvalidStructure { path: PathBuf, segment: String },
    /// The re-rendered localconfig could not be written back.
    Write {
        path: PathBuf,
        source: std::io::Error,
    },
}

impl fmt::Display for OnlineFixError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LocalConfigNotFound { steam_path } => write!(
                f,
                "localconfig.vdf not found under {}",
                steam_path.display()
            ),
            Self::Read { path, source } => {
                write!(f, "could not read {}: {source}", path.display())
            }
            Self::Parse { path, source } => {
                write!(f, "could not parse {}: {source}", path.display())
            }
            Self::InvalidStructure { path, segment } => {
                write!(f, "{}: {segment} is not a table", path.display())
            }
            Self::Write { path, source } => {
                write!(f, "could not write {}: {source}", path.display())
            }
        }
    }
}

impl std::error::Error for OnlineFixError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// The active SteamID3 (userdata folder name) for `steam_path`: the
/// first `MostRecent=1` entry in `config/loginusers.vdf`, else the
/// entry with the highest `Timestamp`, reduced to the low 32 bits.
/// Mirrors `_active_steamid3` in `sff/game/launch_options.py` (shared
/// with [`crate::library`]).
pub fn active_steam_id3(steam_path: &Path) -> Option<String> {
    library::active_steam_id3(steam_path)
}

/// Whether `app_id`'s `LaunchOptions` contain the exact `-onlinefix`
/// token. Mirrors `online_fix_enabled` in `launch_options.py`, read
/// through the library scan's one-shot map (`library::online_fix_apps`).
pub fn is_enabled(steam_path: &Path, app_id: &str) -> bool {
    library::online_fix_apps(steam_path).contains(app_id)
}

fn table_entries<'a>(
    value: &'a mut VdfValue,
    segment: &str,
    path: &Path,
) -> Result<&'a mut Vec<(String, VdfValue)>, OnlineFixError> {
    match value {
        VdfValue::Table(entries) => Ok(entries),
        VdfValue::Str(_) => Err(OnlineFixError::InvalidStructure {
            path: path.to_path_buf(),
            segment: segment.to_string(),
        }),
    }
}

/// The child table for `key` under `parent` (case-insensitive,
/// existing casing reused), created with `canonical` casing when
/// absent — Python's `_navigate_apps(..., create=True)` step.
fn ensure_table<'a>(
    parent: &'a mut VdfValue,
    key: &str,
    canonical: &str,
    path: &Path,
) -> Result<&'a mut VdfValue, OnlineFixError> {
    let entries = table_entries(parent, key, path)?;
    if let Some(pos) = entries
        .iter()
        .position(|(k, _)| k.eq_ignore_ascii_case(key))
    {
        return match &mut entries[pos].1 {
            VdfValue::Table(_) => Ok(&mut entries[pos].1),
            VdfValue::Str(_) => Err(OnlineFixError::InvalidStructure {
                path: path.to_path_buf(),
                segment: key.to_string(),
            }),
        };
    }
    entries.push((canonical.to_string(), VdfValue::Table(Vec::new())));
    let last = entries.len() - 1;
    Ok(&mut entries[last].1)
}

/// Write `contents` over `path` atomically, so an interrupted write
/// cannot leave a truncated localconfig behind. Delegates to the
/// shared [`crate::fs_atomic::write_atomic`] (unique temp sibling +
/// fsync + rename) instead of a private deterministic-`.tmp` sibling
/// two writers could collide on.
fn write_atomic(path: &Path, contents: &str) -> Result<(), OnlineFixError> {
    crate::fs_atomic::write_atomic(path, contents.as_bytes()).map_err(|source| {
        OnlineFixError::Write {
            path: path.to_path_buf(),
            source,
        }
    })
}

/// Add (`enabled`) or remove (`!enabled`) the `-onlinefix` token in
/// `app_id`'s `LaunchOptions`, creating the app block and any missing
/// path levels as needed. See the module docs for the exact rules.
///
/// The caller must have closed Steam first: Steam keeps
/// `localconfig.vdf` in memory and overwrites external edits on exit
/// (Python refuses outright; this module leaves that to the caller).
pub fn set_enabled(steam_path: &Path, app_id: &str, enabled: bool) -> Result<(), OnlineFixError> {
    tracing::debug!(
        "online-fix: setting app {app_id} enabled={enabled} under {}",
        steam_path.display()
    );
    let _guard = LOCALCONFIG_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(cfg) = library::find_localconfig(steam_path) else {
        return Err(OnlineFixError::LocalConfigNotFound {
            steam_path: steam_path.to_path_buf(),
        });
    };
    let text = std::fs::read_to_string(&cfg).map_err(|source| OnlineFixError::Read {
        path: cfg.clone(),
        source,
    })?;
    let mut doc = vdf::parse(&text).map_err(|source| OnlineFixError::Parse {
        path: cfg.clone(),
        source,
    })?;

    // Walk (creating) to the apps table, then to the app's block.
    let mut node = &mut doc;
    for (label, canonical) in APPS_PATH {
        node = ensure_table(node, label, canonical, &cfg)?;
    }
    let app_block = ensure_table(node, app_id, app_id, &cfg)?;

    let entries = table_entries(app_block, app_id, &cfg)?;
    let opts_pos = entries
        .iter()
        .position(|(k, _)| k.eq_ignore_ascii_case("LaunchOptions"));
    let current = opts_pos
        .map(|pos| entries[pos].1.as_str().unwrap_or("").to_string())
        .unwrap_or_default();

    let mut tokens: Vec<&str> = current.split_whitespace().collect();
    if enabled {
        if !tokens.contains(&ONLINE_FIX_FLAG) {
            tokens.push(ONLINE_FIX_FLAG);
        }
    } else {
        tokens.retain(|token| *token != ONLINE_FIX_FLAG);
    }
    let new_options = tokens.join(" ");

    // Reuse the existing LaunchOptions key casing when present.
    match opts_pos {
        Some(pos) => entries[pos].1 = VdfValue::Str(new_options),
        None => entries.push(("LaunchOptions".to_string(), VdfValue::Str(new_options))),
    }

    let rendered = vdf::render(&doc);
    let result = write_atomic(&cfg, &rendered);
    if result.is_ok() {
        tracing::debug!(
            "online-fix: LaunchOptions for app {app_id} updated in {} (enabled={enabled})",
            cfg.display()
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::vdf;
    use std::fs;
    use std::path::{Path, PathBuf};

    // SteamID64s whose low 32 bits (the userdata folder names) are
    // 1111 and 2222 respectively.
    const OLDER_ID64: &str = "76561197960266839";
    const NEWER_ID64: &str = "76561197960267950";

    fn make_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(root.join("config")).unwrap();
        (dir, root)
    }

    /// `(steamid64, MostRecent, Timestamp)` rows in `config/loginusers.vdf`.
    fn write_loginusers(root: &Path, users: &[(&str, &str, &str)]) {
        let mut text = String::from("\"users\"\n{\n");
        for (sid64, recent, ts) in users {
            text.push_str(&format!(
                "\t\"{sid64}\"\n\t{{\n\t\t\"MostRecent\"\t\t\"{recent}\"\n\t\t\"Timestamp\"\t\t\"{ts}\"\n\t}}\n"
            ));
        }
        text.push_str("}\n");
        fs::write(root.join("config/loginusers.vdf"), text).unwrap();
    }

    fn write_localconfig(root: &Path, sid3: &str, text: &str) -> PathBuf {
        let dir = root.join("userdata").join(sid3).join("config");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("localconfig.vdf");
        fs::write(&path, text).unwrap();
        path
    }

    /// A `UserLocalConfigStore/Software/Valve/Steam/apps` document whose
    /// `apps` table holds `apps_inner`.
    fn apps_text(apps_inner: &str) -> String {
        format!(
            "\"UserLocalConfigStore\"\n{{\n\t\"Software\"\n\t{{\n\t\t\"Valve\"\n\t\t{{\n\t\t\t\"Steam\"\n\t\t\t{{\n\t\t\t\t\"apps\"\n\t\t\t\t{{\n{apps_inner}\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n\t}}\n}}\n"
        )
    }

    fn app_key(path: &Path, app_id: &str, key: &str) -> Option<String> {
        let text = fs::read_to_string(path).unwrap();
        let doc = vdf::parse(&text).unwrap();
        doc.get("UserLocalConfigStore")?
            .get("Software")?
            .get("Valve")?
            .get("Steam")?
            .get("apps")?
            .get(app_id)?
            .get(key)?
            .as_str()
            .map(|s| s.to_string())
    }

    fn launch_options(path: &Path, app_id: &str) -> Option<String> {
        app_key(path, app_id, "LaunchOptions")
    }

    #[test]
    fn toggle_adds_and_removes_onlinefix_token() {
        let (_dir, root) = make_root();
        write_loginusers(&root, &[(OLDER_ID64, "0", "100"), (NEWER_ID64, "0", "200")]);
        let cfg = write_localconfig(
            &root,
            "2222",
            &apps_text(
                "\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid\"\n\t\t\t\t\t\t\"CustomKey\"\t\t\"keepme\"\n\t\t\t\t\t}\n\t\t\t\t\t\"402\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-windowed\"\n\t\t\t\t\t}\n",
            ),
        );

        assert!(!is_enabled(&root, "400"));
        set_enabled(&root, "400", true).unwrap();
        assert!(is_enabled(&root, "400"));
        // Python appends the flag last and joins tokens with single spaces.
        assert_eq!(
            launch_options(&cfg, "400").as_deref(),
            Some("-novid -onlinefix")
        );
        // Siblings (other keys in the block, other apps) are untouched.
        assert_eq!(app_key(&cfg, "400", "CustomKey").as_deref(), Some("keepme"));
        assert_eq!(launch_options(&cfg, "402").as_deref(), Some("-windowed"));

        // Enabling again is a no-op, not a duplicate token.
        set_enabled(&root, "400", true).unwrap();
        assert_eq!(
            launch_options(&cfg, "400").as_deref(),
            Some("-novid -onlinefix")
        );

        set_enabled(&root, "400", false).unwrap();
        assert!(!is_enabled(&root, "400"));
        assert_eq!(launch_options(&cfg, "400").as_deref(), Some("-novid"));

        // Disabling again is likewise a no-op.
        set_enabled(&root, "400", false).unwrap();
        assert_eq!(launch_options(&cfg, "400").as_deref(), Some("-novid"));

        // Navigation is case-insensitive and reuses Steam's existing
        // key casing instead of writing canonical-cased duplicates.
        fs::write(
            &cfg,
            "\"userlocalconfigstore\"\n{\n\t\"software\"\n\t{\n\t\t\"VALVE\"\n\t\t{\n\t\t\t\"Steam\"\n\t\t\t{\n\t\t\t\t\"APPS\"\n\t\t\t\t{\n\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"launchoptions\"\t\t\"-novid\"\n\t\t\t\t\t}\n\t\t\t\t}\n\t\t\t}\n\t\t}\n\t}\n}\n",
        )
        .unwrap();
        set_enabled(&root, "400", true).unwrap();
        assert_eq!(
            launch_options(&cfg, "400").as_deref(),
            Some("-novid -onlinefix")
        );
        let text = fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("\"launchoptions\""), "got: {text}");
        assert!(!text.contains("\"LaunchOptions\""), "got: {text}");
    }

    #[test]
    fn toggle_creates_launch_options_when_missing() {
        let (_dir, root) = make_root();
        write_loginusers(&root, &[(NEWER_ID64, "0", "200")]);
        // App 401 has a block but no LaunchOptions entry.
        let cfg = write_localconfig(
            &root,
            "2222",
            &apps_text(
                "\t\t\t\t\t\"401\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LastPlayed\"\t\t\"123\"\n\t\t\t\t\t}\n",
            ),
        );

        set_enabled(&root, "401", true).unwrap();
        assert_eq!(launch_options(&cfg, "401").as_deref(), Some("-onlinefix"));
        assert_eq!(app_key(&cfg, "401", "LastPlayed").as_deref(), Some("123"));

        // An app with no block at all gets one created; 401 is untouched.
        set_enabled(&root, "403", true).unwrap();
        assert_eq!(launch_options(&cfg, "403").as_deref(), Some("-onlinefix"));
        assert_eq!(launch_options(&cfg, "401").as_deref(), Some("-onlinefix"));

        // Missing intermediate levels are created too (Python create=True).
        fs::write(&cfg, "\"UserLocalConfigStore\"\n{\n}\n").unwrap();
        set_enabled(&root, "404", true).unwrap();
        assert_eq!(launch_options(&cfg, "404").as_deref(), Some("-onlinefix"));
    }

    #[test]
    fn active_user_is_newest_loginusers_entry() {
        let (_dir, root) = make_root();
        write_loginusers(&root, &[(OLDER_ID64, "0", "100"), (NEWER_ID64, "0", "200")]);
        // Low 32 bits of the newest entry's SteamID64.
        assert_eq!(active_steam_id3(&root).as_deref(), Some("2222"));

        // Only the active (newest) user's localconfig is read and written.
        let older_cfg = write_localconfig(
            &root,
            "1111",
            &apps_text(
                "\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-windowed\"\n\t\t\t\t\t}\n",
            ),
        );
        let newer_cfg = write_localconfig(
            &root,
            "2222",
            &apps_text(
                "\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid\"\n\t\t\t\t\t}\n",
            ),
        );
        assert!(!is_enabled(&root, "400"));
        set_enabled(&root, "400", true).unwrap();
        assert_eq!(
            launch_options(&newer_cfg, "400").as_deref(),
            Some("-novid -onlinefix")
        );
        assert_eq!(
            launch_options(&older_cfg, "400").as_deref(),
            Some("-windowed")
        );

        // MostRecent=1 beats a newer Timestamp (Python breaks on the flag).
        write_loginusers(&root, &[(OLDER_ID64, "1", "100"), (NEWER_ID64, "0", "200")]);
        assert_eq!(active_steam_id3(&root).as_deref(), Some("1111"));

        // No loginusers.vdf at all -> no active user.
        fs::remove_file(root.join("config/loginusers.vdf")).unwrap();
        assert_eq!(active_steam_id3(&root), None);
    }

    #[test]
    fn concurrent_toggles_of_different_apps_do_not_clobber_each_other() {
        use std::sync::{Arc, Barrier};
        let (_dir, root) = make_root();
        write_loginusers(&root, &[(NEWER_ID64, "0", "200")]);
        let cfg = write_localconfig(&root, "2222", &apps_text(""));
        let apps = [
            "400", "401", "402", "403", "404", "405", "406", "407", "408", "409", "410", "411",
            "412", "413", "414", "415",
        ];
        let threads = apps.len();
        let barrier = Arc::new(Barrier::new(threads));
        let mut handles = Vec::new();
        for app in apps {
            let root = root.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                set_enabled(&root, app, true).unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        for app in apps {
            assert!(
                is_enabled(&root, app),
                "app {app} flag lost to concurrent toggle"
            );
            assert_eq!(
                launch_options(&cfg, app).as_deref(),
                Some("-onlinefix"),
                "app {app} LaunchOptions missing"
            );
        }
    }

    #[test]
    fn falls_back_to_first_sorted_userdata_and_errors_without_localconfig() {
        let (_dir, root) = make_root();
        // No loginusers.vdf: the first sorted userdata folder wins.
        let first = write_localconfig(
            &root,
            "1111",
            &apps_text(
                "\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid\"\n\t\t\t\t\t}\n",
            ),
        );
        let second = write_localconfig(
            &root,
            "2222",
            &apps_text(
                "\t\t\t\t\t\"400\"\n\t\t\t\t\t{\n\t\t\t\t\t\t\"LaunchOptions\"\t\t\"-novid\"\n\t\t\t\t\t}\n",
            ),
        );
        set_enabled(&root, "400", true).unwrap();
        assert_eq!(
            launch_options(&first, "400").as_deref(),
            Some("-novid -onlinefix")
        );
        assert_eq!(launch_options(&second, "400").as_deref(), Some("-novid"));

        // No localconfig anywhere: reads are false, writes are an error.
        let (_dir2, empty) = make_root();
        assert!(!is_enabled(&empty, "400"));
        assert_eq!(active_steam_id3(&empty), None);
        assert!(matches!(
            set_enabled(&empty, "400", true),
            Err(OnlineFixError::LocalConfigNotFound { .. })
        ));
    }
}
