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

use crate::secrets::Secrets;
use rmpv::Value;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Storage keys used in `settings.bin`, copied from the `Settings` enum in
/// `sff/core/structs.py` (`SettingItem.storage_key`).
///
/// Note: `provider_last_update_hubcap` / `_ryuu` / `_depotbox` are kept from
/// the port plan, but Python has no per-provider keys of those names; its
/// actual keys are `provider_last_update_check`, `_attempt`, `_success` and
/// `_error`, so those are included here as well.
pub mod keys {
    pub const STEAM_PATH: &str = "steam_path";
    pub const MORRENUS_KEY: &str = "morrenus_key";
    pub const HUBCAP_KEY_DEAD: &str = "hubcap_key_dead";
    pub const HUBCAP_DISABLED: &str = "hubcap_disabled";
    pub const RYUU_API_KEY: &str = "ryuu_api_key";
    pub const RYUU_KEY: &str = "ryuu_key";
    pub const RYUU_KEY_DEAD: &str = "ryuu_key_dead";
    pub const DEPOTBOX_KEY: &str = "depotbox_key";
    pub const DEPOTBOX_KEY_DEAD: &str = "depotbox_key_dead";
    pub const HIDE_STORE_IMAGES: &str = "hide_store_images";
    pub const CLOSE_TO_TRAY: &str = "close_to_tray";
    pub const AUTO_UPDATE_CHECK: &str = "auto_update_check";
    pub const STORE_BLOCK_NSFW: &str = "store_block_nsfw";
    pub const ONLINEFIX_SHOW_PRESENCE: &str = "onlinefix_show_presence";
    pub const MANIFEST_PRESERVE: &str = "manifest_preserve";
    pub const MANIFEST_UPDATE_ENABLED: &str = "manifest_update_enabled";
    pub const MANIFEST_UPDATE_SOURCES: &str = "manifest_update_sources";
    pub const LUMACORE_INSTALLED_VERSION: &str = "lumacore_installed_version";
    pub const LUMACORE_LATEST_VERSION: &str = "lumacore_latest_version";
    pub const LUMACORE_LAST_CHECK: &str = "lumacore_last_check";
    pub const LAST_SKIPPED_VERSION: &str = "last_skipped_version";
    pub const PROVIDER_CONTRIBUTE_KEYS: &str = "provider_contribute_keys";
    pub const PROVIDER_ENRICH_STEAM_METADATA: &str = "provider_enrich_steam_metadata";
    pub const AUTO_ENABLE_UPDATES_NEW_GAMES: &str = "auto_enable_updates_new_games";
    pub const LET_UPDATE_HELPER_DISABLED: &str = "let_update_helper_disabled";
    pub const WINDOW_GEOMETRY: &str = "window_geometry";
    pub const PROVIDER_LAST_UPDATE_HUBCAP: &str = "provider_last_update_hubcap";
    pub const PROVIDER_LAST_UPDATE_RYUU: &str = "provider_last_update_ryuu";
    pub const PROVIDER_LAST_UPDATE_DEPOTBOX: &str = "provider_last_update_depotbox";
    pub const PROVIDER_LAST_UPDATE_CHECK: &str = "provider_last_update_check";
    pub const PROVIDER_LAST_UPDATE_ATTEMPT: &str = "provider_last_update_attempt";
    pub const PROVIDER_LAST_UPDATE_SUCCESS: &str = "provider_last_update_success";
    pub const PROVIDER_LAST_UPDATE_ERROR: &str = "provider_last_update_error";
    pub const VERSION: &str = "_version";
}

const SETTINGS_FILE_NAME: &str = "settings.bin";
/// Mirrors `SETTINGS_VERSION` in `sff/core/storage/settings.py`.
const SETTINGS_VERSION: &str = "1.1.0";
/// Python's `settings.get("_version", "0.0.0")` default for an absent key.
const ABSENT_VERSION: &str = "0.0.0";

/// The directory containing the running executable, mirroring Python's
/// `sff_data_dir()` semantics for a frozen build (`sys.executable` parent).
/// Falls back to `.` when the executable path cannot be determined.
pub fn data_dir() -> PathBuf {
    match std::env::current_exe() {
        Ok(exe) => exe
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
        Err(err) => {
            tracing::warn!("could not determine executable directory ({err}); falling back to '.'");
            PathBuf::from(".")
        }
    }
}

/// Errors returned by [`Settings::save`].
#[derive(Debug)]
pub enum SettingsError {
    Io(io::Error),
    Encode(rmp_serde::encode::Error),
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "settings I/O error: {err}"),
            Self::Encode(err) => write!(f, "settings encode error: {err}"),
        }
    }
}

impl std::error::Error for SettingsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Encode(err) => Some(err),
        }
    }
}

impl From<io::Error> for SettingsError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<rmp_serde::encode::Error> for SettingsError {
    fn from(err: rmp_serde::encode::Error) -> Self {
        Self::Encode(err)
    }
}

/// Opaque, verbatim-preserving view over the MessagePack map in
/// `<data_dir>/settings.bin`. Unknown keys and values of any MessagePack
/// type round-trip unchanged; only the accessors below interpret values.
///
/// `load` never fails: a missing, empty, or undecodable file starts from an
/// empty map (with a warning log for corruption), mirroring Python's
/// reset-to-defaults behavior in `load_all_settings`.
pub struct Settings {
    entries: Vec<(Value, Value)>,
    secrets: Option<Secrets>,
    path: PathBuf,
}

impl Settings {
    pub fn load(data_dir: &Path) -> Settings {
        let path = data_dir.join(SETTINGS_FILE_NAME);
        let entries = read_entries(&path);
        // `load` must never fail, so a key-store failure degrades to
        // "no secret access" instead of aborting startup.
        let secrets = match Secrets::load_or_create(data_dir) {
            Ok(secrets) => Some(secrets),
            Err(err) => {
                tracing::warn!(
                    "Failed to load secret store from {}: {err}; \
                     secret settings will be unavailable",
                    data_dir.display()
                );
                None
            }
        };
        let mut settings = Self {
            entries,
            secrets,
            path,
        };
        settings.migrate();
        settings
    }

    /// The directory holding `settings.bin` (the `load` argument), so
    /// callers can reload a fresh instance from the same file — e.g.
    /// the app's close-time geometry save merges onto the on-disk map
    /// instead of clobbering stamps other tasks persisted meanwhile.
    pub fn dir(&self) -> &Path {
        self.path.parent().unwrap_or_else(|| Path::new(""))
    }

    /// Atomically write the map to `settings.bin` (temp file in the same
    /// directory, then rename over the destination), like Python's
    /// `_atomic_write_settings`.
    pub fn save(&self) -> Result<(), SettingsError> {
        let bytes = rmp_serde::to_vec(&Value::Map(self.entries.clone()))?;
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let tmp_path = temp_path_for(&self.path);
        if let Err(err) = std::fs::write(&tmp_path, &bytes) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        if let Err(err) = std::fs::rename(&tmp_path, &self.path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }

    pub fn get_bool(&self, key: &str, default: bool) -> bool {
        match self.raw_get(key) {
            Some(Value::Boolean(value)) => *value,
            Some(value) => match value.as_str() {
                Some(s)
                    if s.eq_ignore_ascii_case("true")
                        || s.eq_ignore_ascii_case("1")
                        || s.eq_ignore_ascii_case("yes")
                        || s.eq_ignore_ascii_case("on") =>
                {
                    true
                }
                Some(s)
                    if s.eq_ignore_ascii_case("false")
                        || s.eq_ignore_ascii_case("0")
                        || s.eq_ignore_ascii_case("no")
                        || s.eq_ignore_ascii_case("off") =>
                {
                    false
                }
                _ => default,
            },
            None => default,
        }
    }

    pub fn set_bool(&mut self, key: &str, v: bool) {
        self.set_value(key, Value::Boolean(v));
    }

    pub fn get_string(&self, key: &str) -> Option<String> {
        self.raw_get(key)
            .and_then(|value| value.as_str())
            .map(|s| s.to_string())
    }

    pub fn set_string(&mut self, key: &str, v: &str) {
        self.set_value(key, Value::from(v));
    }

    /// Decrypt a secret stored by [`Settings::set_secret`] (msgpack bin).
    /// Returns `None` when the key is absent, is not binary, or cannot be
    /// decrypted (e.g. the encryption key changed).
    pub fn get_secret(&self, key: &str) -> Option<String> {
        let raw = self.raw_get(key)?;
        let Value::Binary(bytes) = raw else {
            note_secret_failure(key, "stored in an unexpected format; treating as absent");
            return None;
        };
        let Some(secrets) = self.secrets.as_ref() else {
            note_secret_failure(key, "secret store unavailable; treating as absent");
            return None;
        };
        match secrets.decrypt(bytes) {
            Some(value) => Some(value),
            None => {
                note_secret_failure(key, "could not be decrypted; treating as absent");
                None
            }
        }
    }

    pub fn set_secret(&mut self, key: &str, v: &str) {
        match &self.secrets {
            Some(secrets) => {
                let encrypted = secrets.encrypt(v);
                self.set_value(key, Value::Binary(encrypted));
            }
            None => {
                // Never fall back to storing a secret as plaintext.
                tracing::warn!("Cannot store secret setting {key}: secret store unavailable");
            }
        }
    }

    pub fn clear(&mut self, key: &str) {
        self.entries.retain(|(k, _)| k.as_str() != Some(key));
    }

    /// A provider key is dead when its flag is bool `true` or the string
    /// `"true"` in any case (the web UI writes the string form).
    pub fn is_key_dead(&self, dead_key: &str) -> bool {
        match self.raw_get(dead_key) {
            Some(Value::Boolean(true)) => true,
            Some(value) => value
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("true")),
            None => false,
        }
    }

    /// The settings file this instance loaded from
    /// (`<data_dir>/settings.bin`). Lets callers reload a fresh
    /// instance from the same file, mirroring the web UI's
    /// `loadProviderSettings` re-read.
    pub fn file_path(&self) -> &Path {
        &self.path
    }

    pub fn steam_path(&self) -> Option<PathBuf> {
        self.get_string(keys::STEAM_PATH)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    /// The Ryuu API key: `ryuu_api_key`, falling back to the legacy
    /// `ryuu_key` secret.
    pub fn ryuu_key(&self) -> Option<String> {
        self.get_secret(keys::RYUU_API_KEY)
            .or_else(|| self.get_secret(keys::RYUU_KEY))
    }

    pub fn raw_get(&self, key: &str) -> Option<&Value> {
        self.entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    }

    fn set_value(&mut self, key: &str, value: Value) {
        let key_value = Value::from(key);
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| *k == key_value) {
            *existing = value;
        } else {
            self.entries.push((key_value, value));
        }
    }

    /// Transliteration of Python's `migrate_settings` (see
    /// `sff/core/storage/settings.py`), with one deviation: when the loaded
    /// `_version` is newer than the current version (lexicographic string
    /// compare, as in Python), the map and file are left untouched instead of
    /// being downgraded.
    fn migrate(&mut self) {
        let current = self
            .get_string(keys::VERSION)
            .unwrap_or_else(|| ABSENT_VERSION.to_string());
        if current == SETTINGS_VERSION {
            return;
        }
        if current.as_str() > SETTINGS_VERSION {
            tracing::debug!(
                "settings _version {current} is newer than supported {SETTINGS_VERSION}; \
                 leaving the file untouched"
            );
            return;
        }
        tracing::debug!("migrating settings from _version {current} to {SETTINGS_VERSION}");
        if current.as_str() < SETTINGS_VERSION {
            if self.raw_get(keys::PROVIDER_CONTRIBUTE_KEYS).is_none() {
                self.set_bool(keys::PROVIDER_CONTRIBUTE_KEYS, true);
            }
            if self.raw_get(keys::PROVIDER_ENRICH_STEAM_METADATA).is_none() {
                self.set_bool(keys::PROVIDER_ENRICH_STEAM_METADATA, true);
            }
            self.set_string(keys::VERSION, SETTINGS_VERSION);
            // Python writes back immediately during load; keep failures
            // non-fatal here because `load` never fails.
            if let Err(err) = self.save() {
                tracing::warn!(
                    "Failed to write migrated settings to {}: {err}",
                    self.path.display()
                );
            }
        }
    }
}

/// Read and decode the settings map. Missing, empty, non-map, and
/// undecodable files all yield an empty map (with a warning for corruption),
/// mirroring Python's reset-to-defaults path.
fn read_entries(path: &Path) -> Vec<(Value, Value)> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(err) => {
            tracing::warn!(
                "Failed to read settings file {} — resetting to defaults: {err}",
                path.display()
            );
            return Vec::new();
        }
    };
    if bytes.is_empty() {
        return Vec::new();
    }
    match rmp_serde::from_slice::<Value>(&bytes) {
        Ok(Value::Map(pairs)) => dedupe(pairs),
        Ok(other) => {
            tracing::warn!(
                "Settings file {} did not contain a map (got {other:?}) \
                 — resetting to defaults",
                path.display()
            );
            Vec::new()
        }
        Err(err) => {
            tracing::warn!(
                "Failed to unpack settings file {} — resetting to defaults: {err}",
                path.display()
            );
            Vec::new()
        }
    }
}

/// Python decodes into a dict, where a repeated key keeps its first position
/// but its last value. Mirror that so lookup semantics match.
fn dedupe(pairs: Vec<(Value, Value)>) -> Vec<(Value, Value)> {
    let mut entries: Vec<(Value, Value)> = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        if let Some((_, existing)) = entries.iter_mut().find(|(k, _)| *k == key) {
            *existing = value;
        } else {
            entries.push((key, value));
        }
    }
    entries
}

/// Keys whose secret-read failure has already been warned about this
/// process. `get_secret` sits on hot paths (provider-key presence is
/// re-read while rendering), so a broken secret must not flood the log
/// with one warning per read; the first failure per key still leaves a
/// breadcrumb. Only the setting *name* is recorded — never key material.
static SECRET_FAILURE_WARNED: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashSet<String>>,
> = std::sync::OnceLock::new();

fn note_secret_failure(key: &str, what: &str) {
    let warned = SECRET_FAILURE_WARNED.get_or_init(|| std::sync::Mutex::new(Default::default()));
    let mut guard = warned
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.insert(key.to_string()) {
        tracing::warn!("secret setting {key} {what}");
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `settings.<rand>.tmp` next to `path`, mirroring Python's
/// `tempfile.mkstemp(prefix="settings.", suffix=".tmp", dir=...)`.
fn temp_path_for(path: &Path) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!("settings.{}.{}.{}.tmp", std::process::id(), nanos, counter);
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rmpv::Value;
    use std::path::Path;
    use std::sync::Once;

    static MOCK_KEYRING: Once = Once::new();
    const FIXED_KEY: [u8; 32] = [7u8; 32];

    // Force the file fallback / fixed key: replace the OS keyring with
    // keyring's in-memory mock store seeded with a fixed key so tests
    // never touch the developer's real credential manager and secret
    // round-trips stay deterministic across parallel tests.
    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
            #[cfg(windows)]
            {
                let entry =
                    keyring::Entry::new_with_target("sff_tool", "sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode(FIXED_KEY)).unwrap();
            }
            #[cfg(not(windows))]
            {
                let entry = keyring::Entry::new("sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode(FIXED_KEY)).unwrap();
            }
        });
    }

    fn str_value(s: &str) -> Value {
        Value::from(s)
    }

    fn write_map(dir: &Path, pairs: Vec<(Value, Value)>) {
        let bytes = rmp_serde::to_vec(&Value::Map(pairs)).unwrap();
        std::fs::write(dir.join("settings.bin"), bytes).unwrap();
    }

    fn read_map(dir: &Path) -> Vec<(Value, Value)> {
        let bytes = std::fs::read(dir.join("settings.bin")).unwrap();
        match rmp_serde::from_slice::<Value>(&bytes).unwrap() {
            Value::Map(pairs) => pairs,
            other => panic!("expected a map, got {other:?}"),
        }
    }

    fn map_get<'a>(pairs: &'a [(Value, Value)], key: &str) -> Option<&'a Value> {
        pairs
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
    }

    #[test]
    fn settings_corrupt_file_resets_to_defaults() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.bin"), b"\xde\xad\xbe\xef garbage").unwrap();
        let s = Settings::load(dir.path());
        assert_eq!(s.get_string("steam_path"), None);
        assert!(s.get_bool("auto_update_check", true)); // caller default applies
    }

    #[test]
    fn settings_newer_version_preserved() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        write_map(
            dir.path(),
            vec![
                (str_value("_version"), str_value("9.9.9")),
                (str_value("some_future_key"), Value::from(42)),
            ],
        );
        let before = std::fs::read(dir.path().join("settings.bin")).unwrap();

        let s = Settings::load(dir.path());
        // A newer _version leaves both the map and the file untouched.
        assert_eq!(
            std::fs::read(dir.path().join("settings.bin")).unwrap(),
            before
        );
        assert_eq!(s.raw_get("_version"), Some(&str_value("9.9.9")));

        s.save().unwrap();
        let pairs = read_map(dir.path());
        assert_eq!(map_get(&pairs, "some_future_key"), Some(&Value::from(42)));
        assert_eq!(map_get(&pairs, "_version"), Some(&str_value("9.9.9")));
    }

    #[test]
    fn settings_unknown_keys_roundtrip_verbatim() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        write_map(
            dir.path(),
            vec![
                (str_value("ui_mode"), str_value("advanced")),
                (
                    str_value("window_geometry"),
                    Value::Array(vec![Value::from(1), Value::from(2), Value::from(3)]),
                ),
                (str_value("flag_str"), str_value("False")),
                (str_value("flag_bool"), Value::Boolean(false)),
            ],
        );

        let mut s = Settings::load(dir.path());
        s.set_bool("close_to_tray", false);
        s.save().unwrap();

        let pairs = read_map(dir.path());
        assert_eq!(map_get(&pairs, "ui_mode"), Some(&str_value("advanced")));
        assert_eq!(
            map_get(&pairs, "window_geometry"),
            Some(&Value::Array(vec![
                Value::from(1),
                Value::from(2),
                Value::from(3)
            ]))
        );
        assert_eq!(map_get(&pairs, "flag_str"), Some(&str_value("False")));
        assert_eq!(map_get(&pairs, "flag_bool"), Some(&Value::Boolean(false)));
        assert_eq!(
            map_get(&pairs, "close_to_tray"),
            Some(&Value::Boolean(false))
        );
    }

    #[test]
    fn settings_migration_runs_on_load() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        write_map(dir.path(), Vec::new());

        let s = Settings::load(dir.path());
        assert_eq!(s.raw_get("_version"), Some(&str_value("1.1.0")));
        assert_eq!(
            s.raw_get("provider_contribute_keys"),
            Some(&Value::Boolean(true))
        );
        assert_eq!(
            s.raw_get("provider_enrich_steam_metadata"),
            Some(&Value::Boolean(true))
        );

        // Migration writes back immediately, like Python's load.
        let pairs = read_map(dir.path());
        assert_eq!(map_get(&pairs, "_version"), Some(&str_value("1.1.0")));
        assert_eq!(
            map_get(&pairs, "provider_contribute_keys"),
            Some(&Value::Boolean(true))
        );
        assert_eq!(
            map_get(&pairs, "provider_enrich_steam_metadata"),
            Some(&Value::Boolean(true))
        );
    }

    #[test]
    fn settings_secret_and_dead_key_semantics() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".sff_encryption_key"),
            STANDARD.encode(FIXED_KEY),
        )
        .unwrap();

        let mut s = Settings::load(dir.path());
        s.set_secret("morrenus_key", "abc");
        // Secrets are stored encrypted (msgpack bin), never as plaintext.
        assert!(matches!(s.raw_get("morrenus_key"), Some(Value::Binary(_))));
        s.save().unwrap();

        let mut reloaded = Settings::load(dir.path());
        assert_eq!(reloaded.get_secret("morrenus_key").as_deref(), Some("abc"));

        reloaded.set_bool("hubcap_key_dead", true);
        assert!(reloaded.is_key_dead("hubcap_key_dead"));

        reloaded.set_string("ryuu_key_dead", "True");
        assert!(reloaded.is_key_dead("ryuu_key_dead"));
        reloaded.set_string("ryuu_key_dead", "False");
        assert!(!reloaded.is_key_dead("ryuu_key_dead"));

        // Legacy fallback: only ryuu_key set -> ryuu_key() returns it.
        reloaded.set_secret("ryuu_key", "legacy-ryuu");
        assert_eq!(reloaded.ryuu_key().as_deref(), Some("legacy-ryuu"));
    }
}
