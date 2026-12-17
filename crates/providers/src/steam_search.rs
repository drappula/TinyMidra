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

//! Live Steam Store search suggestions plus numeric AppID resolve.
//! Port of `sff/network/steam_search.py` (`search_suggestions`/`warmup`)
//! and the `_appid_search_result` + DRM-attach logic from
//! `sff/gui/bridges/store_bridge.py`. Cover fetching (`_attach_covers`)
//! is intentionally not ported: the app's image loader fetches covers
//! from the URL chain itself (Task 22).

use crate::datasets::{Metadata, py_bool, py_str_or};
use crate::{MAX_JSON_BYTES, read_body_capped};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use std::time::Duration;

const STORE_BASE_URL: &str = "https://store.steampowered.com";
const SUGGESTIONS_PATH: &str = "/um/StoreQuery/SearchSuggestions/";
const APPDETAILS_PATH: &str = "/api/appdetails";
/// `search_suggestions(..., timeout=6)`.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(6);
/// Appdetails timeout in `_appid_search_result`.
const APPDETAILS_TIMEOUT: Duration = Duration::from_secs(8);
/// `_HEADERS` User-Agent in `steam_search.py`.
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:160.0) Gecko/20100101 Firefox/160.0";
const REFERER: &str = "https://store.steampowered.com/";

/// One Steam store search suggestion with its DRM flag attached from
/// [`Metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub app_id: String,
    pub name: String,
    pub drm: bool,
}

/// Live Steam suggestions for `query`, capped at `limit`, each with its
/// DRM flag from `metadata`. Blank queries short-circuit without a
/// request; network failures log a warning and yield an empty vec —
/// live search is a convenience, never a blocker for the rest of the UI.
pub async fn search(
    http: &reqwest::Client,
    metadata: &Metadata,
    query: &str,
    limit: usize,
) -> Vec<SearchResult> {
    search_at(http, metadata, query, limit, STORE_BASE_URL).await
}

/// Resolve a typed numeric AppID to a single result: the local name
/// cache first, then Steam's appdetails (which still answers for
/// delisted apps). Digits only, at most 10 of them, normalized via
/// `str(int(query))`; DRM comes from `metadata`. Anything else —
/// including unresolvable IDs — yields an empty vec.
pub async fn resolve_app_id(
    http: &reqwest::Client,
    metadata: &Metadata,
    query: &str,
) -> Vec<SearchResult> {
    resolve_app_id_at(http, metadata, query, STORE_BASE_URL).await
}

/// Establish the Steam search connection off the critical path by
/// issuing one cheap suggestions request on the shared client, like
/// Python's `warmup()`. Failures are logged at debug and swallowed.
pub async fn warmup(http: &reqwest::Client) {
    warmup_at(http, STORE_BASE_URL).await
}

async fn search_at(
    http: &reqwest::Client,
    metadata: &Metadata,
    query: &str,
    limit: usize,
    base_url: &str,
) -> Vec<SearchResult> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let url = suggestions_url(base_url, query);
    tracing::debug!("Steam search query: {query}");
    match fetch_suggestions(http, &url).await {
        Ok(bytes) => {
            let mut parsed = parse_results(&bytes);
            parsed.truncate(limit);
            let results: Vec<SearchResult> = parsed
                .into_iter()
                .map(|(app_id, name)| SearchResult {
                    drm: drm_for(metadata, &app_id),
                    app_id,
                    name,
                })
                .collect();
            tracing::debug!(
                "Steam search '{query}' returned {} result(s)",
                results.len()
            );
            results
        }
        Err(err) => {
            tracing::warn!("Steam search failed for '{query}': {err}");
            Vec::new()
        }
    }
}

async fn resolve_app_id_at(
    http: &reqwest::Client,
    metadata: &Metadata,
    query: &str,
    base_url: &str,
) -> Vec<SearchResult> {
    // The Python bridge strips the query before calling
    // `_appid_search_result`; trimming here keeps this entry point
    // equivalent when called directly.
    let query = query.trim();
    if query.is_empty() || query.len() > 10 || !query.bytes().all(|b| b.is_ascii_digit()) {
        tracing::debug!("simple search: query {query:?} is not a numeric app id; skipping resolve");
        return Vec::new();
    }
    // `str(int(query))` normalization (leading zeros dropped).
    let numeric: u64 = match query.parse() {
        Ok(n) => n,
        Err(err) => {
            tracing::debug!("simple search: app id {query:?} unparseable ({err}); skipping");
            return Vec::new();
        }
    };
    let app_id = numeric.to_string();
    let id_u32 = u32::try_from(numeric).ok();

    let cached = id_u32
        .and_then(|id| metadata.app_name(id))
        .filter(|name| !name.is_empty());
    let name = match cached {
        Some(name) => name,
        None => fetch_app_name(http, base_url, &app_id).await,
    };
    if name.is_empty() {
        tracing::debug!("simple search: app id {app_id} not found in Steam database");
        return Vec::new();
    }
    tracing::debug!("simple search: app id {app_id} resolved to {name}");
    vec![SearchResult {
        app_id,
        name,
        drm: id_u32.map(|id| metadata.drm_flag(id)).unwrap_or(false),
    }]
}

async fn warmup_at(http: &reqwest::Client, base_url: &str) {
    let url = suggestions_url(base_url, "a");
    match fetch_suggestions(http, &url).await {
        Ok(bytes) => {
            // Python logs `len(search_suggestions("a", limit=1))`.
            let count = parse_results(&bytes).len().min(1);
            tracing::debug!("Steam search connection warmed ({count} result(s))");
        }
        Err(err) => tracing::debug!("Steam search warmup skipped: {err}"),
    }
}

/// DRM flag mirroring the bridge's post-hoc attach: `get_game_drm`
/// per result, unparseable app IDs reading as not DRM-locked.
fn drm_for(metadata: &Metadata, app_id: &str) -> bool {
    app_id
        .parse::<u32>()
        .map(|id| metadata.drm_flag(id))
        .unwrap_or(false)
}

fn join_base(base_url: &str, path: &str) -> String {
    format!("{}{path}", base_url.trim_end_matches('/'))
}

fn suggestions_url(base_url: &str, query: &str) -> String {
    let payload = URL_SAFE_NO_PAD.encode(encode_query(query));
    format!(
        "{}?input_protobuf_encoded={payload}",
        join_base(base_url, SUGGESTIONS_PATH)
    )
}

fn appdetails_url(base_url: &str, app_id: &str) -> String {
    format!(
        "{}?appids={app_id}&l=en",
        join_base(base_url, APPDETAILS_PATH)
    )
}

/// One suggestions GET with the Python `_HEADERS` (minus
/// `Accept-Encoding`, which reqwest manages itself and — without a
/// gzip feature — must not advertise bodies it cannot decode).
async fn fetch_suggestions(http: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let response = http
        .get(url)
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(reqwest::header::REFERER, REFERER)
        .timeout(SEARCH_TIMEOUT)
        .send()
        .await
        .map_err(|err| err.to_string())?
        .error_for_status()
        .map_err(|err| err.to_string())?;
    read_body_capped(response, MAX_JSON_BYTES).await
}

/// Steam appdetails name lookup for cache misses. Mirrors the Python
/// try/except: any transport or shape failure reads as "no name".
async fn fetch_app_name(http: &reqwest::Client, base_url: &str, app_id: &str) -> String {
    let url = appdetails_url(base_url, app_id);
    let response = match http.get(&url).timeout(APPDETAILS_TIMEOUT).send().await {
        Ok(response) => response,
        Err(err) => {
            tracing::debug!("simple search: Steam appdetails failed for {app_id}: {err}");
            return String::new();
        }
    };
    // Python ignores the HTTP status here (no `raise_for_status`): it
    // parses the JSON body and checks the per-app `success` flag.
    let body = match read_body_capped(response, MAX_JSON_BYTES).await {
        Ok(body) => body,
        Err(err) => {
            tracing::debug!("simple search: Steam appdetails failed for {app_id}: {err}");
            return String::new();
        }
    };
    let json: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(json) => json,
        Err(err) => {
            tracing::debug!("simple search: Steam appdetails failed for {app_id}: {err}");
            return String::new();
        }
    };
    let Some(entry) = json.get(app_id) else {
        tracing::debug!("simple search: appdetails has no entry for {app_id}");
        return String::new();
    };
    if !entry.get("success").map(py_bool).unwrap_or(false) {
        tracing::debug!("simple search: appdetails reports no success for {app_id}");
        return String::new();
    }
    // `str((entry.get("data") or {}).get("name") or "").strip()`; a
    // truthy non-object `data` raises in Python and is caught there,
    // leaving the name empty — same outcome here.
    let name = match entry.get("data") {
        Some(data) if py_bool(data) && data.is_object() => py_str_or(data.get("name")),
        other => {
            tracing::debug!(
                "simple search: appdetails data for {app_id} is {}, name unreadable",
                if other.is_none() {
                    "absent"
                } else {
                    "not an object"
                }
            );
            String::new()
        }
    };
    name.trim().to_string()
}

// ── Protobuf request encoding (`_encode_query`) ─────────────────────
// Hand-rolled varint/field encoding producing byte-identical output to
// the Python module (pinned by the golden-vector test), so no protobuf
// schema/codegen dependency is needed for this fixed request shape.

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        if value != 0 {
            out.push(byte | 0x80);
        } else {
            out.push(byte);
            return;
        }
    }
}

fn field_bytes(number: u32, value: &[u8], out: &mut Vec<u8>) {
    encode_varint(((number as u64) << 3) | 2, out);
    encode_varint(value.len() as u64, out);
    out.extend_from_slice(value);
}

fn field_string(number: u32, value: &str, out: &mut Vec<u8>) {
    field_bytes(number, value.as_bytes(), out);
}

fn field_varint(number: u32, value: u64, out: &mut Vec<u8>) {
    encode_varint((number as u64) << 3, out);
    encode_varint(value, out);
}

fn encode_query(query: &str) -> Vec<u8> {
    let mut locale = Vec::new();
    field_string(1, "english", &mut locale);
    field_string(3, "IN", &mut locale);

    let mut out = Vec::new();
    field_bytes(2, &locale, &mut out);
    field_string(3, query, &mut out);
    field_varint(4, 5, &mut out);
    // Verbatim embedded field blocks from `_encode_query`.
    field_bytes(5, &[0x80, 0x01, 0x04, 0x80, 0x01, 0x03], &mut out);
    field_bytes(6, &[0x08, 0x01, 0x80, 0x01, 0x01], &mut out);
    field_varint(7, 1, &mut out);
    field_varint(8, 1, &mut out);
    field_varint(9, 1, &mut out);
    field_varint(11, 1, &mut out);
    out
}

// ── Protobuf response parsing (`_iter_fields`/`_parse_results`) ─────

fn decode_varint(data: &[u8], index: &mut usize) -> Option<u64> {
    let mut value: u64 = 0;
    let mut shift: u32 = 0;
    while *index < data.len() {
        let byte = data[*index];
        *index += 1;
        if shift < 64 {
            value |= ((byte & 0x7F) as u64) << shift;
        }
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

enum FieldValue<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
}

/// Tolerant field walker mirroring `_iter_fields`: iteration stops at
/// the first malformed/truncated field (unknown wire type, field
/// number 0, truncated varint) instead of failing the whole parse.
struct Fields<'a> {
    data: &'a [u8],
    index: usize,
}

impl<'a> Fields<'a> {
    fn new(data: &'a [u8]) -> Self {
        Fields { data, index: 0 }
    }
}

impl<'a> Iterator for Fields<'a> {
    type Item = (u32, u8, FieldValue<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.data.len() {
            return None;
        }
        let tag = decode_varint(self.data, &mut self.index)?;
        let number = tag >> 3;
        if number == 0 || number > u32::MAX as u64 {
            return None;
        }
        let number = number as u32;
        let wire = (tag & 7) as u8;
        match wire {
            0 => {
                let value = decode_varint(self.data, &mut self.index)?;
                Some((number, wire, FieldValue::Varint(value)))
            }
            1 => Some((number, wire, self.fixed_bytes(8))),
            2 => {
                let len = decode_varint(self.data, &mut self.index)?;
                Some((number, wire, self.length_bytes(len)))
            }
            5 => Some((number, wire, self.fixed_bytes(4))),
            _ => None,
        }
    }
}

impl<'a> Fields<'a> {
    // Python slices short on truncated fixed-width fields and stops on
    // the next iteration; mirror that by clamping to the buffer end.
    fn fixed_bytes(&mut self, width: usize) -> FieldValue<'a> {
        let start = self.index;
        let end = start.saturating_add(width).min(self.data.len());
        let value = &self.data[start..end];
        self.index = start.saturating_add(width);
        FieldValue::Bytes(value)
    }

    fn length_bytes(&mut self, len: u64) -> FieldValue<'a> {
        let start = self.index;
        let after = (start as u64).saturating_add(len);
        let end = after.min(self.data.len() as u64) as usize;
        let value = &self.data[start..end];
        self.index = usize::try_from(after).unwrap_or(usize::MAX);
        FieldValue::Bytes(value)
    }
}

/// Extract `(app_id, name)` pairs from a suggestions reply: top-level
/// field 3 per result; inside, field 2 (else field 9) is the app ID
/// and field 6 the display name. First value wins per field; results
/// need a non-zero app ID and a non-blank name (stored stripped).
/// Field 30 (cover assets) is intentionally not read — covers are
/// fetched by the app's image loader (Task 22), not here.
fn parse_results(data: &[u8]) -> Vec<(String, String)> {
    let mut results = Vec::new();
    for (number, wire, value) in Fields::new(data) {
        if number != 3 || wire != 2 {
            continue;
        }
        let FieldValue::Bytes(message) = value else {
            continue;
        };
        let mut app_id: Option<u64> = None;
        let mut name: Option<String> = None;
        for (sub_number, sub_wire, sub_value) in Fields::new(message) {
            if sub_number == 2 && sub_wire == 0 && app_id.is_none() {
                if let FieldValue::Varint(value) = sub_value {
                    app_id = Some(value);
                }
            } else if sub_number == 9 && sub_wire == 0 && app_id.is_none() {
                if let FieldValue::Varint(value) = sub_value {
                    app_id = Some(value);
                }
            } else if sub_number == 6 && sub_wire == 2 && name.is_none() {
                // Invalid UTF-8 leaves the name unset, so a later
                // field 6 can still provide it (Python `continue`).
                if let FieldValue::Bytes(bytes) = sub_value {
                    if let Ok(text) = std::str::from_utf8(bytes) {
                        name = Some(text.to_string());
                    }
                }
            }
        }
        if let (Some(app_id), Some(name)) = (app_id, name) {
            if app_id != 0 {
                let name = name.trim();
                if !name.is_empty() {
                    results.push((app_id.to_string(), name.to_string()));
                }
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Independent mini-encoder for response fixtures, following the
    // field layout `_parse_results` reads in the Python module:
    // top-level field 3 (bytes) per result; inside, field 2 (varint)
    // app_id, field 6 (string) name, field 9 (varint) app_id fallback.
    fn tv_varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value != 0 {
                out.push(byte | 0x80);
            } else {
                out.push(byte);
                return out;
            }
        }
    }

    fn tv_varint_field(number: u32, value: u64) -> Vec<u8> {
        let mut out = tv_varint((number as u64) << 3);
        out.extend(tv_varint(value));
        out
    }

    fn tv_bytes_field(number: u32, value: &[u8]) -> Vec<u8> {
        let mut out = tv_varint(((number as u64) << 3) | 2);
        out.extend(tv_varint(value.len() as u64));
        out.extend_from_slice(value);
        out
    }

    fn result_message(app_id_field: u32, app_id: u64, name: &str) -> Vec<u8> {
        let mut out = tv_varint_field(app_id_field, app_id);
        out.extend(tv_bytes_field(6, name.as_bytes()));
        out
    }

    fn suggestions_body(messages: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for message in messages {
            out.extend(tv_bytes_field(3, message));
        }
        out
    }

    #[test]
    fn encode_query_matches_python_golden_bytes() {
        // Golden vector from `sff/network/steam_search.py`
        // `_encode_query("portal")`, base64url-encoded without padding
        // exactly like `search_suggestions` builds the request URL.
        assert_eq!(
            URL_SAFE_NO_PAD.encode(encode_query("portal")),
            "Eg0KB2VuZ2xpc2gaAklOGgZwb3J0YWwgBSoGgAEEgAEDMgUIAYABATgBQAFIAVgB"
        );
    }

    #[tokio::test]
    async fn suggestions_parsed_and_limited() {
        // 12 valid results (plus 2 filtered by `_parse_results` rules),
        // searched with limit 10.
        let mut messages = vec![
            result_message(2, 400, "  Portal "),
            result_message(2, 1900, "Earth 2160"),
            result_message(9, 570, "Dota 2"), // app_id via field-9 fallback
            result_message(2, 0, "Zero Game"), // app_id 0: filtered out
            result_message(2, 220, "   "),    // blank name: filtered out
        ];
        for i in 0..9u64 {
            messages.push(result_message(2, 100_000 + i, &format!("Synthetic {i}")));
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/um/StoreQuery/SearchSuggestions/"))
            .and(header("referer", "https://store.steampowered.com/"))
            .and(query_param(
                "input_protobuf_encoded",
                "Eg0KB2VuZ2xpc2gaAklOGgZwb3J0YWwgBSoGgAEEgAEDMgUIAYABATgBQAFIAVgB",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(suggestions_body(&messages)))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        // Embedded metadata pins: 400 "Portal" drm false, 1900 drm true.
        let md = Metadata::load(dir.path());
        let http = reqwest::Client::new();
        let results = search_at(&http, &md, "portal", 10, &server.uri()).await;

        assert_eq!(results.len(), 10);
        assert_eq!(
            results[0],
            SearchResult {
                app_id: "400".to_string(),
                name: "Portal".to_string(),
                drm: false
            }
        );
        assert_eq!(
            results[1],
            SearchResult {
                app_id: "1900".to_string(),
                name: "Earth 2160".to_string(),
                drm: true
            }
        );
        assert_eq!(results[2].app_id, "570");
        assert_eq!(results[2].name, "Dota 2");
        assert_eq!(results[3].app_id, "100000");
        assert_eq!(results[3].name, "Synthetic 0");
        assert_eq!(results[9].name, "Synthetic 6");
        server.verify().await;
    }

    #[tokio::test]
    async fn numeric_query_resolves_direct_appid() {
        let server = MockServer::start().await;
        // Cache-hit path must not consult appdetails at all.
        Mock::given(method("GET"))
            .and(path("/api/appdetails"))
            .and(query_param("appids", "400"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "400": {"success": true, "data": {"name": "Wrong Name"}}
            })))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/appdetails"))
            .and(query_param("appids", "987654321"))
            .and(query_param("l", "en"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "987654321": {"success": true, "data": {"name": "Delisted Game"}}
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let dir = tempfile::tempdir().unwrap();
        let md = Metadata::load(dir.path());
        let hit = resolve_app_id_at(&http, &md, "400", &server.uri()).await;
        assert_eq!(
            hit,
            vec![SearchResult {
                app_id: "400".to_string(),
                name: "Portal".to_string(),
                drm: false
            }]
        );

        // Cache miss: leading zeros normalize (`str(int(query))`) before
        // the appdetails lookup, which the query_param matcher pins.
        let empty = Metadata::default();
        let miss = resolve_app_id_at(&http, &empty, "0987654321", &server.uri()).await;
        assert_eq!(
            miss,
            vec![SearchResult {
                app_id: "987654321".to_string(),
                name: "Delisted Game".to_string(),
                drm: false
            }]
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn non_numeric_or_long_query_skips_resolve() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/appdetails"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/um/StoreQuery/SearchSuggestions/"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let md = Metadata::default();
        for query in ["portal", "12345678901", "12a3", "", "   "] {
            let results = resolve_app_id_at(&http, &md, query, &server.uri()).await;
            assert!(results.is_empty(), "query {query:?} must not resolve");
        }
        // Blank suggestions queries are likewise short-circuited.
        let results = search_at(&http, &md, "   ", 10, &server.uri()).await;
        assert!(results.is_empty());
        server.verify().await;
    }

    #[tokio::test]
    async fn http_failure_yields_empty_not_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/um/StoreQuery/SearchSuggestions/"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let md = Metadata::default();
        let results = search_at(&http, &md, "portal", 10, &server.uri()).await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn warmup_issues_one_request_and_swallows_failure() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/um/StoreQuery/SearchSuggestions/"))
            .respond_with(ResponseTemplate::new(500))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        warmup_at(&http, &server.uri()).await;
        server.verify().await;
    }
}
