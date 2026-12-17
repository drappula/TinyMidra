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

//! Install a provider bundle into a Steam tree: Lua to
//! `config/stplug-in/{app_id}.lua`, manifests to `depotcache/`
//! mirrored to `config/depotcache/`, and depot keys registered in
//! `config/config.vdf`.
//!
//! Transliteration of `install_lua_to_steam` and
//! `sync_manifest_to_config_depotcache` in
//! `sff/steam_tools_compat.py` plus
//! `ConfigVDFWriter.add_decryption_keys_to_config` in
//! `sff/lua/writer.py`, unified over the in-memory bundle
//! (Python composes the same steps from on-disk files at its
//! call sites). Key registration targets
//! `InstallConfigStore/Software/Valve/Steam/depots/<depot>` /
//! `DecryptionKey` in `config/config.vdf`, with the original file
//! copied to `config/config.vdf.backup` first, exactly as Python.
//!
//! Deviations, deliberate:
//! - Every validated manifest is also staged under its canonical
//!   `{depot}_{gid}.manifest` identity name in the caller's staging
//!   dir (`<data_dir>/manifests`, the preserver's canonical store),
//!   mirroring the fixes publish path — without this the preserver
//!   watcher has nothing to restore add-game manifests from. A staging
//!   failure fails the install instead of claiming success while
//!   preservation is unavailable.
//! - Validation before any write: a non-digit `app_id`, a manifest
//!   name that is not a plain file name, and manifest bytes
//!   failing `has_manifest_magic` all abort the install before
//!   anything is written (Python's split steps had no such gate).
//! - Key registration is add-if-absent, as in Python: a depot
//!   already in `config.vdf` keeps its existing key. And
//!   `config.vdf` is only rewritten when a key was actually
//!   added (Python's loader/dumper rewrites it on exit even for
//!   no-op registrations; the parsed content is the same either
//!   way, only formatting/backup side effects differ).
//! - A missing `config.vdf` is treated as an empty document and
//!   created when keys are registered (Python's loader raises on
//!   a missing file).
//! - Depot keys render as lowercase hex (the bundle carries the
//!   decoded bytes; Python preserves the Lua source case).
//! - The Linux Steam stop/restart wrapper Python wraps stplug-in
//!   writes in is not transliterated (Windows-only port v1; the
//!   wrapper is a no-op off Linux anyway).

use crate::LuaBundle;
use crate::is_digit_str;
use crate::manifest::has_manifest_magic;
use neomidra_core::storage::vdf::{self, VdfValue};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Install progress steps, reported after each phase completes:
/// `Lua` after the stplug-in Lua write, `Manifests` after the
/// manifests land in both depotcache dirs, `Registering` after
/// depot-key registration in `config.vdf`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstallStep {
    Lua,
    Manifests,
    Registering,
}

/// Failure modes of [`install_lua_to_steam`]. Validation failures
/// (`InvalidAppId`, `InvalidManifestName`, `InvalidManifest`)
/// happen before any write; `Io`/`ConfigVdf` failures can leave
/// earlier phases written, and a retry overwrites them in place.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("invalid app id: {0:?}")]
    InvalidAppId(String),
    #[error("invalid manifest name: {0:?}")]
    InvalidManifestName(String),
    #[error("manifest {name:?} does not start with the manifest magic")]
    InvalidManifest { name: String },
    #[error("config.vdf malformed at {path}: {message}")]
    ConfigVdf { path: PathBuf, message: String },
    #[error("i/o error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

fn io_error(path: &Path, source: io::Error) -> InstallError {
    InstallError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// True when `name` is a single plain file name (no directory
/// components, drive, or separators) safe to join onto a
/// depotcache dir.
fn is_plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && Path::new(name).file_name().and_then(|f| f.to_str()) == Some(name)
}

/// Lowercase hex encoding of a 32-byte depot key.
fn hex_lower(key: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in key {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Numeric-aware ordering for depot-id strings, so registration
/// output order is deterministic (the bundle carries a
/// `HashMap`); digit strings compare by value, the rest
/// lexicographically.
fn cmp_depot_id(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(x), Ok(y)) => x.cmp(&y).then_with(|| a.cmp(b)),
        _ => a.cmp(b),
    }
}

/// Canonical `{depot}_{gid}.manifest` identity name for a bundle
/// manifest file name (leading zeros normalized away, mirroring
/// the fixes publish path); names that do not parse as
/// `{digits}_{digits}.manifest` keep their literal name.
fn canonical_manifest_name(name: &str) -> String {
    if let Some(stem) = name.to_ascii_lowercase().strip_suffix(".manifest") {
        if let Some((depot, gid)) = stem.split_once('_') {
            if is_digit_str(depot) && is_digit_str(gid) {
                if let (Ok(depot), Ok(gid)) = (depot.parse::<u64>(), gid.parse::<u64>()) {
                    return format!("{depot}_{gid}.manifest");
                }
            }
        }
    }
    name.to_string()
}

/// Write `bundle` into the Steam tree at `steam_path` for
/// `app_id`: the Lua to `config/stplug-in/{app_id}.lua`, each
/// manifest to `depotcache/` and mirrored to
/// `config/depotcache/`, each manifest also staged under its
/// canonical identity name in `staging_dir` for the preserver,
/// and each depot key registered in `config/config.vdf`. All
/// writes overwrite in place, so a retry replaces a partial
/// install. `progress` is called with [`InstallStep::Lua`],
/// [`InstallStep::Manifests`], then [`InstallStep::Registering`]
/// as each phase completes.
pub fn install_lua_to_steam(
    steam_path: &Path,
    staging_dir: &Path,
    app_id: &str,
    bundle: &LuaBundle,
    progress: &(dyn Fn(InstallStep) + Sync),
) -> Result<(), InstallError> {
    tracing::debug!(
        "install: installing bundle for app {app_id} ({} manifest(s), {} depot key(s)) under {}",
        bundle.manifests.len(),
        bundle.depot_keys.len(),
        steam_path.display()
    );
    // Validate everything before writing anything: HTML error
    // pages saved as manifests must never reach the Steam tree.
    if !is_digit_str(app_id) {
        tracing::debug!("install: rejected invalid app id {app_id:?}");
        return Err(InstallError::InvalidAppId(app_id.to_string()));
    }
    for manifest in &bundle.manifests {
        if !is_plain_file_name(&manifest.name) {
            tracing::debug!(
                "install: rejected manifest with unsafe name {:?}",
                manifest.name
            );
            return Err(InstallError::InvalidManifestName(manifest.name.clone()));
        }
        if !has_manifest_magic(&manifest.bytes) {
            tracing::debug!(
                "install: rejected manifest {:?} without manifest magic",
                manifest.name
            );
            return Err(InstallError::InvalidManifest {
                name: manifest.name.clone(),
            });
        }
    }

    // Lua → config/stplug-in/{app_id}.lua (Python
    // `install_lua_to_steam`; `copy2` overwrites like `fs::write`).
    // Sanitize conflicting shared-depot pins against existing stplug-in
    // Luas so an uninstalled app cannot override an installed game.
    let stplugin_dir = steam_path.join("config").join("stplug-in");
    fs::create_dir_all(&stplugin_dir).map_err(|e| io_error(&stplugin_dir, e))?;
    let lua_dest = stplugin_dir.join(format!("{app_id}.lua"));
    let lua_text =
        neomidra_core::update_pins::sanitize_shared_depot_pins(steam_path, app_id, &bundle.lua);
    fs::write(&lua_dest, lua_text.as_bytes()).map_err(|e| io_error(&lua_dest, e))?;
    tracing::info!("installed LUA to Steam config: {}", lua_dest.display());
    progress(InstallStep::Lua);

    // Manifests → depotcache/, mirrored to config/depotcache/
    // (Python's downloader writes the primary copy and
    // `sync_manifest_to_config_depotcache` copies it over).
    if !bundle.manifests.is_empty() {
        let depotcache = steam_path.join("depotcache");
        let config_depotcache = steam_path.join("config").join("depotcache");
        fs::create_dir_all(&depotcache).map_err(|e| io_error(&depotcache, e))?;
        fs::create_dir_all(&config_depotcache).map_err(|e| io_error(&config_depotcache, e))?;
        fs::create_dir_all(staging_dir).map_err(|e| io_error(staging_dir, e))?;
        for manifest in &bundle.manifests {
            let dest = depotcache.join(&manifest.name);
            fs::write(&dest, &manifest.bytes).map_err(|e| io_error(&dest, e))?;
            let mirror = config_depotcache.join(&manifest.name);
            fs::write(&mirror, &manifest.bytes).map_err(|e| io_error(&mirror, e))?;
            // Stage the preserver's canonical copy under the canonical
            // identity name. Failing here must not be reported as a
            // successful install: preservation would silently be broken.
            let staged = staging_dir.join(canonical_manifest_name(&manifest.name));
            neomidra_core::fs_atomic::write_atomic(&staged, &manifest.bytes)
                .map_err(|e| io_error(&staged, e))?;
        }
        tracing::debug!(
            "install: wrote {} manifest(s) to depotcache + config mirror",
            bundle.manifests.len()
        );
    }
    progress(InstallStep::Manifests);

    // Depot keys → config/config.vdf (Python
    // `ConfigVDFWriter.add_decryption_keys_to_config`).
    register_depot_keys(steam_path, &bundle.depot_keys)?;
    progress(InstallStep::Registering);

    Ok(())
}

/// Walk/create the
/// `InstallConfigStore/Software/Valve/Steam/depots` table chain
/// in `doc` (case-insensitive key matching, as Python's
/// `enter_path(..., ignore_case=True)`), returning the `depots`
/// table entries to register into.
fn enter_depot_table<'a>(
    doc: &'a mut VdfValue,
    vdf_path: &Path,
) -> Result<&'a mut Vec<(String, VdfValue)>, InstallError> {
    let entries = match doc {
        VdfValue::Table(entries) => entries,
        VdfValue::Str(_) => {
            return Err(InstallError::ConfigVdf {
                path: vdf_path.to_path_buf(),
                message: "document root is not a table".to_string(),
            });
        }
    };
    enter_table_path(
        entries,
        &["InstallConfigStore", "Software", "Valve", "Steam", "depots"],
        vdf_path,
    )
}

fn enter_table_path<'a>(
    entries: &'a mut Vec<(String, VdfValue)>,
    keys: &[&str],
    vdf_path: &Path,
) -> Result<&'a mut Vec<(String, VdfValue)>, InstallError> {
    let Some((key, rest)) = keys.split_first() else {
        return Ok(entries);
    };
    let pos = match entries
        .iter()
        .position(|(k, _)| k.eq_ignore_ascii_case(key))
    {
        Some(pos) => pos,
        None => {
            entries.push((key.to_string(), VdfValue::Table(Vec::new())));
            entries.len() - 1
        }
    };
    match &mut entries[pos].1 {
        VdfValue::Table(sub) => enter_table_path(sub, rest, vdf_path),
        VdfValue::Str(_) => Err(InstallError::ConfigVdf {
            path: vdf_path.to_path_buf(),
            message: format!("{key:?} is not a table"),
        }),
    }
}

/// Register each depot key in `config/config.vdf` under
/// `InstallConfigStore/Software/Valve/Steam/depots/<depot>` as
/// `{"DecryptionKey": <hex>}`, mirroring
/// `ConfigVDFWriter.add_decryption_keys_to_config`: depots
/// already present keep their existing entry, and the original
/// file is copied to `config/config.vdf.backup` before it is
/// overwritten (a failed backup only logs, as in Python). A
/// missing `config.vdf` starts from an empty document.
fn register_depot_keys(
    steam_path: &Path,
    depot_keys: &HashMap<String, [u8; 32]>,
) -> Result<(), InstallError> {
    tracing::debug!(
        "install: registering {} depot key(s) in config.vdf",
        depot_keys.len()
    );
    let config_dir = steam_path.join("config");
    let vdf_file = config_dir.join("config.vdf");
    let backup_file = config_dir.join("config.vdf.backup");

    let (original, mut doc) = match fs::read(&vdf_file) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes.clone()).map_err(|e| InstallError::ConfigVdf {
                path: vdf_file.clone(),
                message: format!("not valid UTF-8: {e}"),
            })?;
            let doc = vdf::parse(&text).map_err(|e| InstallError::ConfigVdf {
                path: vdf_file.clone(),
                message: e.to_string(),
            })?;
            (Some(bytes), doc)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            tracing::debug!(
                "install: no config.vdf at {}; starting from an empty document",
                vdf_file.display()
            );
            (None, VdfValue::Table(Vec::new()))
        }
        Err(e) => return Err(io_error(&vdf_file, e)),
    };

    let depots = enter_depot_table(&mut doc, &vdf_file)?;
    let mut keys: Vec<(&String, &[u8; 32])> = depot_keys.iter().collect();
    keys.sort_by(|(a, _), (b, _)| cmp_depot_id(a, b));
    let mut added = false;
    for (depot_id, key) in keys {
        if depots.iter().any(|(id, _)| id == depot_id) {
            tracing::debug!("depot {depot_id} already in config.vdf");
            continue;
        }
        depots.push((
            depot_id.clone(),
            VdfValue::Table(vec![(
                "DecryptionKey".to_string(),
                VdfValue::Str(hex_lower(key)),
            )]),
        ));
        added = true;
    }
    if !added {
        tracing::debug!("install: no new depot keys; config.vdf left unchanged");
        return Ok(());
    }

    // Back up the original before overwriting (Python copies
    // `config.vdf.backup` up front and only warns on failure).
    if let Some(bytes) = &original {
        match fs::write(&backup_file, bytes) {
            Ok(()) => {
                tracing::debug!("install: backed up config.vdf to {}", backup_file.display());
            }
            Err(e) => {
                tracing::warn!(
                    "could not back up config.vdf to {}: {e}",
                    backup_file.display()
                );
            }
        }
    }
    fs::create_dir_all(&config_dir).map_err(|e| io_error(&config_dir, e))?;
    // Atomic temp+rename write (the backup above already holds the
    // previous contents), so an interrupted rewrite cannot leave a
    // truncated config.vdf behind.
    neomidra_core::fs_atomic::write_atomic(&vdf_file, vdf::render(&doc).as_bytes())
        .map_err(|e| io_error(&vdf_file, e))?;
    tracing::debug!("install: config.vdf rewritten with new depot keys");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LuaBundle, ManifestFile};
    use neomidra_core::storage::vdf::{self, VdfValue};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    const MANIFEST_NAME: &str = "401_12345.manifest";
    const KEY_HEX: &str = "abababababababababababababababababababababababababababababababab";

    /// Minimal bytes with a valid Steam manifest payload magic
    /// (`has_manifest_magic` only checks the first four bytes).
    fn valid_manifest_bytes() -> Vec<u8> {
        let mut bytes = vec![0xD0, 0x17, 0xF6, 0x71];
        bytes.extend_from_slice(b"fixture-manifest");
        bytes
    }

    fn bundle(manifest_bytes: Vec<u8>) -> LuaBundle {
        LuaBundle {
            lua: "addappid(400)\naddappid(401,1,\"abab\")\n".to_string(),
            manifests: vec![ManifestFile {
                name: MANIFEST_NAME.to_string(),
                bytes: manifest_bytes,
            }],
            depot_keys: HashMap::from([("401".to_string(), [0xAB; 32])]),
        }
    }

    /// Render a `config.vdf` document carrying the given depot keys
    /// under `InstallConfigStore/Software/Valve/Steam/depots` — the
    /// shape `ConfigVDFWriter` manages in Python.
    fn config_vdf_text(depots: &[(&str, &str)]) -> String {
        let depot_entries: Vec<(String, VdfValue)> = depots
            .iter()
            .map(|(id, key)| {
                (
                    id.to_string(),
                    VdfValue::Table(vec![(
                        "DecryptionKey".to_string(),
                        VdfValue::Str(key.to_string()),
                    )]),
                )
            })
            .collect();
        let wrap = |name: &str, inner: Vec<(String, VdfValue)>| {
            VdfValue::Table(vec![(name.to_string(), VdfValue::Table(inner))])
        };
        let steam = VdfValue::Table(vec![("depots".to_string(), VdfValue::Table(depot_entries))]);
        let doc = wrap(
            "InstallConfigStore",
            vec![(
                "Software".to_string(),
                wrap("Valve", vec![("Steam".to_string(), steam)]),
            )],
        );
        vdf::render(&doc)
    }

    fn depot_key_at(root: &Path, depot: &str) -> Option<String> {
        let text = fs::read_to_string(root.join("config/config.vdf")).ok()?;
        let doc = vdf::parse(&text).ok()?;
        doc.get("InstallConfigStore")?
            .get("Software")?
            .get("Valve")?
            .get("Steam")?
            .get("depots")?
            .get(depot)?
            .get("DecryptionKey")?
            .as_str()
            .map(str::to_owned)
    }

    fn progress_recorder(steps: &Mutex<Vec<InstallStep>>) -> impl Fn(InstallStep) + Sync + '_ {
        move |step| steps.lock().unwrap().push(step)
    }

    #[test]
    fn install_writes_lua_manifests_and_keys() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(root.join("config")).unwrap();
        let seed = config_vdf_text(&[("999", "ffff")]);
        fs::write(root.join("config/config.vdf"), &seed).unwrap();

        let bundle = bundle(valid_manifest_bytes());
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        install_lua_to_steam(
            &root,
            &dir.path().join("staging"),
            "400",
            &bundle,
            &progress,
        )
        .unwrap();

        // Lua landed byte-for-byte in the stplug-in dir.
        assert_eq!(
            fs::read(root.join("config/stplug-in/400.lua")).unwrap(),
            bundle.lua.as_bytes()
        );
        // Manifests landed in both depotcache dirs, byte-equal.
        let primary = fs::read(root.join("depotcache").join(MANIFEST_NAME)).unwrap();
        let mirror = fs::read(root.join("config/depotcache").join(MANIFEST_NAME)).unwrap();
        assert_eq!(primary, valid_manifest_bytes());
        assert_eq!(mirror, primary);
        // The preserver's canonical staged copy landed alongside.
        let staged = fs::read(dir.path().join("staging").join(MANIFEST_NAME)).unwrap();
        assert_eq!(staged, valid_manifest_bytes());
        // Depot key registered in config.vdf (the file
        // `ConfigVDFWriter` manages), hex-encoded; the unrelated
        // pre-existing depot entry survived, and the original file
        // was backed up first (Python copies `config.vdf.backup`
        // before mutating).
        assert_eq!(KEY_HEX.len(), 64);
        assert_eq!(depot_key_at(&root, "401").as_deref(), Some(KEY_HEX));
        assert_eq!(depot_key_at(&root, "999").as_deref(), Some("ffff"));
        assert_eq!(
            fs::read_to_string(root.join("config/config.vdf.backup")).unwrap(),
            seed
        );
        // Progress steps observed in order.
        assert_eq!(
            *steps.lock().unwrap(),
            vec![
                InstallStep::Lua,
                InstallStep::Manifests,
                InstallStep::Registering
            ]
        );
    }

    #[test]
    fn reinstall_overwrites_partial_install() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        // Partial/stale prior install: garbage Lua and stale manifest
        // copies, deliberately longer than the bundle content so a
        // non-truncating write would leave a tail behind.
        fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        fs::write(root.join("config/stplug-in/400.lua"), vec![b'X'; 4096]).unwrap();
        for cache in ["depotcache", "config/depotcache"] {
            fs::create_dir_all(root.join(cache)).unwrap();
            fs::write(root.join(cache).join(MANIFEST_NAME), vec![b'Y'; 4096]).unwrap();
        }

        let bundle = bundle(valid_manifest_bytes());
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        install_lua_to_steam(
            &root,
            &dir.path().join("staging"),
            "400",
            &bundle,
            &progress,
        )
        .unwrap();

        assert_eq!(
            fs::read(root.join("config/stplug-in/400.lua")).unwrap(),
            bundle.lua.as_bytes()
        );
        for cache in ["depotcache", "config/depotcache"] {
            assert_eq!(
                fs::read(root.join(cache).join(MANIFEST_NAME)).unwrap(),
                valid_manifest_bytes(),
                "{cache} copy must be replaced with bundle content"
            );
        }
        // No config.vdf existed: registration creates it.
        assert_eq!(depot_key_at(&root, "401").as_deref(), Some(KEY_HEX));
    }

    #[test]
    fn install_rejects_html_manifest_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(&root).unwrap();

        let bundle = bundle(b"<html>404</html>".to_vec());
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let err = install_lua_to_steam(
            &root,
            &dir.path().join("staging"),
            "400",
            &bundle,
            &progress,
        )
        .expect_err("HTML manifest bytes must abort the install");
        assert!(
            matches!(err, InstallError::InvalidManifest { .. }),
            "expected InvalidManifest, got {err:?}"
        );
        // Nothing written: no lua, no manifests, no config tree, and
        // no progress steps.
        assert!(!root.join("config").exists());
        assert!(!root.join("depotcache").exists());
        assert!(steps.lock().unwrap().is_empty());
    }

    #[test]
    fn install_keeps_existing_depot_key() {
        // `ConfigVDFWriter.add_decryption_keys_to_config` only adds a
        // depot entry when the depot is absent ("Already in
        // config.vdf." otherwise) — an existing key is never
        // overwritten, even by a different bundle key.
        let dir = tempfile::tempdir().unwrap();
        let root: PathBuf = dir.path().join("steam");
        fs::create_dir_all(root.join("config")).unwrap();
        let existing = "11".repeat(32);
        fs::write(
            root.join("config/config.vdf"),
            config_vdf_text(&[("401", &existing)]),
        )
        .unwrap();

        let bundle = bundle(valid_manifest_bytes());
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        install_lua_to_steam(
            &root,
            &dir.path().join("staging"),
            "400",
            &bundle,
            &progress,
        )
        .unwrap();

        assert_eq!(
            depot_key_at(&root, "401").as_deref(),
            Some(existing.as_str())
        );
        assert_eq!(
            *steps.lock().unwrap(),
            vec![
                InstallStep::Lua,
                InstallStep::Manifests,
                InstallStep::Registering
            ]
        );
    }

    #[test]
    fn install_comments_conflicting_shared_depot_pin() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::write(root.join("steamapps/appmanifest_271590.acf"), b"").unwrap();
        fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        let installed = "addappid(271590)\nsetManifestid(1899671,\"1485889209049850950\")\n";
        fs::write(root.join("config/stplug-in/271590.lua"), installed).unwrap();

        let bundle = LuaBundle {
            lua: "addappid(12210)\nsetManifestid(1899671,\"1313721849634300954\")\n".to_string(),
            manifests: Vec::new(),
            depot_keys: HashMap::new(),
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        install_lua_to_steam(
            &root,
            &dir.path().join("staging"),
            "12210",
            &bundle,
            &progress,
        )
        .unwrap();

        let installed_lua = fs::read_to_string(root.join("config/stplug-in/271590.lua")).unwrap();
        assert_eq!(installed_lua, installed);
        let installed_new_lua =
            fs::read_to_string(root.join("config/stplug-in/12210.lua")).unwrap();
        assert!(
            installed_new_lua.contains("-- setManifestid(1899671,\"1313721849634300954\")"),
            "{installed_new_lua}"
        );
        assert!(
            !installed_new_lua
                .lines()
                .any(|line| line.trim_start().starts_with("setManifestid(1899671")),
            "conflicting pin must be inactive: {installed_new_lua}"
        );
    }

    #[test]
    fn install_fails_when_staging_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("steam");
        fs::create_dir_all(&root).unwrap();
        let staging = dir.path().join("staging-blocker");
        fs::write(&staging, b"not a directory").unwrap();

        let bundle = bundle(valid_manifest_bytes());
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let err = install_lua_to_steam(&root, &staging, "400", &bundle, &progress)
            .expect_err("staging failure must not report a successful install");
        assert!(
            matches!(err, InstallError::Io { .. }),
            "expected Io error, got {err:?}"
        );
    }
}
