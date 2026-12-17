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
/// that: 404 statuses (Ryuu) and Hubcap's HTML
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
pub(crate) const MAX_BUNDLE_BYTES: usize = 128 * 1024 * 1024;
/// `MAX_MANIFEST` in `sff/manifest/identity.py`: per-member expanded
/// size cap applied by `safe_bundle_members` to every member.
const MAX_MEMBER_BYTES: usize = 64 * 1024 * 1024;
/// `MAX_MANIFEST` reused as the seeded-manifest response cap
/// (`bounded_get` default in `sff/network/manifest_transport.py`).
pub(crate) const MAX_SEED_BYTES: usize = 64 * 1024 * 1024;
/// Member-count cap (`0 < len(members) <= 4096`).
pub(crate) const MAX_MEMBERS: usize = 4096;
/// Expanded-size cap across all members (`total > 256 MiB` rejects).
pub(crate) const MAX_EXPANDED_BYTES: u64 = 256 * 1024 * 1024;
/// Small JSON/error response cap (availability, stats, probes).
pub(crate) const MAX_JSON_BYTES: usize = 1024 * 1024;

/// Read a provider HTTP response body with a hard byte cap, mirroring
/// Python `bounded_get` (`sff/network/manifest_transport.py`):
/// Content-Length is prechecked (must be numeric and <= limit) and
/// chunks are accumulated only up to `limit`; oversize bodies reject
/// without buffering the whole response.
pub(crate) async fn read_body_capped(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, String> {
    if let Some(raw) = response.headers().get(reqwest::header::CONTENT_LENGTH) {
        let text = raw
            .to_str()
            .map_err(|_| "invalid Content-Length header".to_string())?;
        if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err("invalid Content-Length header".to_string());
        }
        let declared = text
            .parse::<u64>()
            .map_err(|_| "invalid Content-Length header".to_string())?;
        if declared > limit as u64 {
            return Err(format!(
                "response body too large: declared {declared} bytes (limit {limit})"
            ));
        }
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(format!("response body exceeds {limit}-byte limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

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

/// Build a bundle from a plain Lua text body.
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
    let result = bundle_from_zip_bytes_inner(bytes, MAX_MEMBER_BYTES, MAX_EXPANDED_BYTES);
    if let Err(err) = &result {
        tracing::debug!("provider bundle unpack rejected: {err}");
    }
    result
}

/// `safe_bundle_members` hygiene gates: unsafe names, case-insensitive
/// duplicates, encrypted/symlink flags, and non-stored/deflated methods.
pub(crate) fn check_bundle_member(
    name: &str,
    encrypted: bool,
    is_symlink: bool,
    compression: zip::CompressionMethod,
    compressed_size: u64,
    seen_names: &mut std::collections::HashSet<String>,
) -> Result<(), ProviderError> {
    let unsafe_name = name.is_empty()
        || name.len() > 1024
        || name.starts_with('/')
        || name.contains('\\')
        || name.contains(':')
        || name.contains('\0')
        || name.trim_end_matches('/').split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.ends_with(' ')
                || part.ends_with('.')
        });
    if unsafe_name {
        return Err(ProviderError::Transport(format!(
            "provider bundle member {name:?} has unsafe path"
        )));
    }
    if !seen_names.insert(name.to_lowercase()) {
        return Err(ProviderError::Transport(format!(
            "provider bundle has duplicate member {name:?}"
        )));
    }
    if encrypted || is_symlink {
        return Err(ProviderError::Transport(format!(
            "provider bundle member {name:?} is encrypted or a symlink"
        )));
    }
    if !matches!(
        compression,
        zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
    ) {
        return Err(ProviderError::Transport(format!(
            "provider bundle member {name:?} uses unsupported compression"
        )));
    }
    if compressed_size > MAX_BUNDLE_BYTES as u64 {
        return Err(ProviderError::Transport(format!(
            "provider bundle member {name:?} compressed size too large: {compressed_size} bytes"
        )));
    }
    Ok(())
}

fn bundle_from_zip_bytes_inner(
    bytes: &[u8],
    max_member: usize,
    max_expanded: u64,
) -> Result<LuaBundle, ProviderError> {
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
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut total_expanded: u64 = 0;
    let mut actual_expanded: u64 = 0;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|err| {
            ProviderError::Transport(format!("provider bundle member {index} unreadable: {err}"))
        })?;
        let name = entry.name().to_string();
        check_bundle_member(
            &name,
            entry.encrypted(),
            entry.is_symlink(),
            entry.compression(),
            entry.compressed_size(),
            &mut seen_names,
        )?;
        // `safe_bundle_members` bounds, checked up front on the
        // declared sizes and re-enforced on actual bytes while reading
        // below (never trust declared sizes for budget accounting).
        if entry.size() > max_member as u64 {
            return Err(ProviderError::Transport(format!(
                "provider bundle member {:?} too large: {} bytes (limit {max_member})",
                name,
                entry.size()
            )));
        }
        total_expanded = total_expanded.saturating_add(entry.size());
        if total_expanded > max_expanded {
            return Err(ProviderError::Transport(format!(
                "provider bundle expanded size exceeds {max_expanded}-byte limit"
            )));
        }
        if entry.is_dir() {
            continue;
        }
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
            let data = read_member_bounded(&mut entry, max_member)?;
            actual_expanded = actual_expanded.saturating_add(data.len() as u64);
            if actual_expanded > max_expanded {
                return Err(ProviderError::Transport(format!(
                    "provider bundle expanded size exceeds {max_expanded}-byte limit"
                )));
            }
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
            let data = read_member_bounded(&mut entry, max_member)?;
            actual_expanded = actual_expanded.saturating_add(data.len() as u64);
            if actual_expanded > max_expanded {
                return Err(ProviderError::Transport(format!(
                    "provider bundle expanded size exceeds {max_expanded}-byte limit"
                )));
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const LUA: &[u8] = b"addappid(440)\n\
        addappid(441,0,\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\")\n";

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

    #[test]
    fn bundle_rejects_unsafe_member_names_and_duplicates() {
        let bad_names = [
            "../evil.txt",
            "dir\\evil.txt",
            "C:drive.txt",
            "trailing./file.txt",
            "trailing /file.txt",
            "dir//file.txt",
            "nul\0byte.txt",
        ];
        for name in bad_names {
            let zip = zip_bytes(&[("440.lua", LUA), (name, b"x")]);
            assert!(
                bundle_from_zip_bytes(&zip).is_err(),
                "unsafe member name {name:?} must reject"
            );
        }
        let too_long = format!("{}.txt", "a".repeat(1025));
        let zip = zip_bytes(&[("440.lua", LUA), (&too_long, b"x")]);
        assert!(
            bundle_from_zip_bytes(&zip).is_err(),
            "overlong member name must reject"
        );

        let zip = zip_bytes(&[("440.lua", LUA), ("Readme.txt", b"a"), ("readme.TXT", b"b")]);
        assert!(
            bundle_from_zip_bytes(&zip).is_err(),
            "case-insensitive duplicate member name must reject"
        );

        let zip = zip_bytes(&[("440.lua", LUA), ("441_1.manifest", b"m")]);
        assert!(
            bundle_from_zip_bytes(&zip).is_ok(),
            "plain bundle must pass"
        );
    }

    fn patch_zip_headers(bytes: &mut [u8], target: &str, mut patch: impl FnMut(&mut [u8], usize)) {
        let mut i = 0usize;
        while i + 4 <= bytes.len() {
            if &bytes[i..i + 4] == b"PK\x03\x04" {
                let name_len = u16::from_le_bytes([bytes[i + 26], bytes[i + 27]]) as usize;
                let extra_len = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
                let name = String::from_utf8_lossy(&bytes[i + 30..i + 30 + name_len]);
                if name == target {
                    patch(bytes, i);
                }
                i += 30 + name_len + extra_len;
            } else if &bytes[i..i + 4] == b"PK\x01\x02" {
                let name_len = u16::from_le_bytes([bytes[i + 28], bytes[i + 29]]) as usize;
                let extra_len = u16::from_le_bytes([bytes[i + 30], bytes[i + 31]]) as usize;
                let comment_len = u16::from_le_bytes([bytes[i + 32], bytes[i + 33]]) as usize;
                let name = String::from_utf8_lossy(&bytes[i + 46..i + 46 + name_len]);
                if name == target {
                    patch(bytes, i);
                }
                i += 46 + name_len + extra_len + comment_len;
            } else {
                i += 1;
            }
        }
    }

    #[test]
    fn bundle_uses_actual_decompressed_bytes_for_expanded_budget() {
        // Forge each manifest's declared uncompressed size down to 1
        // byte while the deflate streams still expand to 300 bytes
        // each. With a 512-byte budget, declared accounting sees only a
        // few bytes and passes, but actual bytes must reject.
        let entries: Vec<(String, Vec<u8>)> = vec![
            ("440.lua".to_string(), LUA.to_vec()),
            ("441_1.manifest".to_string(), vec![0x11; 300]),
            ("442_2.manifest".to_string(), vec![0x22; 300]),
            ("443_3.manifest".to_string(), vec![0x33; 300]),
        ];
        let refs: Vec<(&str, &[u8])> = entries
            .iter()
            .map(|(name, data)| (name.as_str(), data.as_slice()))
            .collect();
        let mut zip = zip_bytes(&refs);
        for name in ["441_1.manifest", "442_2.manifest", "443_3.manifest"] {
            patch_zip_headers(&mut zip, name, |bytes, header| {
                let offset = if &bytes[header..header + 4] == b"PK\x03\x04" {
                    header + 22
                } else {
                    header + 24
                };
                bytes[offset..offset + 4].copy_from_slice(&1u32.to_le_bytes());
            });
        }
        let err = bundle_from_zip_bytes_inner(&zip, 1024, 512)
            .err()
            .expect("forged declared sizes must not bypass actual expanded budget");
        assert!(
            matches!(&err, ProviderError::Transport(message) if message.contains("expanded size")),
            "{err:?}"
        );

        // Declared-size accounting still rejects honest archives over
        // the same expanded budget before reading any member.
        let honest = zip_bytes(&refs);
        let err = bundle_from_zip_bytes_inner(&honest, 1024, 512)
            .err()
            .expect("declared total over budget must reject");
        assert!(
            matches!(&err, ProviderError::Transport(message) if message.contains("expanded size")),
            "{err:?}"
        );
    }

    #[test]
    fn bundle_rejects_encrypted_symlink_and_unsupported_method() {
        let plain = zip_bytes(&[("440.lua", LUA), ("extra.txt", b"payload")]);
        let mut encrypted = plain.clone();
        patch_zip_headers(&mut encrypted, "extra.txt", |bytes, header| {
            let flags_off = if &bytes[header..header + 4] == b"PK\x03\x04" {
                header + 6
            } else {
                header + 8
            };
            let flags = u16::from_le_bytes([bytes[flags_off], bytes[flags_off + 1]]) | 1;
            bytes[flags_off..flags_off + 2].copy_from_slice(&flags.to_le_bytes());
        });
        assert!(
            bundle_from_zip_bytes(&encrypted).is_err(),
            "encrypted member flag must reject"
        );

        let mut symlink = plain.clone();
        patch_zip_headers(&mut symlink, "extra.txt", |bytes, header| {
            if &bytes[header..header + 4] == b"PK\x01\x02" {
                bytes[header + 5] = 3; // Unix version-made-by
                let attr = 0o120777u32 << 16;
                bytes[header + 38..header + 42].copy_from_slice(&attr.to_le_bytes());
            }
        });
        assert!(
            bundle_from_zip_bytes(&symlink).is_err(),
            "symlink member attrs must reject"
        );

        let mut unsupported = plain.clone();
        patch_zip_headers(&mut unsupported, "extra.txt", |bytes, header| {
            let method_off = if &bytes[header..header + 4] == b"PK\x03\x04" {
                header + 8
            } else {
                header + 10
            };
            bytes[method_off..method_off + 2].copy_from_slice(&9u16.to_le_bytes());
        });
        assert!(
            bundle_from_zip_bytes(&unsupported).is_err(),
            "unsupported compression method must reject"
        );
    }

    #[tokio::test]
    async fn capped_body_reader_enforces_declared_and_streaming_limits() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 65]))
            .mount(&server)
            .await;
        let response = reqwest::Client::new()
            .get(server.uri())
            .send()
            .await
            .unwrap();
        let err = read_body_capped(response, 64).await.unwrap_err();
        assert!(
            err.contains("too large") || err.contains("exceeds"),
            "{err}"
        );

        let ok_server = MockServer::start().await;
        Mock::given(wiremock::matchers::method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 64]))
            .mount(&ok_server)
            .await;
        let response = reqwest::Client::new()
            .get(ok_server.uri())
            .send()
            .await
            .unwrap();
        assert_eq!(read_body_capped(response, 64).await.unwrap().len(), 64);
    }
}
