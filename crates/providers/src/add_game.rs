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

//! Add-game orchestration: fetch a provider bundle for `source`,
//! decrypt-validate its manifests, install it into the Steam tree,
//! and apply the new-game auto-update default.
//!
//! Mirrors the Windows path in `sff/gui/bridges/download_bridge.py`
//! (`_bridge_run_windows_fastest` steps 1–6) over the in-memory
//! bundle: `download_lua_direct`/`_download_from_endpoint` +
//! `get_hubcap`/`get_ryuu`/`get_depotbox`/`get_freelua`
//! (`sff/lua/endpoints.py`, `sff/lua/choices.py`) for the fetch,
//! `install_lua_to_steam` for the install, and
//! `apply_new_game_update_default` (`sff/game/auto_update_defaults.py`)
//! for the pin default. Step order matches the bridges: the
//! previously-registered snapshot is taken after the fetch, before
//! install overwrites the on-disk Lua.
//!
//! Deliberate deviations / omissions (each flagged):
//! - Dead-key flag writes stay out of this fn (brief): a
//!   [`ProviderError::KeyRejected`] propagates and the caller reloads
//!   settings and decides on re-prompt, mirroring `simple.js`
//!   `onProviderTask`.
//! - Dest-cached Lua reuse omitted: Python's `get_freelua` reuses a
//!   usable `dest/{app_id}.lua` (and repairs missing pinned manifests
//!   in place) before fetching. This fn's signature has no dest /
//!   `saved_lua` path — the ctx carries only the Steam path and
//!   settings, and the clients are in-memory — so every add fetches
//!   fresh. (Hubcap/Ryuu/DepotBox never reused dest in Python either;
//!   only the free cascade did, on retries.)
//! - `_update_fallback_depotkeys` write-back omitted: Python feeds
//!   keys learned from each downloaded Lua into the fallback depotkey
//!   DB (`update_cache_from_lua_bytes` → atomic cache save). That
//!   needs a mutable `Metadata` plus a data-dir seam this signature
//!   lacks (`&Metadata` only). Learned keys still register in
//!   `config.vdf` via install; the fallback DB is refreshed by the
//!   6 h provider-DB auto-refresh in `datasets` instead.
//! - Every manifest passes the keyless identity gate
//!   (`manifest::inspect_manifest`, mirroring `zip.py`'s
//!   `inspect_manifest`/`validate_manifest` check at unzip:
//!   filename numerically equal to the embedded non-zero identity);
//!   decrypt-validation additionally runs only for entries whose
//!   depot has a bundle key, since decryption needs the key.
//! - Ryuu/DepotBox bare-Lua bundles get missing-pin seeding here
//!   (Python `_seed_missing_manifests`), best-effort; Hubcap bundles
//!   carry their manifests and the free cascade seeds inside its
//!   fetch, so neither is re-seeded.
//! - The remaining Windows-fastest steps (saved-lua backup copy, ACF
//!   write, library registration, download tracking) and the
//!   depotless-DLC enricher are outside this fn; later tasks own them.

use crate::datasets::Metadata;
use crate::depotbox::{DEPOTBOX_BASE_URL, DepotBoxClient};
use crate::freelua::{FreeluaEndpoints, fetch_bundle_free_at, parse_setmanifestid_pins, seed_pins};
use crate::hubcap::{HUBCAP_BASE_URL, HubcapClient};
use crate::install::{InstallStep, install_lua_to_steam};
use crate::manifest::{decrypt_manifest, inspect_manifest};
use crate::ryuu::{RYUU_BASE_URL, RyuuClient};
use crate::{LuaBundle, ProviderError, ProviderKind, is_digit_str};
use neomidra_core::settings::{Settings, keys};
use neomidra_core::update_pins;
use std::path::{Path, PathBuf};

/// Inputs `add_game` cannot source from its arguments: the Steam
/// tree to install into, the settings holding provider keys and
/// the auto-enable flag, and the preserver staging dir
/// (`<data_dir>/manifests`) each installed manifest is staged
/// into under its canonical identity name.
pub struct AddGameCtx<'a> {
    pub steam_path: &'a Path,
    pub settings: &'a Settings,
    pub staging_dir: &'a Path,
}

/// Fetch the bundle for `source`, validate it, install it into the
/// Steam tree, and apply the new-game auto-update default.
/// [`ProviderError::SourceEmpty`]/[`ProviderError::KeyRejected`]
/// from the fetch propagate unchanged; every install failure maps
/// to [`ProviderError::Transport`] carrying the `InstallError`
/// Display. Validation failures abort before anything is written.
pub async fn add_game(
    ctx: &AddGameCtx<'_>,
    http: &reqwest::Client,
    metadata: &Metadata,
    app_id: &str,
    source: ProviderKind,
    progress: &(dyn Fn(InstallStep) + Sync),
) -> Result<(), ProviderError> {
    add_game_at(
        ctx,
        http,
        metadata,
        app_id,
        source,
        progress,
        HUBCAP_BASE_URL,
        RYUU_BASE_URL,
        DEPOTBOX_BASE_URL,
        &FreeluaEndpoints::default(),
    )
    .await
}

/// [`add_game`] against explicit provider bases / freelua endpoints
/// (the `*_at` test seam the client tests use, so wiremock servers
/// can stand in for the real endpoints).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn add_game_at(
    ctx: &AddGameCtx<'_>,
    http: &reqwest::Client,
    metadata: &Metadata,
    app_id: &str,
    source: ProviderKind,
    progress: &(dyn Fn(InstallStep) + Sync),
    hubcap_base: &str,
    ryuu_base: &str,
    depotbox_base: &str,
    freelua_endpoints: &FreeluaEndpoints,
) -> Result<(), ProviderError> {
    let app_id = app_id.trim();
    tracing::debug!(
        "add_game: fetching {source:?} bundle for app {app_id} (steam under {})",
        ctx.steam_path.display()
    );

    // Fetch. Keyed sources resolve their key from settings first:
    // a missing/blank key is KeyRejected before any HTTP (the
    // clients re-check, but their pre-flight is itself HTTP).
    let mut bundle = match source {
        ProviderKind::Free => {
            fetch_bundle_free_at(http, metadata, app_id, freelua_endpoints).await?
        }
        ProviderKind::Hubcap => {
            let Some(key) = configured_key(ctx.settings.get_secret(keys::MORRENUS_KEY)) else {
                tracing::debug!("add_game: no Hubcap key configured for app {app_id}");
                return Err(ProviderError::KeyRejected);
            };
            HubcapClient { http }
                .fetch_bundle_at(hubcap_base, &key, app_id)
                .await?
        }
        ProviderKind::Ryuu => {
            let Some(key) = configured_key(ctx.settings.ryuu_key()) else {
                tracing::debug!("add_game: no Ryuu key configured for app {app_id}");
                return Err(ProviderError::KeyRejected);
            };
            RyuuClient { http }
                .fetch_bundle_at(ryuu_base, &key, app_id)
                .await?
        }
        ProviderKind::DepotBox => {
            let Some(key) = configured_key(ctx.settings.get_secret(keys::DEPOTBOX_KEY)) else {
                tracing::debug!("add_game: no DepotBox key configured for app {app_id}");
                return Err(ProviderError::KeyRejected);
            };
            DepotBoxClient { http }
                .fetch_bundle_at(depotbox_base, &key, app_id)
                .await?
        }
    };
    tracing::debug!(
        "add_game: fetched {source:?} bundle for app {app_id} ({} manifest(s), {} depot key(s))",
        bundle.manifests.len(),
        bundle.depot_keys.len()
    );

    // Python `_seed_missing_manifests` (Ryuu save / DepotBox): seed
    // pinned manifests a bare-Lua bundle lacks, best-effort.
    if matches!(source, ProviderKind::Ryuu | ProviderKind::DepotBox) {
        seed_missing_manifests(http, freelua_endpoints, ctx.steam_path, app_id, &mut bundle).await;
    }

    // Identity-gate every manifest (keyed ones also decrypt-validate).
    validate_manifests(&bundle).map_err(|err| {
        tracing::debug!("add_game: bundle validation failed for app {app_id}: {err}");
        err
    })?;

    // Snapshot the previously-registered state before install
    // overwrites the on-disk Lua (the bridges' ordering).
    let was_registered = steam_game_has_pins(ctx.steam_path, app_id);

    install_lua_to_steam(ctx.steam_path, ctx.staging_dir, app_id, &bundle, progress).map_err(
        |err| {
            tracing::debug!("add_game: install failed for app {app_id}: {err}");
            ProviderError::Transport(err.to_string())
        },
    )?;

    // Fold Python's auto_enable_new_games_enabled() gate (Windows
    // only — always true in this Windows-only port — and absent
    // setting ⇒ false) plus the not-previously-registered check
    // into the `enabled` argument, as core::update_pins expects.
    let enabled = cfg!(windows)
        && ctx
            .settings
            .get_bool(keys::AUTO_ENABLE_UPDATES_NEW_GAMES, false)
        && !was_registered;
    let outcome = update_pins::apply_new_game_update_default(ctx.steam_path, app_id, enabled);
    if outcome.ok && outcome.target_found {
        tracing::info!("Auto Update enabled for new game {app_id}.");
    } else if outcome.errors.is_empty() {
        tracing::debug!(
            "add_game: new-game update default not applied for app {app_id} (enabled={enabled}, was_registered={was_registered})"
        );
    }
    // The bridges swallow apply failures (debug log only, per
    // download_bridge.py's exception handler): the install above
    // already succeeded, so an outcome error must not fail the add.
    for err in &outcome.errors {
        tracing::debug!(
            "add_game: new-game update default for {app_id} failed at {}: {}",
            err.path.display(),
            err.message
        );
    }
    Ok(())
}

/// A configured key: absent or whitespace-only means missing
/// (mirrors `probe.rs::configured_key` / Python's stripped reads).
fn configured_key(key: Option<String>) -> Option<String> {
    key.map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
}

/// Seed bundle pins whose manifest is neither in the bundle nor
/// already in a depotcache dir (Python `_seed_missing_manifests`;
/// its depotcache check covers bundle manifests Python published
/// during fetch — here that is the bundle-name check, plus the
/// config mirror). Seeding failures are ignored, as in Python.
async fn seed_missing_manifests(
    http: &reqwest::Client,
    endpoints: &FreeluaEndpoints,
    steam_path: &Path,
    app_id: &str,
    bundle: &mut LuaBundle,
) {
    let missing: Vec<(String, String)> = parse_setmanifestid_pins(&bundle.lua)
        .into_iter()
        .filter(|(depot_id, gid)| {
            let name = format!("{depot_id}_{gid}.manifest");
            !bundle.manifests.iter().any(|m| m.name == name)
                && !steam_path.join("depotcache").join(&name).exists()
                && !steam_path.join("config/depotcache").join(&name).exists()
        })
        .collect();
    if missing.is_empty() {
        return;
    }
    tracing::debug!(
        "add_game: seeding {} missing pinned manifest(s) for app {app_id}",
        missing.len()
    );
    let seeded = seed_pins(http, endpoints, app_id, &missing).await;
    tracing::debug!(
        "add_game: seeded {} of {} missing manifest(s) for app {app_id}",
        seeded.len(),
        missing.len()
    );
    bundle.manifests.extend(seeded);
}

/// Validate every bundle manifest before install, mirroring the
/// `zip.py` identity gate (`inspect_manifest` +
/// filename == `f"{depot}_{gid}.manifest"`): the keyless
/// [`inspect_manifest`] must succeed (non-zero embedded identity)
/// and its identity must numerically equal the file name's depot /
/// gid for keyed and unkeyed entries alike. Keyed entries (depot
/// key present in the bundle, looked up by the canonical numeric
/// depot id so `"0441_…"` matches bundle key `"441"`) additionally
/// decrypt-validate via [`decrypt_manifest`] — Ok alone is not
/// enough there either (zero-valued metadata decrypts to identity
/// "0"/"0"), so the decrypted identity is compared too. Any
/// failure rejects the whole bundle as `Transport` before install
/// writes anything, mirroring Python's rejected-bundle (`None`)
/// outcome.
fn validate_manifests(bundle: &LuaBundle) -> Result<(), ProviderError> {
    for manifest in &bundle.manifests {
        let Some((depot_id, gid)) = parse_manifest_file_name(&manifest.name) else {
            return Err(ProviderError::Transport(format!(
                "manifest {:?} is not named {{depot}}_{{gid}}.manifest",
                manifest.name
            )));
        };
        let inspected = inspect_manifest(&manifest.bytes).map_err(|err| {
            ProviderError::Transport(format!(
                "manifest {:?} failed identity inspect: {err}",
                manifest.name
            ))
        })?;
        if inspected.depot_id != depot_id || inspected.manifest_gid != gid {
            return Err(ProviderError::Transport(format!(
                "manifest {:?} identity mismatch: embedded depot {} gid {}, \
                 expected depot {depot_id} gid {gid}",
                manifest.name, inspected.depot_id, inspected.manifest_gid
            )));
        }
        let Some(key) = bundle.depot_keys.get(depot_id.as_str()) else {
            continue;
        };
        let decrypted = decrypt_manifest(&manifest.bytes, key).map_err(|err| {
            ProviderError::Transport(format!(
                "manifest {:?} failed decrypt validation: {err}",
                manifest.name
            ))
        })?;
        if decrypted.depot_id == "0"
            || decrypted.manifest_gid == "0"
            || decrypted.depot_id != depot_id
            || decrypted.manifest_gid != gid
        {
            return Err(ProviderError::Transport(format!(
                "manifest {:?} decrypt identity mismatch: depot {} gid {}, \
                 expected depot {depot_id} gid {gid}",
                manifest.name, decrypted.depot_id, decrypted.manifest_gid
            )));
        }
    }
    Ok(())
}

/// `{depot}_{gid}.manifest` file name → canonical `(depot, gid)`
/// decimal strings (leading zeros normalized away, so the depot
/// part matches bundle depot-key ids numerically).
fn parse_manifest_file_name(name: &str) -> Option<(String, String)> {
    let stem = name
        .to_ascii_lowercase()
        .strip_suffix(".manifest")?
        .to_string();
    let (depot_id, gid) = stem.split_once('_')?;
    if is_digit_str(depot_id) && is_digit_str(gid) {
        Some((
            depot_id.parse::<u64>().ok()?.to_string(),
            gid.parse::<u64>().ok()?.to_string(),
        ))
    } else {
        None
    }
}

// ── Previously-registered check ───────────────────────────────────
// Mirror of `steam_game_has_pins` in `sff/game/auto_update_defaults.py`
// against the existing Lua on disk: appid-named files first
// (`{app}.lua`, `*/{app}.lua`), and only when none exist does the
// discover_games sweep (any game Lua naming this app id with pins)
// run. Any read failure reads as "not registered", as in Python's
// except→False.

/// Lua filenames Python never counts as a game lua
/// (`_SKIP_NAMES` in `sff/lua/update_pins.py`).
const SKIP_NAMES: [&str; 2] = ["00_letupdate_override.lua", "letupdate_override.lua"];

fn looks_like_game_lua(path: &Path) -> bool {
    let is_lua = path
        .extension()
        .map(|ext| ext.to_string_lossy().eq_ignore_ascii_case("lua"))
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

fn skip_ws(line: &str, start: usize) -> usize {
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

/// True for active or commented `setManifestid(` pin lines
/// (Python `_ACTIVE_PIN_RE` / `_COMMENTED_PIN_RE`, case-insensitive).
fn is_pin_line(line: &str) -> bool {
    let mut i = skip_ws(line, 0);
    if line[i..].starts_with("--") {
        i = skip_ws(line, i + 2);
    }
    let rest = &line[i..];
    if !rest
        .get(.."setmanifestid".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("setManifestid"))
    {
        return false;
    }
    let after = skip_ws(rest, "setManifestid".len());
    rest[after..].starts_with('(')
}

fn text_has_pin(text: &str) -> bool {
    text.lines().any(is_pin_line)
}

/// Lossy Lua decode with a leading BOM stripped (Python's
/// `_read_text` tries utf-8-sig first; a U+FEFF would otherwise
/// hide a first-line pin/`addappid` from the scans below).
fn decode_lua_lossy(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    match text.strip_prefix('\u{FEFF}') {
        Some(stripped) => stripped.to_string(),
        None => text.into_owned(),
    }
}

fn lua_has_pins(path: &Path) -> bool {
    // Pin lines are ASCII, so a lossy decode suffices here (Python's
    // `_read_text` utf-8-sig/cp1252 chain cannot hide them either).
    match std::fs::read(path) {
        Ok(bytes) => text_has_pin(&decode_lua_lossy(&bytes)),
        Err(err) => {
            tracing::debug!(
                "add_game: could not read {} for pin check: {err}",
                path.display()
            );
            false
        }
    }
}

/// The first `addappid\s*\(\s*(\d+)` id in `text` (case-insensitive,
/// whitespace may span lines), mirroring `_ADDAPPID_RE`.
fn first_addappid(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("addappid") {
        let at = pos + rel;
        let mut i = at + "addappid".len();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            pos = i.max(at + 1);
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if start < i {
            return Some(text[start..i].to_string());
        }
        pos = i.max(at + 1);
    }
    None
}

/// A Lua file's app id: its numeric stem (trimmed), else the first
/// `addappid(<id>)` in its text (Python's `_appid_from_lua`).
fn app_id_from_lua(path: &Path, text: &str) -> String {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = stem.trim();
    if is_digit_str(stem) {
        return stem.to_string();
    }
    first_addappid(text).unwrap_or_default()
}

/// Top-level `*.lua`, then one level of `*/*.lua`, under `root`.
fn lua_candidates(root: &Path) -> Vec<PathBuf> {
    let is_lua_file = |p: &Path| {
        p.is_file()
            && p.extension()
                .map(|ext| ext.to_string_lossy().eq_ignore_ascii_case("lua"))
                .unwrap_or(false)
    };
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::debug!(
                "add_game: could not list {} for pin check: {err}",
                root.display()
            );
            return Vec::new();
        }
    };
    let entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    let mut out: Vec<PathBuf> = entries.iter().filter(|p| is_lua_file(p)).cloned().collect();
    for dir in entries.iter().filter(|p| p.is_dir()) {
        match std::fs::read_dir(dir) {
            Ok(sub) => {
                out.extend(sub.flatten().map(|e| e.path()).filter(|p| is_lua_file(p)));
            }
            Err(err) => {
                tracing::debug!(
                    "add_game: could not list {} for pin check: {err}",
                    dir.display()
                );
            }
        }
    }
    out
}

fn steam_game_has_pins(steam_path: &Path, app_id: &str) -> bool {
    let target = app_id.trim();
    if !is_digit_str(target) {
        return false;
    }
    let root = steam_path.join("config").join("stplug-in");
    if !root.is_dir() {
        tracing::debug!(
            "add_game: no stplug-in dir at {}; app {target} reads as not previously registered",
            root.display()
        );
        return false;
    }
    let wanted = format!("{target}.lua");
    let named: Vec<PathBuf> = lua_candidates(&root)
        .into_iter()
        .filter(|p| {
            looks_like_game_lua(p)
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&wanted))
        })
        .collect();
    if !named.is_empty() {
        return named.iter().any(|p| lua_has_pins(p));
    }
    // No appid-named file: a title-named import pays the sweep.
    lua_candidates(&root).iter().any(|path| {
        if !looks_like_game_lua(path) {
            return false;
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::debug!(
                    "add_game: could not read {} for pin sweep: {err}",
                    path.display()
                );
                return false;
            }
        };
        let text = decode_lua_lossy(&bytes);
        app_id_from_lua(path, &text) == target && text_has_pin(&text)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::freelua::FreeluaEndpoints;
    use crate::install::InstallStep;
    use crate::{ProviderError, ProviderKind};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use neomidra_core::settings::{Settings, keys};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, Once};
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const HUBCAP_KEY: &str = "smm_addgame_key";
    const DEPOTBOX_KEY: &str = "depotbox_addgame_key_1234567890";
    const APP_ID: &str = "440";
    const DEPOT_KEY_HEX: &str = "abababababababababababababababababababababababababababababababab";
    const GID: u64 = 123_456_789;
    const LUA: &str = "addappid(440)\n\
        addappid(441,0,\"abababababababababababababababababababababababababababababababab\")\n\
        setManifestid(441,\"123456789\")\n";
    const STATS_OK: &str = r#"{"daily_usage":1,"daily_limit":100,"can_make_requests":true}"#;

    static MOCK_KEYRING: Once = Once::new();

    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
            #[cfg(windows)]
            {
                let entry =
                    keyring::Entry::new_with_target("sff_tool", "sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode([7u8; 32])).unwrap();
            }
            #[cfg(not(windows))]
            {
                let entry = keyring::Entry::new("sff_tool", "master_key").unwrap();
                entry.set_password(&STANDARD.encode([7u8; 32])).unwrap();
            }
        });
    }

    fn test_settings(dir: &Path) -> Settings {
        force_mock_keyring();
        std::fs::write(dir.join(".sff_encryption_key"), STANDARD.encode([7u8; 32])).unwrap();
        Settings::load(dir)
    }

    fn progress_recorder(steps: &Mutex<Vec<InstallStep>>) -> impl Fn(InstallStep) + Sync + '_ {
        move |step| steps.lock().unwrap().push(step)
    }

    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value > 0 {
                out.push(byte | 0x80);
            } else {
                out.push(byte);
                break;
            }
        }
        out
    }

    fn section(magic: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    /// Minimal plaintext manifest (filenames_encrypted absent/false):
    /// empty payload, metadata carrying `depot_id`/`gid_manifest`,
    /// empty signature, bare end magic — the section shape
    /// `manifest::decrypt_manifest` parses.
    fn build_manifest(depot: u32, gid: u64) -> Vec<u8> {
        let mut metadata = vec![0x08u8];
        metadata.extend(varint(u64::from(depot)));
        metadata.push(0x10);
        metadata.extend(varint(gid));
        metadata.push(0x28);
        metadata.extend(varint(4096));
        let mut out = section(0x71F6_17D0, &[]);
        out.extend(section(0x1F48_12BE, &metadata));
        out.extend(section(0x1B81_B817, &[]));
        out.extend_from_slice(&0x32C4_15AB_u32.to_le_bytes());
        out
    }

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default();
            for (name, data) in entries {
                writer.start_file(*name, options).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        buf
    }

    fn hubcap_bases(server: &MockServer) -> String {
        format!("{}/api/v1", server.uri())
    }

    /// Wiremock endpoints for the internal seam: providers point at the
    /// mock server, freelua seeding mirrors too.
    fn test_bases(server: &MockServer) -> (String, String, String, FreeluaEndpoints) {
        let base = server.uri();
        (
            hubcap_bases(server),
            base.clone(),
            base.clone(),
            FreeluaEndpoints {
                steamcmd_template: format!("{base}/v1/info/{{app_id}}"),
                trionine_keys_url: format!("{base}/depotkeys.json"),
                revobd_template: format!("{base}/{{app_id}}.zip"),
                mh_lua_templates: vec![format!("{base}/mh/{{app_id}}/{{app_id}}.lua")],
                seed_mirror_templates: vec![
                    format!("{base}/s0/{{depot_id}}_{{gid}}.manifest"),
                    format!("{base}/s1/{{depot_id}}_{{gid}}.manifest"),
                ],
            },
        )
    }

    async fn mount_hubcap_ok(server: &MockServer, zip: Vec<u8>) {
        Mock::given(method("GET"))
            .and(path("/api/v1/user/stats"))
            .and(header("authorization", format!("Bearer {HUBCAP_KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(STATS_OK))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/manifest/440"))
            .and(header("authorization", format!("Bearer {HUBCAP_KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .expect(1)
            .mount(server)
            .await;
    }

    fn steam_root(dir: &Path) -> PathBuf {
        let root = dir.join("steam");
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn read_lua(root: &Path) -> String {
        std::fs::read_to_string(root.join("config/stplug-in/440.lua")).unwrap()
    }

    #[tokio::test]
    async fn add_game_hubcap_happy_path() {
        // Brief test 1: mocked Hubcap bundle installs lua+manifests and
        // registers the depot key; the new-game update default applies
        // when auto_enable_updates_new_games=true and is skipped when
        // false (absent ⇒ false, per auto_enable_new_games_enabled()).
        assert_eq!(DEPOT_KEY_HEX.len(), 64);
        for auto_enable in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let root = steam_root(dir.path());
            let mut settings = test_settings(dir.path());
            settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
            settings.set_bool(keys::AUTO_ENABLE_UPDATES_NEW_GAMES, auto_enable);
            let metadata = crate::datasets::Metadata::default();

            let server = MockServer::start().await;
            let manifest = build_manifest(441, GID);
            let zip = zip_bytes(&[
                ("440.lua", LUA.as_bytes()),
                ("441_123456789.manifest", &manifest),
            ]);
            mount_hubcap_ok(&server, zip).await;

            let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
            let ctx = AddGameCtx {
                steam_path: &root,
                staging_dir: &dir.path().join("manifests"),
                settings: &settings,
            };
            let steps = Mutex::new(Vec::new());
            let progress = progress_recorder(&steps);
            let http = reqwest::Client::new();
            add_game_at(
                &ctx,
                &http,
                &metadata,
                APP_ID,
                ProviderKind::Hubcap,
                &progress,
                &hubcap_base,
                &ryuu_base,
                &depotbox_base,
                &endpoints,
            )
            .await
            .expect("hubcap add-game installs");

            // Manifests on disk byte-equal; key in config.vdf. (The
            // Lua assertion lives in the auto_enable branches below:
            // the applied default rewrites the pin line in place.)
            for cache in ["depotcache", "config/depotcache"] {
                assert_eq!(
                    std::fs::read(root.join(cache).join("441_123456789.manifest")).unwrap(),
                    manifest,
                    "{cache} copy"
                );
            }
            let config_vdf = std::fs::read_to_string(root.join("config/config.vdf")).unwrap();
            assert!(
                config_vdf.contains(DEPOT_KEY_HEX),
                "depot key registered in config.vdf: {config_vdf}"
            );
            assert_eq!(
                *steps.lock().unwrap(),
                vec![
                    InstallStep::Lua,
                    InstallStep::Manifests,
                    InstallStep::Registering
                ]
            );

            let override_path = root.join("config/stplug-in/00_LetUpdate_override.lua");
            if auto_enable {
                // Pin commented out by the new-game default; depot in
                // the global override's auto-update list.
                assert_eq!(
                    read_lua(&root),
                    LUA.replace(
                        "setManifestid(441,\"123456789\")",
                        "-- setManifestid(441,\"123456789\")"
                    )
                );
                let override_body = std::fs::read_to_string(&override_path).unwrap();
                assert!(override_body.contains("[441] = true,"), "{override_body}");
            } else {
                assert_eq!(read_lua(&root), LUA);
                assert!(!override_path.exists());
            }
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn add_game_missing_key_is_key_rejected() {
        // Brief test 2: no morrenus_key in settings ⇒ KeyRejected
        // before any HTTP (zero requests reach the mock server).
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        let settings = test_settings(dir.path());
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        let err = add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .err()
        .expect("missing key must fail");
        assert!(
            matches!(err, ProviderError::KeyRejected),
            "expected KeyRejected, got {err:?}"
        );
        assert!(!root.join("config").exists());
        assert!(steps.lock().unwrap().is_empty());
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_empty_source_is_source_empty() {
        // Brief test 3: Hubcap HTML page-not-found body ⇒ SourceEmpty
        // propagates; nothing installed.
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/user/stats"))
            .respond_with(ResponseTemplate::new(200).set_body_string(STATS_OK))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v1/manifest/440"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<html><body>Page Not Found</body></html>"),
            )
            .expect(1)
            .mount(&server)
            .await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        let err = add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .err()
        .expect("catalog miss must fail");
        assert!(
            matches!(err, ProviderError::SourceEmpty),
            "expected SourceEmpty, got {err:?}"
        );
        assert!(!root.join("config").exists());
        assert!(steps.lock().unwrap().is_empty());
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_previously_registered_keeps_pins() {
        // Context binding: enabled folds in !was_registered, where
        // was_registered mirrors steam_game_has_pins() against the lua
        // already on disk BEFORE install overwrites it. A game that
        // already had pinned lua keeps its pins active even with the
        // setting on.
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        std::fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        std::fs::write(
            root.join("config/stplug-in/440.lua"),
            "addappid(440)\nsetManifestid(441,\"999\")\n",
        )
        .unwrap();
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
        settings.set_bool(keys::AUTO_ENABLE_UPDATES_NEW_GAMES, true);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        let manifest = build_manifest(441, GID);
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("441_123456789.manifest", &manifest),
        ]);
        mount_hubcap_ok(&server, zip).await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .expect("reinstall installs");

        assert_eq!(
            read_lua(&root),
            LUA,
            "pins stay active for a registered game"
        );
        assert!(
            !root
                .join("config/stplug-in/00_LetUpdate_override.lua")
                .exists()
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_manifest_identity_mismatch_is_transport() {
        // Keyed manifests are decrypt-validated and their embedded
        // identity must match the {depot}_{gid} filename (Python
        // zip.py inspect/validate gate; zero-valued metadata reads as
        // identity "0"/"0" and must not pass on Ok alone).
        for (file_name, embedded_depot, embedded_gid) in [
            ("441_999.manifest", 441u32, GID),
            ("441_123456789.manifest", 0u32, 0u64),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = steam_root(dir.path());
            let mut settings = test_settings(dir.path());
            settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
            let metadata = crate::datasets::Metadata::default();

            let server = MockServer::start().await;
            let manifest = build_manifest(embedded_depot, embedded_gid);
            let zip = zip_bytes(&[("440.lua", LUA.as_bytes()), (file_name, &manifest)]);
            mount_hubcap_ok(&server, zip).await;

            let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
            let ctx = AddGameCtx {
                steam_path: &root,
                staging_dir: &dir.path().join("manifests"),
                settings: &settings,
            };
            let steps = Mutex::new(Vec::new());
            let progress = progress_recorder(&steps);
            let http = reqwest::Client::new();
            let err = add_game_at(
                &ctx,
                &http,
                &metadata,
                APP_ID,
                ProviderKind::Hubcap,
                &progress,
                &hubcap_base,
                &ryuu_base,
                &depotbox_base,
                &endpoints,
            )
            .await
            .err()
            .expect("identity mismatch must abort before install");
            assert!(
                matches!(err, ProviderError::Transport(_)),
                "expected Transport, got {err:?} ({file_name})"
            );
            assert!(
                !root.join("config").exists(),
                "nothing written ({file_name})"
            );
            assert!(steps.lock().unwrap().is_empty());
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn add_game_bad_manifest_is_transport_before_install() {
        // An HTML "manifest" fails the keyless identity inspect
        // (bad section magic) and rejects as Transport before any
        // write — the zip.py bundle gate. (InstallError→Transport
        // mapping in the install call below remains for post-gate
        // failures such as IO/config errors.)
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("999_111.manifest", b"<html>404</html>"),
        ]);
        mount_hubcap_ok(&server, zip).await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        let err = add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .err()
        .expect("bad manifest must surface");
        assert!(
            matches!(&err, ProviderError::Transport(m) if m.contains("999_111.manifest")),
            "expected Transport naming the bad manifest, got {err:?}"
        );
        assert!(!root.join("config").exists(), "validation precedes writes");
        assert!(steps.lock().unwrap().is_empty());
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_preexisting_pinless_lua_applies_default() {
        // Distinguishing case for the snapshot: a pre-existing
        // pinless {app}.lua (named candidate, no pins) reads as NOT
        // previously registered, so with the setting on the default
        // DOES apply after install — snapshot-before-install is what
        // separates this from the pinned-preexisting case.
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        std::fs::create_dir_all(root.join("config/stplug-in")).unwrap();
        std::fs::write(root.join("config/stplug-in/440.lua"), "addappid(440)\n").unwrap();
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
        settings.set_bool(keys::AUTO_ENABLE_UPDATES_NEW_GAMES, true);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        let manifest = build_manifest(441, GID);
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("441_123456789.manifest", &manifest),
        ]);
        mount_hubcap_ok(&server, zip).await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .expect("pinless preexisting lua still installs");

        assert_eq!(
            read_lua(&root),
            LUA.replace(
                "setManifestid(441,\"123456789\")",
                "-- setManifestid(441,\"123456789\")"
            ),
            "new game's pin is commented out"
        );
        let override_body =
            std::fs::read_to_string(root.join("config/stplug-in/00_LetUpdate_override.lua"))
                .unwrap();
        assert!(override_body.contains("[441] = true,"), "{override_body}");
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_unkeyed_identity_gate_is_transport() {
        // Keyless gate applies to unkeyed depots too (zip.py):
        // mismatched embedded identity and zero identity both
        // reject as Transport before any write. Depot 999 has no
        // bundle key (LUA keys only 441).
        for (file_name, embedded_depot, embedded_gid) in [
            ("999_222.manifest", 999u32, 333u64),
            ("999_111.manifest", 0u32, 0u64),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = steam_root(dir.path());
            let mut settings = test_settings(dir.path());
            settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
            let metadata = crate::datasets::Metadata::default();

            let server = MockServer::start().await;
            let manifest = build_manifest(embedded_depot, embedded_gid);
            let zip = zip_bytes(&[("440.lua", LUA.as_bytes()), (file_name, &manifest)]);
            mount_hubcap_ok(&server, zip).await;

            let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
            let ctx = AddGameCtx {
                steam_path: &root,
                staging_dir: &dir.path().join("manifests"),
                settings: &settings,
            };
            let steps = Mutex::new(Vec::new());
            let progress = progress_recorder(&steps);
            let http = reqwest::Client::new();
            let err = add_game_at(
                &ctx,
                &http,
                &metadata,
                APP_ID,
                ProviderKind::Hubcap,
                &progress,
                &hubcap_base,
                &ryuu_base,
                &depotbox_base,
                &endpoints,
            )
            .await
            .err()
            .expect("unkeyed identity failure must abort before install");
            assert!(
                matches!(err, ProviderError::Transport(_)),
                "expected Transport, got {err:?} ({file_name})"
            );
            assert!(
                !root.join("config").exists(),
                "nothing written ({file_name})"
            );
            assert!(steps.lock().unwrap().is_empty());
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn add_game_leading_zero_manifest_name_validates_keyed() {
        // Filename depot/gid compare numerically: "0441_0123….manifest"
        // matches embedded 441/GID and the bundle key for "441"
        // (canonical numeric lookup), so the keyed manifest validates
        // and installs under its literal file name.
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        let manifest = build_manifest(441, GID);
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("0441_0123456789.manifest", &manifest),
        ]);
        mount_hubcap_ok(&server, zip).await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .expect("leading-zero filename validates via normalized ids");

        assert_eq!(
            std::fs::read(root.join("depotcache/0441_0123456789.manifest")).unwrap(),
            manifest
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_depotbox_seeds_missing_pins() {
        // Python _seed_missing_manifests: DepotBox returns a bare lua,
        // so pinned manifests missing from the bundle are seeded from
        // the free mirrors (best-effort) before install.
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::DEPOTBOX_KEY, DEPOTBOX_KEY);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        let lua = format!(
            "-- DepotBox lua\naddappid(440)\naddappid(441,0,\"{DEPOT_KEY_HEX}\")\nsetManifestid(441,\"111\")\n"
        );
        Mock::given(method("GET"))
            .and(path("/api/direct-lua"))
            .and(query_param("appid", "440"))
            .and(header("x-api-key", DEPOTBOX_KEY))
            .respond_with(ResponseTemplate::new(200).set_body_string(lua.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let seeded = build_manifest(441, 111);
        Mock::given(method("GET"))
            .and(path("/s0/441_111.manifest"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(seeded.clone()))
            .expect(1)
            .mount(&server)
            .await;

        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            staging_dir: &dir.path().join("manifests"),
            settings: &settings,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::DepotBox,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .expect("depotbox add-game installs with seeded pin");

        // The DepotBox client trims the response body before bundling.
        assert_eq!(read_lua(&root), lua.trim());
        assert_eq!(
            std::fs::read(root.join("depotcache/441_111.manifest")).unwrap(),
            seeded
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn add_game_stages_manifest_preserver_restores() {
        // Composition seam: add_game stages each manifest under its
        // canonical identity name, so the preserver watcher can
        // restore a depotcache copy Steam wipes (uninstall) from
        // staging, byte-identical.
        let dir = tempfile::tempdir().unwrap();
        let root = steam_root(dir.path());
        let mut settings = test_settings(dir.path());
        settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
        let metadata = crate::datasets::Metadata::default();

        let server = MockServer::start().await;
        let manifest = build_manifest(441, GID);
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("441_123456789.manifest", &manifest),
        ]);
        mount_hubcap_ok(&server, zip).await;

        let staging = dir.path().join("manifests");
        let (hubcap_base, ryuu_base, depotbox_base, endpoints) = test_bases(&server);
        let ctx = AddGameCtx {
            steam_path: &root,
            settings: &settings,
            staging_dir: &staging,
        };
        let steps = Mutex::new(Vec::new());
        let progress = progress_recorder(&steps);
        let http = reqwest::Client::new();
        add_game_at(
            &ctx,
            &http,
            &metadata,
            APP_ID,
            ProviderKind::Hubcap,
            &progress,
            &hubcap_base,
            &ryuu_base,
            &depotbox_base,
            &endpoints,
        )
        .await
        .expect("hubcap add-game installs");

        let staged_path = staging.join("441_123456789.manifest");
        assert_eq!(
            std::fs::read(&staged_path).unwrap(),
            manifest,
            "staged canonical copy exists byte-equal"
        );

        let handle = neomidra_core::preserver::start(vec![root.clone()], staging.clone(), true)
            .expect("preserver starts for the restore check");
        // Give the OS watch a moment to arm before deleting.
        std::thread::sleep(std::time::Duration::from_millis(300));
        let depotcache_path = root.join("depotcache/441_123456789.manifest");
        std::fs::remove_file(&depotcache_path).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let restored = loop {
            if std::fs::read(&depotcache_path).is_ok_and(|bytes| bytes == manifest) {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        assert!(
            restored,
            "preserver restored the deleted depotcache manifest from staging"
        );
        drop(handle);
        server.verify().await;
    }
}
