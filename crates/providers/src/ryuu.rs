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

//! Ryuu API client. Port of the Ryuu paths in `sff/lua/endpoints.py`
//! (`_ryuu_download`: `X-Auth-Key` header, zip bundle) and
//! `sff/network/ryuu_availability.py` (manifest-info freshness), plus
//! the key probes in `sff/gui/web_bridge.py` /
//! `sff/gui/bridges/misc_bridge.py` (`/requestupdate?appid=440`).

use crate::datasets::{py_bool, py_str, py_str_or};
use crate::{
    Availability, KeyVerdict, LuaBundle, MAX_BUNDLE_BYTES, MAX_JSON_BYTES, ProviderError,
    body_snippet, bundle_from_zip_bytes, is_digit_str, read_body_capped,
};
use std::sync::OnceLock;
use std::time::Duration;

/// Dedicated client for requests carrying `X-Auth-Key`: never follows
/// redirects, so a 3xx cannot forward the key to another host.
fn authenticated_http() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("static Ryuu HTTP client configuration is valid")
        })
        .clone()
}

pub(crate) const RYUU_BASE_URL: &str = "https://generator.ryuu.lol";
/// Startup probe timeout in `web_bridge.py` (`timeout=30`).
const CHECK_KEY_TIMEOUT: Duration = Duration::from_secs(30);
/// `_bridge_simple_check_ryuu` request timeout.
const AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(12);
/// `_ryuu_download` generation deadline (`bounded_get(..., timeout=600)`).
const FETCH_TIMEOUT: Duration = Duration::from_secs(600);

pub struct RyuuClient<'a> {
    pub http: &'a reqwest::Client,
}

impl RyuuClient<'_> {
    /// Validate a key against `GET /requestupdate?appid=440`,
    /// mirroring the startup probe in `web_bridge.py`: 200 → Ok,
    /// 401/403 (or any body mentioning "key") → Rejected, anything
    /// else or a transport failure → Unknown. A blank key is
    /// Rejected without a request.
    pub async fn check_key(&self, key: &str) -> KeyVerdict {
        self.check_key_at(RYUU_BASE_URL, key).await
    }

    pub(crate) async fn check_key_at(&self, base: &str, key: &str) -> KeyVerdict {
        let key = key.trim();
        if key.is_empty() {
            return KeyVerdict::Rejected;
        }
        let url = format!("{}/requestupdate", base.trim_end_matches('/'));
        let response = authenticated_http()
            .get(&url)
            .query(&[("appid", "440")])
            .header("X-Auth-Key", key)
            .timeout(CHECK_KEY_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("ryuu key probe failed: {err}");
                return KeyVerdict::Unknown;
            }
        };
        let status = response.status().as_u16();
        let verdict = match status {
            200 => KeyVerdict::Ok,
            401 | 403 => KeyVerdict::Rejected,
            _ => {
                let text = match read_body_capped(response, MAX_JSON_BYTES).await {
                    Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                    Err(err) => {
                        tracing::debug!("ryuu key probe body unreadable: {err}");
                        String::new()
                    }
                };
                if text.to_lowercase().contains("key") {
                    KeyVerdict::Rejected
                } else {
                    KeyVerdict::Unknown
                }
            }
        };
        tracing::debug!("ryuu key probe status {status}: {verdict:?}");
        verdict
    }

    /// Freshness check via the unauthenticated
    /// `GET /manifestinfo/{app_id}`, mirroring
    /// `_bridge_simple_check_ryuu`: any failure (including non-200)
    /// → Unknown; a 200 body is classified by
    /// [`evaluate_manifest_info`]. The key argument is accepted for
    /// interface symmetry but never sent — Python sends no
    /// credentials on this endpoint.
    pub async fn availability(&self, key: &str, app_id: &str) -> Availability {
        self.availability_at(RYUU_BASE_URL, key, app_id).await
    }

    async fn availability_at(&self, base: &str, _key: &str, app_id: &str) -> Availability {
        let app_id = app_id.trim();
        if !is_digit_str(app_id) {
            tracing::debug!("ryuu availability skipped: invalid app id {app_id:?}");
            return Availability::Unknown;
        }
        let url = format!("{}/manifestinfo/{app_id}", base.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .timeout(AVAILABILITY_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("ryuu manifest info request failed for app {app_id}: {err}");
                return Availability::Unknown;
            }
        };
        if response.status().as_u16() != 200 {
            tracing::debug!(
                "ryuu manifest info returned {} for app {app_id}",
                response.status()
            );
            return Availability::Unknown;
        }
        let body = match read_body_capped(response, MAX_JSON_BYTES).await {
            Ok(body) => body,
            Err(err) => {
                tracing::debug!("ryuu manifest info for app {app_id} unreadable: {err}");
                return Availability::Unknown;
            }
        };
        match serde_json::from_slice::<serde_json::Value>(&body) {
            Ok(data) => {
                let verdict = evaluate_manifest_info(&data);
                tracing::debug!("ryuu manifest info verdict for app {app_id}: {verdict:?}");
                verdict
            }
            Err(err) => {
                tracing::debug!("ryuu manifest info for app {app_id} unparseable: {err}");
                Availability::Unknown
            }
        }
    }

    /// Download `GET /api/download/{app_id}` (default branch/file
    /// type, so no query params — `_ryuu_download`) and unpack the
    /// zip bundle. 404 → `SourceEmpty` (Python's `NOT_FOUND`),
    /// 401 → `KeyRejected` only; 403 and every other non-200 →
    /// `Transport`.
    pub async fn fetch_bundle(&self, key: &str, app_id: &str) -> Result<LuaBundle, ProviderError> {
        self.fetch_bundle_at(RYUU_BASE_URL, key, app_id).await
    }

    pub(crate) async fn fetch_bundle_at(
        &self,
        base: &str,
        key: &str,
        app_id: &str,
    ) -> Result<LuaBundle, ProviderError> {
        let key = key.trim();
        if key.is_empty() {
            return Err(ProviderError::KeyRejected);
        }
        let app_id = app_id.trim();
        if !is_digit_str(app_id) {
            return Err(ProviderError::Transport(format!(
                "ryuu: invalid app id {app_id:?}"
            )));
        }
        let url = format!("{}/api/download/{app_id}", base.trim_end_matches('/'));
        let response = authenticated_http()
            .get(&url)
            .header("X-Auth-Key", key)
            .timeout(FETCH_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("ryuu download request failed for app {app_id}: {err}");
                return Err(ProviderError::Transport(err.to_string()));
            }
        };
        match response.status().as_u16() {
            200 => {
                let bytes = match read_body_capped(response, MAX_BUNDLE_BYTES).await {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        tracing::debug!("ryuu download body read failed for app {app_id}: {err}");
                        return Err(ProviderError::Transport(err));
                    }
                };
                bundle_from_zip_bytes(&bytes)
            }
            401 => {
                tracing::debug!("ryuu download for app {app_id}: key rejected (HTTP 401)");
                Err(ProviderError::KeyRejected)
            }
            404 => {
                tracing::debug!("ryuu download for app {app_id}: not in catalog (HTTP 404)");
                Err(ProviderError::SourceEmpty)
            }
            code => {
                tracing::debug!("ryuu download for app {app_id} returned HTTP {code}");
                let snippet = read_body_capped(response, MAX_JSON_BYTES)
                    .await
                    .map(|bytes| body_snippet(&bytes))
                    .unwrap_or_default();
                Err(ProviderError::Transport(if snippet.is_empty() {
                    format!("ryuu download HTTP {code}")
                } else {
                    format!("ryuu download HTTP {code}: {snippet}")
                }))
            }
        }
    }
}

/// Transliteration of `evaluate_manifest_info` in
/// `sff/network/ryuu_availability.py`: classify a manifestinfo
/// payload as current/outdated/missing/unknown. A stored manifest
/// is outdated when its ID differs from the one Ryuu reports for
/// that depot.
fn evaluate_manifest_info(data: &serde_json::Value) -> Availability {
    use serde_json::Value;

    let Some(top) = data.as_object() else {
        return Availability::Unknown;
    };
    if top.is_empty() {
        return Availability::Unknown;
    }
    if top.get("status").and_then(Value::as_str) == Some("warming") {
        return Availability::Unknown;
    }
    let branches_value = top.get("branch_manifests");
    let has_error = top.get("error").is_some_and(py_bool);
    let has_branches = branches_value.is_some_and(py_bool);
    if has_error && !has_branches {
        return Availability::Unknown;
    }

    let Some(branches) = branches_value.and_then(Value::as_object) else {
        return Availability::Missing;
    };
    if branches.is_empty() {
        return Availability::Missing;
    }

    let mut branch = py_str_or(top.get("default_branch"));
    if branch.is_empty() {
        branch = "public".to_string();
    }
    if !branches.contains_key(&branch) {
        // Python: `next(iter(branches))` — first key in insertion
        // order. The providers crate enables serde_json's
        // `preserve_order` feature, so `Map` iteration matches.
        branch = branches.keys().next().expect("non-empty").clone();
    }

    let empty_info = serde_json::Map::new();
    let info: &serde_json::Map<String, Value> = match branches.get(&branch) {
        Some(value) if py_bool(value) => match value {
            Value::Object(object) => object,
            // Python would raise on `.get` here and the bridge
            // reports unknown; a truthy non-object branch payload
            // is garbage either way.
            _ => return Availability::Unknown,
        },
        _ => &empty_info,
    };

    let empty_depots = serde_json::Map::new();
    let depots: &serde_json::Map<String, Value> = match info.get("depots").filter(|v| py_bool(v)) {
        None => &empty_depots,
        Some(Value::Object(object)) => object,
        Some(_) => return Availability::Unknown,
    };
    let empty_files: Vec<Value> = Vec::new();
    let files: &Vec<Value> = match info.get("files").filter(|v| py_bool(v)) {
        None => &empty_files,
        Some(Value::Array(array)) => array,
        Some(_) => return Availability::Unknown,
    };
    // Python checks `files` emptiness after the type guards; falsy
    // non-list values (e.g. `0`) already collapsed to [] above via
    // `or []`, matching `info.get("files") or []`.
    if files.is_empty() {
        return Availability::Missing;
    }

    for filename in files {
        let name = py_str(filename);
        let Some((depot_id, manifest_id)) = parse_manifest_filename(&name) else {
            continue;
        };
        if let Some(latest) = depots.get(depot_id) {
            // Python: `if latest is not None and str(latest) != …`
            // — a JSON null latest reads as absent, never outdated.
            if !latest.is_null() && py_str(latest) != manifest_id {
                return Availability::Outdated;
            }
        }
    }
    Availability::Current
}

/// `<depot>_<gid>.manifest` with both halves digit strings
/// (`^(\d+)_(\d+)\.manifest$` in Python).
fn parse_manifest_filename(name: &str) -> Option<(&str, &str)> {
    let stem = name.strip_suffix(".manifest")?;
    let (depot_id, manifest_id) = stem.split_once('_')?;
    if is_digit_str(depot_id) && is_digit_str(manifest_id) {
        Some((depot_id, manifest_id))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderError;
    use std::io::Write;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY: &str = "ryuu_test_key";
    const APP_ID: &str = "440";
    const LUA: &str = "-- Ryuu bundle\naddappid(440)\n\
        addappid(441,0,\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\")\n\
        addappid(442,0,\"short\")\n\
        setManifestid(441,\"111\")\n";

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

    fn expected_depot_key() -> [u8; 32] {
        let mut out = [0u8; 32];
        for chunk in out.chunks_mut(8) {
            for (j, byte) in chunk.iter_mut().enumerate() {
                *byte = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef][j];
            }
        }
        out
    }

    #[tokio::test]
    async fn ryuu_check_key_verdicts() {
        // Mirrors the startup probe in `web_bridge.py`: 200 -> ok;
        // 401/403, or any body mentioning "key", -> rejected (unknown
        // must never blame the key, so 5xx junk stays unknown).
        let cases: &[(u16, &str, KeyVerdict)] = &[
            (200, "ok", KeyVerdict::Ok),
            (401, "unauthorized", KeyVerdict::Rejected),
            (403, "forbidden", KeyVerdict::Rejected),
            (400, "invalid API key", KeyVerdict::Rejected),
            (500, "boom", KeyVerdict::Unknown),
        ];
        for (status, body, expected) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/requestupdate"))
                .and(query_param("appid", "440"))
                .and(header("x-auth-key", KEY))
                .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = RyuuClient { http: &http };
            let verdict = client.check_key_at(&server.uri(), KEY).await;
            assert_eq!(verdict, *expected, "HTTP {status} body {body}");
            server.verify().await;
        }

        // Blank keys are rejected without any HTTP.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        assert_eq!(
            client.check_key_at(&server.uri(), " ").await,
            KeyVerdict::Rejected
        );
        server.verify().await;

        // Unreachable host -> Unknown.
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        assert_eq!(
            client.check_key_at("http://127.0.0.1:9", KEY).await,
            KeyVerdict::Unknown
        );
    }

    #[tokio::test]
    async fn ryuu_availability_mapping() {
        // `evaluate_manifest_info` shapes from
        // `sff/network/ryuu_availability.py`, fetched from the
        // unauthenticated `/manifestinfo/{app}` endpoint: non-200
        // (including 404) and unparseable bodies read as Unknown.
        let current = r#"{"default_branch":"public","branch_manifests":{"public":{"depots":{"441":"111"},"files":["441_111.manifest"]}}}"#;
        let outdated = r#"{"default_branch":"public","branch_manifests":{"public":{"depots":{"441":"222"},"files":["441_111.manifest"]}}}"#;
        let cases: &[(u16, &str, Availability)] = &[
            (200, current, Availability::Current),
            (200, outdated, Availability::Outdated),
            (200, r#"{"branch_manifests":{}}"#, Availability::Missing),
            (
                200,
                r#"{"branch_manifests":{"public":{"depots":{},"files":[]}}}"#,
                Availability::Missing,
            ),
            (
                200,
                r#"{"status":"warming","branch_manifests":{"public":{"depots":{"441":"111"},"files":["441_111.manifest"]}}}"#,
                Availability::Unknown,
            ),
            (200, r#"{"error":"boom"}"#, Availability::Unknown),
            // An error alongside usable branch data is ignored
            // (Python: `error and not branch_manifests`).
            (
                200,
                r#"{"error":"stale","branch_manifests":{"public":{"depots":{"441":"111"},"files":["441_111.manifest"]}}}"#,
                Availability::Current,
            ),
            (200, "garbage", Availability::Unknown),
            // A null latest reads as absent (Python `latest is not
            // None`), so the file is current, not outdated.
            (
                200,
                r#"{"branch_manifests":{"public":{"depots":{"441":null},"files":["441_111.manifest"]}}}"#,
                Availability::Current,
            ),
            (404, "{}", Availability::Unknown),
        ];
        for (status, body, expected) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/manifestinfo/440"))
                .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = RyuuClient { http: &http };
            let verdict = client.availability_at(&server.uri(), KEY, APP_ID).await;
            assert_eq!(verdict, *expected, "HTTP {status} body {body}");

            // Python's manifestinfo call sends no credentials at all.
            let requests = server.received_requests().await.expect("request recorded");
            assert_eq!(requests.len(), 1);
            assert!(
                requests[0].headers.get("x-auth-key").is_none(),
                "manifestinfo must not send X-Auth-Key"
            );
            server.verify().await;
        }

        // A missing/unknown default branch falls back to the first
        // branch the payload carries.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/manifestinfo/440"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"default_branch":"nope","branch_manifests":{"beta":{"depots":{"441":"111"},"files":["441_111.manifest"]}}}"#,
            ))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        assert_eq!(
            client.availability_at(&server.uri(), KEY, APP_ID).await,
            Availability::Current
        );
        server.verify().await;

        // The fallback is the first branch in *insertion* order
        // (Python `next(iter(branches))`), not alphabetical: "zeta"
        // (inserted first, outdated) must win over "alpha".
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/manifestinfo/440"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"{"default_branch":"nope","branch_manifests":{"zeta":{"depots":{"441":"222"},"files":["441_111.manifest"]},"alpha":{"depots":{"441":"111"},"files":["441_111.manifest"]}}}"#,
            ))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        assert_eq!(
            client.availability_at(&server.uri(), KEY, APP_ID).await,
            Availability::Outdated,
            "fallback must pick the insertion-first branch (zeta)"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn ryuu_availability_rejects_oversize_body() {
        // A valid manifestinfo payload padded past the small JSON body
        // cap must not be parsed/allocated unbounded; it degrades to
        // Unknown like any other unreadable body.
        let current = r#"{"branch_manifests":{"public":{"depots":{"441":"111"},"files":["441_111.manifest"]}}}"#;
        let body = format!("{current}{}", " ".repeat(2 * 1024 * 1024));
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/manifestinfo/440"))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        assert_eq!(
            client.availability_at(&server.uri(), KEY, APP_ID).await,
            Availability::Unknown
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn authenticated_requests_do_not_follow_redirects() {
        let sink = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_string("leaked"))
            .expect(0)
            .mount(&sink)
            .await;

        let server = MockServer::start().await;
        let target = format!("{}/steal", sink.uri());
        Mock::given(method("GET"))
            .and(path("/requestupdate"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", target.clone()))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/download/440"))
            .respond_with(ResponseTemplate::new(302).insert_header("Location", target))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        assert_eq!(
            client.check_key_at(&server.uri(), KEY).await,
            KeyVerdict::Unknown
        );
        let err = match client.fetch_bundle_at(&server.uri(), KEY, APP_ID).await {
            Err(err) => err,
            Ok(_) => panic!("redirect must not yield a bundle"),
        };
        assert!(
            matches!(err, ProviderError::Transport(_)),
            "redirect must be a transport failure, got {err:?}"
        );
        sink.verify().await;
    }

    #[tokio::test]
    async fn ryuu_fetch_bundle_zip_shape() {
        let server = MockServer::start().await;
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("441_111.manifest", b"ryuu-manifest-bytes"),
        ]);
        Mock::given(method("GET"))
            .and(path("/api/download/440"))
            .and(header("x-auth-key", KEY))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        let bundle = client
            .fetch_bundle_at(&server.uri(), KEY, APP_ID)
            .await
            .expect("zip bundle parses");

        assert_eq!(bundle.lua, LUA);
        assert_eq!(bundle.manifests.len(), 1);
        assert_eq!(bundle.manifests[0].name, "441_111.manifest");
        assert_eq!(bundle.manifests[0].bytes, b"ryuu-manifest-bytes");
        assert_eq!(bundle.depot_keys.len(), 1);
        assert_eq!(bundle.depot_keys.get("441"), Some(&expected_depot_key()));
        server.verify().await;
    }

    #[tokio::test]
    async fn ryuu_fetch_bundle_errors() {
        // 404 is Ryuu's catalog miss (NOT_FOUND in Python) ->
        // SourceEmpty; 401 -> KeyRejected only; 403 and 5xx ->
        // Transport; a zip without any .lua member -> Transport
        // (generic failure, not a catalog miss).
        let cases: &[(u16, &str)] = &[
            (404, "source"),
            (401, "key"),
            (403, "transport403"),
            (500, "transport500"),
        ];
        for (status, kind) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/download/440"))
                .and(header("x-auth-key", KEY))
                .respond_with(ResponseTemplate::new(*status).set_body_string("oops"))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = RyuuClient { http: &http };
            let err = client
                .fetch_bundle_at(&server.uri(), KEY, APP_ID)
                .await
                .err()
                .expect("error status must fail");
            match *kind {
                "source" => assert!(matches!(err, ProviderError::SourceEmpty), "{err:?}"),
                "key" => assert!(matches!(err, ProviderError::KeyRejected), "{err:?}"),
                "transport403" => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("403")),
                    "{err:?} (403 must not be KeyRejected)"
                ),
                _ => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("500")),
                    "{err:?}"
                ),
            }
            server.verify().await;
        }

        let server = MockServer::start().await;
        let zip = zip_bytes(&[("441_111.manifest", b"lonely-manifest")]);
        Mock::given(method("GET"))
            .and(path("/api/download/440"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        let err = client
            .fetch_bundle_at(&server.uri(), KEY, APP_ID)
            .await
            .err()
            .expect("lua-less zip must fail");
        assert!(
            matches!(err, ProviderError::Transport(_)),
            "lua-less zip is a generic failure, got {err:?}"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn ryuu_fetch_bundle_oversize_and_too_many_members_are_transport() {
        // `identity.py` bounds: a member over the 64 MiB expanded
        // cap, or more than 4096 members, rejects the whole bundle
        // as a generic Transport failure.
        let big = vec![0u8; 64 * 1024 * 1024 + 1];
        let zip = zip_bytes(&[("440.lua", LUA.as_bytes()), ("441_111.manifest", &big)]);
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/download/440"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        let err = client
            .fetch_bundle_at(&server.uri(), KEY, APP_ID)
            .await
            .err()
            .expect("oversize member must reject the bundle");
        assert!(
            matches!(&err, ProviderError::Transport(m) if m.contains("too large")),
            "{err:?}"
        );
        server.verify().await;

        let mut buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file("440.lua", options).unwrap();
            writer.write_all(LUA.as_bytes()).unwrap();
            for i in 0..4096 {
                writer
                    .start_file(format!("filler{i}.txt"), options)
                    .unwrap();
                writer.write_all(b"x").unwrap();
            }
            writer.finish().unwrap();
        }
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/download/440"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(buf))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = RyuuClient { http: &http };
        let err = client
            .fetch_bundle_at(&server.uri(), KEY, APP_ID)
            .await
            .err()
            .expect("4097 members must reject the bundle");
        assert!(
            matches!(&err, ProviderError::Transport(m) if m.contains("members")),
            "{err:?}"
        );
        server.verify().await;
    }
}
