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

//! Free-provider cascade: keyless Lua bundle fetch, port of
//! `get_freelua` in `sff/lua/endpoints.py` (plus `_steamcmd_appinfo`,
//! `_trionine_depotkeys` and `_seed_free_manifest` there).

use crate::datasets::{py_bool, py_str_or};
use crate::manifest::has_manifest_magic;
use crate::{
    LuaBundle, MAX_BUNDLE_BYTES, MAX_JSON_BYTES, MAX_SEED_BYTES, ManifestFile, ProviderError,
    bundle_from_lua_text, bundle_from_zip_bytes, is_digit_str, read_body_capped,
};
use std::collections::HashMap;
use std::time::Duration;

/// Steamcmd app-info endpoint (`_steamcmd_appinfo` in
/// `sff/lua/endpoints.py`).
const STEAMCMD_INFO_TEMPLATE: &str = "https://api.steamcmd.net/v1/info/{app_id}";
/// Trionine depot-key dump (`_TRIONINE_KEYS_URL`).
const TRIONINE_KEYS_URL: &str =
    "https://raw.githubusercontent.com/fylsdy/ManifestHub/main/depotkeys.json";
/// Revobd pre-built bundle (`get_freelua` step 3).
const REVOBD_TEMPLATE: &str = "https://api.luagen.revobd.club/{app_id}.zip";
/// ManifestHub branch Lua repos (`_MH_BRANCH_REPOS`, in order).
const MH_LUA_TEMPLATES: [&str; 2] = [
    "https://raw.githubusercontent.com/steamtoolsapp/ManifestHub/{app_id}/{app_id}.lua",
    "https://raw.githubusercontent.com/steamtools-games/ManifestHub3/{app_id}/{app_id}.lua",
];
/// Pinned-manifest seed mirrors (`_seed_free_manifest` in
/// `sff/lua/endpoints.py`, in order).
const SEED_MIRROR_TEMPLATES: [&str; 3] = [
    "https://raw.githubusercontent.com/qwe213312/k25FCdfEOoEJ42S6/main/{depot_id}_{gid}.manifest",
    "https://raw.githubusercontent.com/steamtoolsapp/ManifestHub/{app_id}/{depot_id}_{gid}.manifest",
    "https://raw.githubusercontent.com/steamtools-games/ManifestHub3/{app_id}/{depot_id}_{gid}.manifest",
];

/// The Lua cascade endpoints in Python selection order
/// (`get_freelua` in `sff/lua/endpoints.py`): the trionine-built Lua
/// (steamcmd info + depotkey dump) first, then the revobd zip, then
/// the ManifestHub / ManifestHub3 branch Luas (`_MH_BRANCH_REPOS`).
/// The luastools-first manifest cascade in
/// `sff/manifest/downloader.py::download_single_manifest` is the
/// download-time manifest path, not this Lua cascade; freelua's own
/// pinned-manifest seeding uses `SEED_MIRROR_TEMPLATES` above.
const FREE_CASCADE: [(&str, &str); 5] = [
    (
        "steamcmd appinfo (_steamcmd_appinfo)",
        STEAMCMD_INFO_TEMPLATE,
    ),
    (
        "trionine depotkey dump (_TRIONINE_KEYS_URL)",
        TRIONINE_KEYS_URL,
    ),
    ("revobd bundle (get_freelua step 3)", REVOBD_TEMPLATE),
    (
        "ManifestHub branch lua (_MH_BRANCH_REPOS[0])",
        MH_LUA_TEMPLATES[0],
    ),
    (
        "ManifestHub3 branch lua (_MH_BRANCH_REPOS[1])",
        MH_LUA_TEMPLATES[1],
    ),
];

/// `_get` timeouts in `get_freelua` (steamcmd is called with 8 s,
/// the dump with 10 s, revobd and the branch Luas with 8 s).
const STEAMCMD_TIMEOUT: Duration = Duration::from_secs(8);
const TRIONINE_TIMEOUT: Duration = Duration::from_secs(10);
const REVOBD_TIMEOUT: Duration = Duration::from_secs(8);
const MH_LUA_TIMEOUT: Duration = Duration::from_secs(8);
/// `_seed_free_manifest` uses `bounded_get(url, timeout=20)` with
/// the 64 MiB default cap (`sff/network/manifest_transport.py`).
const SEED_TIMEOUT: Duration = Duration::from_secs(20);

/// Endpoint templates for the cascade; production uses the consts
/// above, tests point them at a wiremock server.
pub(crate) struct FreeluaEndpoints {
    pub steamcmd_template: String,
    pub trionine_keys_url: String,
    pub revobd_template: String,
    pub mh_lua_templates: Vec<String>,
    pub seed_mirror_templates: Vec<String>,
}

impl Default for FreeluaEndpoints {
    fn default() -> Self {
        Self {
            steamcmd_template: FREE_CASCADE[0].1.to_string(),
            trionine_keys_url: FREE_CASCADE[1].1.to_string(),
            revobd_template: FREE_CASCADE[2].1.to_string(),
            mh_lua_templates: vec![FREE_CASCADE[3].1.to_string(), FREE_CASCADE[4].1.to_string()],
            seed_mirror_templates: SEED_MIRROR_TEMPLATES
                .iter()
                .map(|s| s.to_string())
                .collect(),
        }
    }
}

/// Fetch a Lua bundle from the credential-free providers, mirroring
/// `get_freelua` in `sff/lua/endpoints.py`.
pub async fn fetch_bundle_free(
    http: &reqwest::Client,
    app_id: &str,
) -> Result<LuaBundle, ProviderError> {
    fetch_bundle_free_at(http, app_id, &FreeluaEndpoints::default()).await
}

/// `fetch_bundle_free` against explicit endpoints (tests).
///
/// Selection order and failure handling mirror `get_freelua`:
/// sources are tried in [`FREE_CASCADE`] order and any single-source
/// failure (transport, status, body shape, unpack) falls through to
/// the next; only when every source misses does this return
/// [`ProviderError::SourceEmpty`] (Python's `NOT_FOUND`). An invalid
/// app id is a generic [`ProviderError::Transport`] failure with no
/// HTTP, as in the keyed clients. Python fetches all sources
/// concurrently and then picks by priority; here steps run
/// sequentially and later steps run only on miss — same selection
/// outcome (the sources are independent GETs), less wasted traffic.
pub(crate) async fn fetch_bundle_free_at(
    http: &reqwest::Client,
    app_id: &str,
    endpoints: &FreeluaEndpoints,
) -> Result<LuaBundle, ProviderError> {
    let app_id = app_id.trim();
    if !is_digit_str(app_id) {
        return Err(ProviderError::Transport(format!(
            "freelua: invalid app id {app_id:?}"
        )));
    }
    tracing::debug!("freelua: starting free-provider cascade for app {app_id}");

    // Step 1: trionine-built Lua from steamcmd info + the depotkey
    // dump (dump keys only; there is no fallback depot-key DB). The dump
    // is only fetched when steamcmd answered (Python fetches both
    // concurrently regardless; with no info there are no depots to
    // key, so the selection outcome is unchanged).
    if let Some(info) = fetch_steamcmd_info(http, &endpoints.steamcmd_template, app_id).await {
        let dump_keys = fetch_trionine_keys(http, &endpoints.trionine_keys_url).await;
        if let Some((lua, pins)) = build_trionine_lua(&info, &dump_keys, app_id) {
            let mut bundle = bundle_from_lua_text(lua);
            bundle.manifests = seed_pins(http, endpoints, app_id, &pins).await;
            return Ok(bundle);
        }
        tracing::debug!(
            "freelua: steamcmd/trionine step built no usable lua for {app_id}; trying next source"
        );
    }

    // Step 2: revobd pre-built zip (lua + real manifest files).
    if let Some(bundle) = fetch_revobd(http, &endpoints.revobd_template, app_id).await {
        return Ok(bundle);
    }
    tracing::debug!("freelua: revobd step missed for {app_id}; trying ManifestHub branch luas");

    // Steps 3-4: ManifestHub / ManifestHub3 branch Luas.
    for template in &endpoints.mh_lua_templates {
        let Some(text) = fetch_mh_lua_text(http, template, app_id).await else {
            continue;
        };
        let mut bundle = bundle_from_lua_text(text.clone());
        let pins = parse_setmanifestid_pins(&text);
        bundle.manifests = seed_pins(http, endpoints, app_id, &pins).await;
        return Ok(bundle);
    }

    tracing::debug!("freelua: no free provider has app {app_id}");
    Err(ProviderError::SourceEmpty)
}

fn expand(template: &str, replacements: &[(&str, &str)]) -> String {
    let mut url = template.to_string();
    for (placeholder, value) in replacements {
        url = url.replace(placeholder, value);
    }
    url
}

/// `_steamcmd_appinfo`: `None` on any failure (transport, non-200,
/// non-success status, missing app entry) — the caller falls through.
async fn fetch_steamcmd_info(
    http: &reqwest::Client,
    template: &str,
    app_id: &str,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let url = expand(template, &[("{app_id}", app_id)]);
    let response = match http.get(&url).timeout(STEAMCMD_TIMEOUT).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("freelua steamcmd info request failed for {app_id}: {err}");
            return None;
        }
    };
    if response.status().as_u16() != 200 {
        tracing::debug!(
            "freelua steamcmd info returned {} for {app_id}",
            response.status()
        );
        return None;
    }
    let body = match read_body_capped(response, MAX_JSON_BYTES).await {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!("freelua steamcmd info for {app_id} unreadable: {err}");
            return None;
        }
    };
    let data: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(data) => data,
        Err(err) => {
            tracing::debug!("freelua steamcmd info for {app_id} unparseable: {err}");
            return None;
        }
    };
    match data.get("status").and_then(|value| value.as_str()) {
        Some("success") => {}
        other => {
            tracing::debug!("freelua steamcmd info status {other:?} for {app_id}; falling through");
            return None;
        }
    }
    let Some(apps) = data.get("data").and_then(|value| value.as_object()) else {
        tracing::debug!("freelua steamcmd info for {app_id} carries no data object");
        return None;
    };
    match apps.get(app_id).and_then(|value| value.as_object()) {
        Some(info) => Some(info.clone()),
        None => {
            tracing::debug!("freelua steamcmd info has no entry for {app_id}");
            None
        }
    }
}

/// `_trionine_depotkeys` fetch half: HTTP 200 JSON object only;
/// entries keep string values that are non-empty (Python's
/// `{str(k): v ... if isinstance(v, str) and v}`). Python caches the
/// dump on disk for 24 h; this fn takes no cache path, so each call
/// fetches fresh with the same 10 s timeout.
async fn fetch_trionine_keys(http: &reqwest::Client, url: &str) -> HashMap<String, String> {
    let response = match http.get(url).timeout(TRIONINE_TIMEOUT).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("freelua trionine key fetch failed: {err}");
            return HashMap::new();
        }
    };
    if response.status().as_u16() != 200 {
        tracing::debug!("freelua trionine key dump returned {}", response.status());
        return HashMap::new();
    }
    let body = match read_body_capped(response, MAX_SEED_BYTES).await {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!("freelua trionine key dump unreadable: {err}");
            return HashMap::new();
        }
    };
    let data: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(data) => data,
        Err(err) => {
            tracing::debug!("freelua trionine key dump unparseable: {err}");
            return HashMap::new();
        }
    };
    let Some(object) = data.as_object() else {
        tracing::debug!("freelua trionine key dump is not a JSON object");
        return HashMap::new();
    };
    let mut keys = HashMap::new();
    for (id, value) in object {
        if let Some(key) = value.as_str() {
            if !key.is_empty() {
                keys.insert(id.clone(), key.to_string());
            }
        }
    }
    keys
}

/// `get_freelua` step 1 Lua assembly: keyless app line, one keyed
/// line per steamcmd depot that has a key in the Trionine dump, a
/// `setManifestid` pin when the depot's public gid is
/// a digit string, then keyless DLC stubs. `Some` only when at least
/// one keyed line was emitted (Python's `',0,"'` count gate).
fn build_trionine_lua(
    info: &serde_json::Map<String, serde_json::Value>,
    dump_keys: &HashMap<String, String>,
    app_id: &str,
) -> Option<(String, Vec<(String, String)>)> {
    use serde_json::Value;

    let empty = serde_json::Map::new();
    let depots_info: &serde_json::Map<String, Value> = match info
        .get("depots")
        .filter(|value| py_bool(value))
        .and_then(|value| value.as_object())
    {
        Some(object) => object,
        None => &empty,
    };
    // Python: `sorted(str(d) for d in depots_info if str(d).isdigit())`
    // — lexicographic string sort, matching exactly.
    let mut depots: Vec<String> = depots_info
        .keys()
        .filter(|id| is_digit_str(id))
        .cloned()
        .collect();
    depots.sort();

    let keys = dump_keys;

    let mut lines: Vec<String> = vec![format!("addappid({app_id})")];
    let mut pins: Vec<(String, String)> = Vec::new();
    if !keys.is_empty() {
        for depot in &depots {
            let Some(key) = keys.get(depot) else {
                continue;
            };
            if key.is_empty() {
                continue;
            }
            lines.push(format!("addappid({depot},0,\"{key}\")"));
            let gid = public_gid(depots_info, depot);
            if is_digit_str(&gid) {
                lines.push(format!("setManifestid({depot},\"{gid}\")"));
                pins.push((depot.clone(), gid));
            }
        }
        let listofdlc = info
            .get("extended")
            .filter(|value| py_bool(value))
            .and_then(|value| value.as_object())
            .and_then(|object| object.get("listofdlc"))
            .map(|value| py_str_or(Some(value)))
            .unwrap_or_default();
        for dlc in split_dlc_list(&listofdlc) {
            if is_digit_str(&dlc) && dlc != app_id && !depots.contains(&dlc) {
                lines.push(format!("addappid({dlc})"));
            }
        }
    }

    if !lines.iter().any(|line| line.contains(",0,\"")) {
        tracing::debug!(
            "freelua: no depot key available for any depot of {app_id}; built lua unusable"
        );
        return None;
    }
    Some((format!("{}\n", lines.join("\n")), pins))
}

/// `(depots_info.get(depot) or {}).get("manifests")` → public gid as
/// text (`str(gid or "")`); non-object shapes read as missing.
fn public_gid(depots_info: &serde_json::Map<String, serde_json::Value>, depot: &str) -> String {
    let manifests = depots_info
        .get(depot)
        .filter(|value| py_bool(value))
        .and_then(|value| value.as_object())
        .and_then(|object| object.get("manifests"))
        .filter(|value| py_bool(value))
        .and_then(|value| value.as_object());
    let public = manifests
        .and_then(|object| object.get("public"))
        .filter(|value| value.is_object());
    match public
        .and_then(|value| value.as_object())
        .and_then(|object| object.get("gid"))
    {
        Some(value) => py_str_or(Some(value)),
        None => String::new(),
    }
}

/// `re.split(r"[,;\s]+", s)` token stream (empty pieces from leading
/// or trailing separators drop out at the digit check either way).
fn split_dlc_list(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch == ',' || ch == ';' || ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

/// Revobd step: HTTP 200 zip body unpacked via the shared bounded
/// bundle reader. Any failure — transport, non-200, unpack error,
/// or a manifest member without the payload magic (Python's
/// `read_lua_from_zip` rejects the whole bundle on an invalid
/// manifest member) — falls through to the next source.
async fn fetch_revobd(http: &reqwest::Client, template: &str, app_id: &str) -> Option<LuaBundle> {
    let url = expand(template, &[("{app_id}", app_id)]);
    let response = match http.get(&url).timeout(REVOBD_TIMEOUT).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("freelua revobd fetch failed for {app_id}: {err}");
            return None;
        }
    };
    if response.status().as_u16() != 200 {
        tracing::debug!("freelua revobd returned {} for {app_id}", response.status());
        return None;
    }
    let bytes = match read_body_capped(response, MAX_BUNDLE_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::debug!("freelua revobd body read failed for {app_id}: {err}");
            return None;
        }
    };
    if bytes.is_empty() {
        tracing::debug!("freelua revobd returned an empty body for {app_id}");
        return None;
    }
    let bundle = match bundle_from_zip_bytes(&bytes) {
        Ok(bundle) => bundle,
        Err(err) => {
            tracing::debug!("freelua revobd bundle rejected for {app_id}: {err}");
            return None;
        }
    };
    if bundle
        .manifests
        .iter()
        .any(|manifest| !has_manifest_magic(&manifest.bytes))
    {
        tracing::debug!(
            "freelua revobd bundle for {app_id} rejected: manifest member without manifest magic"
        );
        return None;
    }
    Some(bundle)
}

/// ManifestHub branch Lua step: HTTP 200 text whose left-stripped
/// form starts with `addappid` (Python's acceptance shape).
async fn fetch_mh_lua_text(http: &reqwest::Client, template: &str, app_id: &str) -> Option<String> {
    let url = expand(template, &[("{app_id}", app_id)]);
    let response = match http.get(&url).timeout(MH_LUA_TIMEOUT).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("freelua branch lua fetch failed for {app_id}: {err}");
            return None;
        }
    };
    if response.status().as_u16() != 200 {
        tracing::debug!(
            "freelua branch lua at {url} returned {} for {app_id}",
            response.status()
        );
        return None;
    }
    let bytes = match read_body_capped(response, MAX_JSON_BYTES).await {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::debug!("freelua branch lua read failed for {app_id}: {err}");
            return None;
        }
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if text.trim_start().starts_with("addappid") {
        Some(text)
    } else {
        tracing::debug!("freelua branch lua at {url} for {app_id} is not addappid-led lua");
        None
    }
}

/// `_seed_free_manifest`: for each pin, the first mirror (in
/// `SEED_MIRROR_TEMPLATES` order) returning bytes that decode to a
/// magic-carrying manifest wins; failures are ignored (seeding is
/// best-effort — the Lua still returns). Python races the mirrors
/// concurrently; sequential first-win returns the same valid bytes.
pub(crate) async fn seed_pins(
    http: &reqwest::Client,
    endpoints: &FreeluaEndpoints,
    app_id: &str,
    pins: &[(String, String)],
) -> Vec<ManifestFile> {
    if !pins.is_empty() {
        tracing::debug!(
            "freelua: seeding {} pinned manifest(s) for app {app_id}",
            pins.len()
        );
    }
    let mut manifests = Vec::new();
    for (depot_id, gid) in pins {
        for template in &endpoints.seed_mirror_templates {
            let url = expand(
                template,
                &[
                    ("{app_id}", app_id),
                    ("{depot_id}", depot_id),
                    ("{gid}", gid),
                ],
            );
            let response = match http.get(&url).timeout(SEED_TIMEOUT).send().await {
                Ok(response) => response,
                Err(err) => {
                    tracing::debug!("freelua seed fetch failed for {url}: {err}");
                    continue;
                }
            };
            if response.status().as_u16() != 200 {
                tracing::debug!(
                    "freelua seed mirror {url} returned {} for {depot_id}_{gid}",
                    response.status()
                );
                continue;
            }
            let bytes = match read_body_capped(response, MAX_SEED_BYTES).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::debug!("freelua seed body read failed for {url}: {err}");
                    continue;
                }
            };
            if bytes.is_empty() || bytes.len() > MAX_SEED_BYTES {
                tracing::debug!(
                    "freelua seed from {url} for {depot_id}_{gid} rejected: {} bytes (empty or over the {MAX_SEED_BYTES}-byte cap)",
                    bytes.len()
                );
                continue;
            }
            match decode_seeded_manifest(&bytes, depot_id, gid) {
                Some(data) => {
                    tracing::debug!("freelua: seeded {depot_id}_{gid}.manifest from {url}");
                    manifests.push(ManifestFile {
                        name: format!("{depot_id}_{gid}.manifest"),
                        bytes: data,
                    });
                    break;
                }
                None => {
                    tracing::debug!(
                        "freelua seed from {url} rejected for {depot_id}_{gid}: not a valid manifest"
                    );
                }
            }
        }
    }
    manifests
}

/// Python's `decode_exact` narrowed to the magic check: raw
/// magic-carrying bytes pass through; zip-wrapped bodies unwrap
/// via the named member (or the sole member, for CDN containers).
/// The shared payload-magic test is `manifest::has_manifest_magic`
/// (Task 18, `crypto.py`); embedded depot/gid identity validation
/// (`identity.py::validate_manifest`) is still narrowed out here
/// pending Tasks 11b/20 — seeding stays best-effort.
fn decode_seeded_manifest(raw: &[u8], depot_id: &str, gid: &str) -> Option<Vec<u8>> {
    use crate::{MAX_EXPANDED_BYTES, MAX_MEMBERS, check_bundle_member};
    use std::collections::HashSet;
    use std::io::Read;

    if has_manifest_magic(raw) {
        return Some(raw.to_vec());
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(raw)).ok()?;
    if archive.is_empty() || archive.len() > MAX_MEMBERS {
        return None;
    }
    let expected = format!("{depot_id}_{gid}.manifest");
    let mut named: Option<Vec<u8>> = None;
    let mut sole: Option<Vec<u8>> = None;
    let mut member_count = 0usize;
    let mut seen_names = HashSet::new();
    let mut total_declared: u64 = 0;
    let mut total_actual: u64 = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).ok()?;
        let name = entry.name().to_string();
        check_bundle_member(
            &name,
            entry.encrypted(),
            entry.is_symlink(),
            entry.compression(),
            entry.compressed_size(),
            &mut seen_names,
        )
        .ok()?;
        if entry.size() > MAX_SEED_BYTES as u64 {
            return None;
        }
        total_declared = total_declared.saturating_add(entry.size());
        if total_declared > MAX_EXPANDED_BYTES {
            return None;
        }
        if entry.is_dir() {
            continue;
        }
        member_count += 1;
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(MAX_SEED_BYTES as u64 + 1)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() > MAX_SEED_BYTES {
            return None;
        };
        total_actual = total_actual.saturating_add(data.len() as u64);
        if total_actual > MAX_EXPANDED_BYTES {
            return None;
        }
        if name
            .rsplit('/')
            .next()
            .is_some_and(|file_name| file_name == expected)
        {
            named = Some(data.clone());
        }
        sole = Some(data);
    }
    let candidate = named.or(if member_count == 1 { sole } else { None })?;
    if has_manifest_magic(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// `setManifestid(<depot>,"<gid>")` pins in Lua text, mirroring the
/// `re.findall` used for seeding after branch-Lua downloads.
/// Duplicate pairs keep their first occurrence only.
pub(crate) fn parse_setmanifestid_pins(text: &str) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let mut pins: Vec<(String, String)> = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find("setManifestid") {
        let start = pos + rel;
        let mut i = start + "setManifestid".len();
        if let Some(pair) = parse_setmanifestid_pin(bytes, &mut i) {
            if !pins.contains(&pair) {
                pins.push(pair);
            }
            pos = i.max(start + 1);
        } else {
            pos = start + "setManifestid".len();
        }
    }
    pins
}

fn parse_setmanifestid_pin(bytes: &[u8], i: &mut usize) -> Option<(String, String)> {
    let skip_ws = |i: &mut usize| {
        while *i < bytes.len() && bytes[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    let expect = |i: &mut usize, byte: u8| -> Option<()> {
        if *i < bytes.len() && bytes[*i] == byte {
            *i += 1;
            Some(())
        } else {
            None
        }
    };
    let digits = |i: &mut usize| -> Option<String> {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        if *i == start {
            return None;
        }
        std::str::from_utf8(&bytes[start..*i])
            .ok()
            .map(|s| s.to_string())
    };

    skip_ws(i);
    expect(i, b'(')?;
    skip_ws(i);
    let depot_id = digits(i)?;
    skip_ws(i);
    expect(i, b',')?;
    skip_ws(i);
    if *i < bytes.len() && bytes[*i] == b'"' {
        *i += 1;
    }
    let gid = digits(i)?;
    if *i < bytes.len() && bytes[*i] == b'"' {
        *i += 1;
    }
    skip_ws(i);
    expect(i, b')')?;
    Some((depot_id, gid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderError;
    use std::io::Write;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const APP_ID: &str = "440";
    // Steam manifest payload magic, little-endian 0x71F617D0
    // (`_MANIFEST_MAGIC_BYTES` in `sff/manifest/crypto.py`).
    const MAGIC: [u8; 4] = [0xD0, 0x17, 0xF6, 0x71];

    fn endpoints(server: &MockServer) -> FreeluaEndpoints {
        let base = server.uri();
        FreeluaEndpoints {
            steamcmd_template: format!("{base}/v1/info/{{app_id}}"),
            trionine_keys_url: format!("{base}/depotkeys.json"),
            revobd_template: format!("{base}/{{app_id}}.zip"),
            mh_lua_templates: vec![
                format!("{base}/mh0/{{app_id}}/{{app_id}}.lua"),
                format!("{base}/mh1/{{app_id}}/{{app_id}}.lua"),
            ],
            seed_mirror_templates: vec![
                format!("{base}/s0/{{depot_id}}_{{gid}}.manifest"),
                format!("{base}/s1/{{depot_id}}_{{gid}}.manifest"),
                format!("{base}/s2/{{depot_id}}_{{gid}}.manifest"),
            ],
        }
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

    fn magic_bytes(tag: u8) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&[tag, 1, 2, 3]);
        bytes
    }

    /// Brief test 1 intent, against the actual Python cascade:
    /// first source (trionine-built Lua from steamcmd info + depotkey
    /// dump) wins and later sources are not
    /// called at all; seeded pinned manifests come from the first
    /// mirror that answers with valid bytes.
    #[tokio::test]
    async fn free_cascade_built_lua_first_then_short_circuits() {
        let dump_key = "a".repeat(64);
        let db_key_442 = "b".repeat(64);

        let server = MockServer::start().await;
        let info = r#"{"status":"success","data":{"440":{
            "depots":{
                "441":{"manifests":{"public":{"gid":"111"}}},
                "442":{"manifests":{"public":{"gid":222}}},
                "443":{},
                "abc":{"manifests":{"public":{"gid":"333"}}}
            },
            "extended":{"listofdlc":"900, 901;440 441"}
        }}}"#;
        Mock::given(method("GET"))
            .and(path("/v1/info/440"))
            .respond_with(ResponseTemplate::new(200).set_body_string(info))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/depotkeys.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "441": dump_key, "442": db_key_442
            })))
            .expect(1)
            .mount(&server)
            .await;
        // Later sources must not be touched once the built Lua wins.
        Mock::given(method("GET"))
            .and(path("/440.zip"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        for repo in ["mh0", "mh1"] {
            Mock::given(method("GET"))
                .and(path(format!("/{repo}/440/440.lua")))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
        }
        let seed_441 = magic_bytes(0x11);
        let seed_442 = magic_bytes(0x22);
        Mock::given(method("GET"))
            .and(path("/s0/441_111.manifest"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(seed_441.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/s0/442_222.manifest"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/s1/442_222.manifest"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(seed_442.clone()))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let bundle = fetch_bundle_free_at(&http, APP_ID, &endpoints(&server))
            .await
            .expect("built lua wins");

        // Exact `get_freelua` step-1 shape: keyless app line, keyed
        // depot lines (441 and 442 from the dump),
        // pins only for digit gids, DLC stubs skipping the app id
        // itself and real depots.
        let expected = format!(
            "addappid(440)\n\
             addappid(441,0,\"{dump_key}\")\n\
             setManifestid(441,\"111\")\n\
             addappid(442,0,\"{db_key_442}\")\n\
             setManifestid(442,\"222\")\n\
             addappid(900)\n\
             addappid(901)\n"
        );
        assert_eq!(bundle.lua, expected);
        assert_eq!(bundle.depot_keys.get("441"), Some(&[0xaa; 32]));
        assert_eq!(bundle.depot_keys.get("442"), Some(&[0xbb; 32]));
        assert_eq!(bundle.manifests.len(), 2);
        assert_eq!(bundle.manifests[0].name, "441_111.manifest");
        assert_eq!(bundle.manifests[0].bytes, seed_441);
        assert_eq!(bundle.manifests[1].name, "442_222.manifest");
        assert_eq!(bundle.manifests[1].bytes, seed_442);
        server.verify().await;
    }

    /// No fallback depot-key DB: with an empty Trionine dump, step 1
    /// builds no keyed line and is unusable, so the cascade falls
    /// through every later source and reports SourceEmpty.
    #[tokio::test]
    async fn empty_dump_without_fallback_db_is_source_empty() {
        let server = MockServer::start().await;
        let info = r#"{"status":"success","data":{"440":{
            "depots":{"441":{"manifests":{"public":{"gid":"111"}}}}
        }}}"#;
        Mock::given(method("GET"))
            .and(path("/v1/info/440"))
            .respond_with(ResponseTemplate::new(200).set_body_string(info))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/depotkeys.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/440.zip"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mh0/440/440.lua"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mh1/440/440.lua"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let err = fetch_bundle_free_at(&http, APP_ID, &endpoints(&server))
            .await
            .err()
            .expect("empty dump must not build a lua");
        assert!(
            matches!(err, ProviderError::SourceEmpty),
            "expected SourceEmpty, got {err:?}"
        );
        server.verify().await;
    }

    /// Fallthrough in Python order: steamcmd miss, revobd miss,
    /// ManifestHub miss, ManifestHub3 hit (with its pin seeded).
    #[tokio::test]
    async fn free_cascade_falls_through_in_python_order() {
        let key = "c".repeat(64);
        let mh_lua =
            format!("addappid(440)\naddappid(441,0,\"{key}\")\nsetManifestid(441,\"999\")\n");

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/info/440"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        // Steamcmd missed, so the depotkey dump is never fetched.
        Mock::given(method("GET"))
            .and(path("/depotkeys.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/440.zip"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mh0/440/440.lua"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mh1/440/440.lua"))
            .respond_with(ResponseTemplate::new(200).set_body_string(mh_lua.clone()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/s0/441_999.manifest"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(magic_bytes(0x44)))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let bundle = fetch_bundle_free_at(&http, APP_ID, &endpoints(&server))
            .await
            .expect("ManifestHub3 lua wins after fallthrough");

        assert_eq!(bundle.lua, mh_lua);
        assert_eq!(bundle.depot_keys.get("441"), Some(&[0xcc; 32]));
        assert_eq!(bundle.manifests.len(), 1);
        assert_eq!(bundle.manifests[0].name, "441_999.manifest");
        server.verify().await;
    }

    /// Revobd zip path: a bundle whose manifest member lacks the
    /// manifest magic (an HTML error page saved as .manifest) is
    /// rejected whole and the cascade falls through, as Python's
    /// `read_lua_from_zip` identity validation rejects it.
    #[tokio::test]
    async fn free_cascade_revobd_zip_and_manifest_magic() {
        let key = "e".repeat(64);
        let lua = format!("addappid(440)\naddappid(441,0,\"{key}\")\n");

        // Valid revobd bundle wins; ManifestHub not called.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/info/440"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/depotkeys.json"))
            .respond_with(ResponseTemplate::new(404))
            .expect(0)
            .mount(&server)
            .await;
        let zip = zip_bytes(&[
            ("440.lua", lua.as_bytes()),
            ("441_111.manifest", &magic_bytes(0x55)),
        ]);
        Mock::given(method("GET"))
            .and(path("/440.zip"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mh0/440/440.lua"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let bundle = fetch_bundle_free_at(&http, APP_ID, &endpoints(&server))
            .await
            .expect("revobd zip bundle parses");
        assert_eq!(bundle.lua, lua);
        assert_eq!(bundle.manifests.len(), 1);
        assert_eq!(bundle.manifests[0].name, "441_111.manifest");
        assert_eq!(bundle.depot_keys.get("441"), Some(&[0xee; 32]));
        server.verify().await;

        // HTML manifest member: revobd candidate rejected, next
        // source (ManifestHub lua) wins.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/info/440"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/depotkeys.json"))
            .respond_with(ResponseTemplate::new(404))
            .expect(0)
            .mount(&server)
            .await;
        let zip = zip_bytes(&[
            ("440.lua", lua.as_bytes()),
            ("441_111.manifest", b"<html>404 Not Found</html>"),
        ]);
        Mock::given(method("GET"))
            .and(path("/440.zip"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .expect(1)
            .mount(&server)
            .await;
        let mh_lua = format!("addappid(440)\naddappid(441,0,\"{key}\")\n");
        Mock::given(method("GET"))
            .and(path("/mh0/440/440.lua"))
            .respond_with(ResponseTemplate::new(200).set_body_string(mh_lua.clone()))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let bundle = fetch_bundle_free_at(&http, APP_ID, &endpoints(&server))
            .await
            .expect("falls through to ManifestHub lua");
        assert_eq!(bundle.lua, mh_lua);
        assert!(bundle.manifests.is_empty());
        server.verify().await;
    }

    /// Brief test 2: every source misses → SourceEmpty (Python's
    /// `NOT_FOUND` from `get_freelua`).
    #[tokio::test]
    async fn free_cascade_all_miss_is_source_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/info/440"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/depotkeys.json"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/440.zip"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/mh0/440/440.lua"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;
        // A 200 body that is not addappid-led Lua is a miss too.
        Mock::given(method("GET"))
            .and(path("/mh1/440/440.lua"))
            .respond_with(ResponseTemplate::new(200).set_body_string("404: Not Found"))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let err = fetch_bundle_free_at(&http, APP_ID, &endpoints(&server))
            .await
            .err()
            .expect("all-miss must fail");
        assert!(
            matches!(err, ProviderError::SourceEmpty),
            "expected SourceEmpty, got {err:?}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn free_cascade_invalid_app_id_is_transport_without_http() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let err = fetch_bundle_free_at(&http, "abc", &endpoints(&server))
            .await
            .err()
            .expect("invalid app id must fail");
        assert!(
            matches!(err, ProviderError::Transport(_)),
            "expected Transport, got {err:?}"
        );
        server.verify().await;
    }
}
