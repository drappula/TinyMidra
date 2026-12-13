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

//! Provider clients and install orchestration for NeoMidra.

pub mod add_game;
pub mod datasets;
pub mod depotbox;
pub mod freelua;
pub mod hubcap;
pub mod install;
pub mod manifest;
pub mod probe;
pub mod ryuu;
pub mod steam_search;

use std::collections::HashMap;

/// Which download source a bundle came from (or should be fetched from).
/// `Free` is the credential-free cascade (LuaTools, ManifestDeX,
/// steam.run, wudrm) from `sff/network/provider_credentials.py`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum ProviderKind {
    Free,
    Hubcap,
    Ryuu,
    DepotBox,
}

/// Freshness verdict for a provider's copy of a game, as classified by
/// the Simple UI availability checks (`current`/`outdated`/`missing`/
/// `unknown` in Python).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Availability {
    Current,
    Outdated,
    Missing,
    Unknown,
}

/// Verdict of a provider key probe: the key works, the provider
/// definitely rejected it, or the answer could not be determined
/// (network/server failure must never blame the key).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyVerdict {
    Ok,
    Rejected,
    Unknown,
}

/// One `.manifest` file carried inside a provider bundle.
pub struct ManifestFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A provider bundle: Lua text plus any manifest files the archive
/// carried and the depot keys parsed out of the Lua.
pub struct LuaBundle {
    pub lua: String,
    pub manifests: Vec<ManifestFile>,
    pub depot_keys: HashMap<String, [u8; 32]>,
}

/// Failure modes shared by every provider client. `SourceEmpty` is
/// Python's catalog miss (`NOT_FOUND`) and is reserved for exactly
/// that: 404 statuses (Ryuu, DepotBox) and Hubcap's HTML
/// page-not-found body shape. Every other unpack/body failure is a
/// generic `Transport` failure, matching the `NOT_FOUND` vs `None`
/// split in `sff/lua/choices.py`. `KeyRejected` is a definite
/// rejected-key refusal on each provider's Python dead-key path.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ProviderError {
    #[error("source empty")]
    SourceEmpty,
    #[error("key rejected")]
    KeyRejected,
    #[error("transport: {0}")]
    Transport(String),
}

// ── Shared bundle assembly ──────────────────────────────────────────
// Everything below mirrors `read_lua_from_zip` in `sff/zip.py` plus the
// depot-key scan in `sff/lua/provider.py` (`_ADDAPPID_KEY_RE` /
// `is_valid_key`), reduced to the in-memory `LuaBundle` shape: the
// first `.lua` member's text, every `.manifest` member's bytes, and
// the hex depot keys the Lua carries. Manifest identity validation
// (`inspect_manifest`) is deliberately not done here — Task 18/20 own
// decrypt-validation at install time.

/// `MAX_BUNDLE` in `sff/manifest/identity.py`.
const MAX_BUNDLE_BYTES: usize = 128 * 1024 * 1024;
/// `MAX_MANIFEST` in `sff/manifest/identity.py`: per-member expanded
/// size cap applied by `safe_bundle_members` to every member.
const MAX_MEMBER_BYTES: usize = 64 * 1024 * 1024;
/// Member-count cap (`0 < len(members) <= 4096`).
const MAX_MEMBERS: usize = 4096;
/// Expanded-size cap across all members (`total > 256 MiB` rejects).
const MAX_EXPANDED_BYTES: u64 = 256 * 1024 * 1024;

/// Digit-string check for app/depot ids (`str.isdigit()` in Python,
/// restricted to the ASCII digits the providers actually send).
pub(crate) fn is_digit_str(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// First ~200 chars of a response body for log/transport messages,
/// mirroring Python's `resp.text[:300]` error printing (kept at 200
/// to stay log-sized).
pub(crate) fn body_snippet(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .take(200)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Build a bundle from a plain Lua text body (DepotBox direct-lua).
pub(crate) fn bundle_from_lua_text(lua: String) -> LuaBundle {
    let depot_keys = parse_depot_keys(&lua);
    LuaBundle {
        lua,
        manifests: Vec::new(),
        depot_keys,
    }
}

/// Read one zip member with a hard byte bound (`take(limit + 1)`
/// style): at most `limit` bytes are accepted; anything larger —
/// declared or actual — rejects the bundle.
fn read_member_bounded(
    entry: &mut impl std::io::Read,
    limit: usize,
) -> Result<Vec<u8>, ProviderError> {
    use std::io::Read;
    let mut data = Vec::new();
    entry
        .by_ref()
        .take((limit as u64).saturating_add(1))
        .read_to_end(&mut data)
        .map_err(|err| {
            ProviderError::Transport(format!("provider bundle member unreadable: {err}"))
        })?;
    if data.len() > limit {
        return Err(ProviderError::Transport(format!(
            "provider bundle member exceeds {limit}-byte limit"
        )));
    }
    Ok(data)
}

/// Build a bundle from zip bytes: first `.lua` member wins (later
/// `.lua` members are ignored, as in `read_lua_from_zip`), every
/// `.manifest` member is collected by file name. Member reads are
/// bounded by the `identity.py` caps (member count, per-member and
/// total expanded sizes, container size); any bound or shape
/// violation — including a body that is not a zip at all — rejects
/// the whole bundle as a generic [`ProviderError::Transport`]
/// failure (Python's `read_lua_from_zip` returning `None`), never
/// as a catalog miss.
pub(crate) fn bundle_from_zip_bytes(bytes: &[u8]) -> Result<LuaBundle, ProviderError> {
    let result = bundle_from_zip_bytes_inner(bytes);
    if let Err(err) = &result {
        tracing::debug!("provider bundle unpack rejected: {err}");
    }
    result
}

fn bundle_from_zip_bytes_inner(bytes: &[u8]) -> Result<LuaBundle, ProviderError> {
    use std::collections::HashSet;
    use std::io::Cursor;

    if bytes.is_empty() {
        return Err(ProviderError::Transport(
            "provider bundle is empty".to_string(),
        ));
    }
    if bytes.len() > MAX_BUNDLE_BYTES {
        return Err(ProviderError::Transport(format!(
            "provider bundle too large: {} bytes (limit {MAX_BUNDLE_BYTES})",
            bytes.len()
        )));
    }
    let mut archive = match zip::ZipArchive::new(Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(err) => {
            tracing::debug!("provider bundle is not a zip ({err})");
            return Err(ProviderError::Transport(format!(
                "provider bundle is not a zip: {}",
                body_snippet(&bytes[..bytes.len().min(200)])
            )));
        }
    };
    if archive.is_empty() || archive.len() > MAX_MEMBERS {
        return Err(ProviderError::Transport(format!(
            "provider bundle has {} members (limit {MAX_MEMBERS})",
            archive.len()
        )));
    }

    let mut lua: Option<String> = None;
    let mut manifests: Vec<ManifestFile> = Vec::new();
    let mut manifest_basenames: HashSet<String> = HashSet::new();
    let mut total_expanded: u64 = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|err| {
            ProviderError::Transport(format!("provider bundle member {index} unreadable: {err}"))
        })?;
        // `safe_bundle_members` bounds, checked up front on the
        // declared sizes and re-enforced while reading below.
        if entry.size() > MAX_MEMBER_BYTES as u64 {
            return Err(ProviderError::Transport(format!(
                "provider bundle member {:?} too large: {} bytes (limit {MAX_MEMBER_BYTES})",
                entry.name(),
                entry.size()
            )));
        }
        total_expanded = total_expanded.saturating_add(entry.size());
        if total_expanded > MAX_EXPANDED_BYTES {
            return Err(ProviderError::Transport(format!(
                "provider bundle expanded size exceeds {MAX_EXPANDED_BYTES}-byte limit"
            )));
        }
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_string();
        let lower = name.to_lowercase();
        if lower.ends_with(".lua") {
            if lua.is_some() {
                continue;
            }
            if entry.enclosed_name().is_none() {
                return Err(ProviderError::Transport(format!(
                    "provider bundle lua member {name:?} has unsafe path"
                )));
            }
            let data = read_member_bounded(&mut entry, MAX_MEMBER_BYTES)?;
            // Python returns the Lua bytes untouched (`decode=False`);
            // `LuaBundle.lua` is text, so undecodable bytes degrade
            // lossily instead of failing the whole bundle.
            lua = Some(String::from_utf8_lossy(&data).into_owned());
        } else if lower.ends_with(".manifest") {
            let Some(rel) = entry.enclosed_name() else {
                return Err(ProviderError::Transport(format!(
                    "provider bundle manifest {name:?} has unsafe path"
                )));
            };
            let Some(file_name) = rel.file_name() else {
                return Err(ProviderError::Transport(format!(
                    "provider bundle manifest {name:?} has no file name"
                )));
            };
            let file_name = file_name.to_string_lossy().into_owned();
            if !manifest_basenames.insert(file_name.to_lowercase()) {
                return Err(ProviderError::Transport(format!(
                    "provider bundle has duplicate manifest member {file_name:?}"
                )));
            }
            let data = read_member_bounded(&mut entry, MAX_MEMBER_BYTES)?;
            manifests.push(ManifestFile {
                name: file_name,
                bytes: data,
            });
        }
    }

    let lua = match lua {
        Some(text) if !text.is_empty() => text,
        Some(_) => {
            return Err(ProviderError::Transport(
                "provider bundle lua member is empty".to_string(),
            ));
        }
        None => {
            return Err(ProviderError::Transport(
                "provider bundle carries no lua member".to_string(),
            ));
        }
    };
    let depot_keys = parse_depot_keys(&lua);
    Ok(LuaBundle {
        lua,
        manifests,
        depot_keys,
    })
}

/// Parse `addappid(<depot>,<0|1>,"<64-hex key>")` lines out of Lua
/// text, mirroring `_ADDAPPID_KEY_RE.findall` + `is_valid_key` in
/// `sff/lua/provider.py`: exactly 64 hex chars and not all zeros.
/// Malformed entries are skipped with a debug log; later entries for
/// the same depot overwrite earlier ones.
pub(crate) fn parse_depot_keys(lua: &str) -> HashMap<String, [u8; 32]> {
    let mut out: HashMap<String, [u8; 32]> = HashMap::new();
    let bytes = lua.as_bytes();
    let mut pos = 0usize;
    while let Some(rel) = lua[pos..].find("addappid") {
        let start = pos + rel;
        let mut i = start + "addappid".len();
        let next = parse_addappid_key(bytes, &mut i).and_then(|parsed| {
            let (depot_id, hex) = parsed;
            match decode_depot_key(&hex) {
                Some(key) => {
                    out.insert(depot_id.to_string(), key);
                    Some(())
                }
                None => {
                    tracing::debug!(
                        "skipping malformed depot key for depot {depot_id}: not a valid 64-hex key"
                    );
                    Some(())
                }
            }
        });
        if next.is_none() {
            // Not a keyed addappid call; keep scanning after this hit.
            pos = start + "addappid".len();
        } else {
            pos = i.max(start + 1);
        }
    }
    out
}

/// Parse one `addappid(...)` call starting just after the literal
/// `addappid` at `*i`. On success `*i` sits just past the closing
/// paren and the borrowed `(depot digits, quoted key text)` pair is
/// returned.
fn parse_addappid_key<'a>(bytes: &'a [u8], i: &mut usize) -> Option<(&'a str, &'a str)> {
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

    skip_ws(i);
    expect(i, b'(')?;
    skip_ws(i);
    let depot_start = *i;
    while *i < bytes.len() && bytes[*i].is_ascii_digit() {
        *i += 1;
    }
    if *i == depot_start {
        return None;
    }
    let depot_id = std::str::from_utf8(&bytes[depot_start..*i]).ok()?;
    skip_ws(i);
    expect(i, b',')?;
    skip_ws(i);
    if *i < bytes.len() && (bytes[*i] == b'0' || bytes[*i] == b'1') {
        *i += 1;
    } else {
        return None;
    }
    skip_ws(i);
    expect(i, b',')?;
    skip_ws(i);
    if *i >= bytes.len() || (bytes[*i] != b'"' && bytes[*i] != b'\'') {
        return None;
    }
    let quote = bytes[*i];
    *i += 1;
    let key_start = *i;
    while *i < bytes.len() && bytes[*i] != quote {
        *i += 1;
    }
    if *i >= bytes.len() {
        return None;
    }
    let hex = std::str::from_utf8(&bytes[key_start..*i]).ok()?;
    *i += 1;
    skip_ws(i);
    expect(i, b')')?;
    Some((depot_id, hex))
}

/// Hex-decode a depot key, mirroring `is_valid_key`: exactly 64 hex
/// chars and not all zeros.
fn decode_depot_key(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if hex.bytes().all(|b| b == b'0') {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, pair) in hex.as_bytes().chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[slot] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}
