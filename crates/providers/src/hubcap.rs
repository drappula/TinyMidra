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

//! Hubcap Manifest API client. Port of the Hubcap paths in
//! `sff/network/store_browser.py` (key validation, `/status` freshness,
//! `/manifest` bundle download) and `sff/lua/endpoints.py`
//! (`get_hubcap`): `Authorization: Bearer <key>` on every request.

use crate::datasets::py_str_or;
use crate::{
    Availability, KeyVerdict, LuaBundle, MAX_BUNDLE_BYTES, MAX_JSON_BYTES, ProviderError,
    bundle_from_zip_bytes, is_digit_str, read_body_capped,
};
use std::time::Duration;

pub(crate) const HUBCAP_BASE_URL: &str = "https://hubcapmanifest.com/api/v1";
/// `StoreApiClient(api_key, timeout=8.0)` default used by the key probe.
const CHECK_KEY_TIMEOUT: Duration = Duration::from_secs(8);
/// `_bridge_simple_check_hubcap` request timeout.
const AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(12);
/// `download_to_tempfile(..., timeout=120)` for the manifest download.
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
/// `get_hubcap` stats pre-flight timeout (`timeout=15`).
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(15);

pub struct HubcapClient<'a> {
    pub http: &'a reqwest::Client,
}

impl HubcapClient<'_> {
    /// Validate a key against `GET /user/stats`, mirroring
    /// `StoreApiClient.test_api_key`: 200 → Ok, 401/403 → Rejected,
    /// 5xx → Unknown (server), any other status → Rejected (the
    /// Python fallthrough reads as "invalid"), transport failure →
    /// Unknown. A blank key is Rejected without a request.
    pub async fn check_key(&self, key: &str) -> KeyVerdict {
        self.check_key_at(HUBCAP_BASE_URL, key).await
    }

    pub(crate) async fn check_key_at(&self, base: &str, key: &str) -> KeyVerdict {
        let key = key.trim();
        if key.is_empty() {
            return KeyVerdict::Rejected;
        }
        let url = format!("{}/user/stats", base.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"))
            .header(reqwest::header::USER_AGENT, "NeoMidra/1.0")
            .timeout(CHECK_KEY_TIMEOUT)
            .send()
            .await;
        match response {
            Err(err) => {
                tracing::debug!("hubcap key test network error: {err}");
                KeyVerdict::Unknown
            }
            Ok(response) => match response.status().as_u16() {
                200 => KeyVerdict::Ok,
                401 | 403 => KeyVerdict::Rejected,
                500..=599 => {
                    tracing::debug!("hubcap key test got server error {}", response.status());
                    KeyVerdict::Unknown
                }
                _ => KeyVerdict::Rejected,
            },
        }
    }

    /// Freshness check via `GET /status/{app_id}`, mirroring
    /// `_bridge_simple_check_hubcap`: 404 → Missing, 401/403 and any
    /// other non-200/transport failure → Unknown, a 200 with an
    /// unparseable body → Current, otherwise the lowercased `status`
    /// text decides (missing-flavoured words → Missing, `outdated`
    /// → Outdated, anything else → Current).
    pub async fn availability(&self, key: &str, app_id: &str) -> Availability {
        self.availability_at(HUBCAP_BASE_URL, key, app_id).await
    }

    async fn availability_at(&self, base: &str, key: &str, app_id: &str) -> Availability {
        let key = key.trim();
        let app_id = app_id.trim();
        if key.is_empty() || !is_digit_str(app_id) {
            tracing::debug!(
                "hubcap availability skipped (key_empty={}, app_id={app_id:?})",
                key.is_empty()
            );
            return Availability::Unknown;
        }
        let url = format!("{}/status/{app_id}", base.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"))
            .timeout(AVAILABILITY_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("hubcap status request failed for app {app_id}: {err}");
                return Availability::Unknown;
            }
        };
        match response.status().as_u16() {
            404 => Availability::Missing,
            401 | 403 => {
                tracing::debug!("hubcap rejected the key on status check for app {app_id}");
                Availability::Unknown
            }
            200 => {
                let body = match read_body_capped(response, MAX_JSON_BYTES).await {
                    Ok(body) => body,
                    Err(err) => {
                        tracing::debug!(
                            "hubcap status for app {app_id} unreadable ({err}); assuming current"
                        );
                        return Availability::Current;
                    }
                };
                match serde_json::from_slice::<serde_json::Value>(&body) {
                    Err(err) => {
                        tracing::debug!(
                            "hubcap status for app {app_id} unparseable ({err}); assuming current"
                        );
                        Availability::Current
                    }
                    Ok(data) => {
                        let Some(object) = data.as_object() else {
                            tracing::debug!(
                                "hubcap status for app {app_id} is not a JSON object; verdict unknown"
                            );
                            return Availability::Unknown;
                        };
                        let status = py_str_or(object.get("status")).to_lowercase();
                        if ["not found", "missing", "unknown", "unavailable"]
                            .iter()
                            .any(|word| status.contains(word))
                        {
                            Availability::Missing
                        } else if status.contains("outdated") {
                            Availability::Outdated
                        } else {
                            Availability::Current
                        }
                    }
                }
            }
            other => {
                tracing::debug!("hubcap status returned {other} for app {app_id}");
                Availability::Unknown
            }
        }
    }

    /// Fetch a bundle exactly like `get_hubcap`: first the
    /// `GET /user/stats` pre-flight (15 s), then the manifest
    /// download. The pre-flight is the **only** dead-key signal:
    ///
    /// - stats 401 → [`ProviderError::KeyRejected`] (no download)
    /// - stats any other non-200 → [`ProviderError::Transport`]
    ///   carrying Python's `detail` text (or its generic
    ///   `Hubcap Manifest API returned HTTP {code}` line)
    /// - stats 200 with falsy `can_make_requests` → `Transport`
    ///   with Python's daily-limit message (no download)
    /// - stats transport failure → `Transport`
    ///
    /// The manifest download then follows `download_to_tempfile`
    /// semantics: **the HTTP status is ignored** and the body shape
    /// decides. A zip bundle unpacks as usual; an HTML page whose
    /// text mentions "page not found" is the catalog miss
    /// ([`ProviderError::SourceEmpty`]); every other non-bundle body
    /// (other HTML interstitials, JSON errors, lua-less zips) is a
    /// generic `Transport` failure.
    pub async fn fetch_bundle(&self, key: &str, app_id: &str) -> Result<LuaBundle, ProviderError> {
        self.fetch_bundle_at(HUBCAP_BASE_URL, key, app_id).await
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
                "hubcap: invalid app id {app_id:?}"
            )));
        }
        let base = base.trim_end_matches('/');
        self.preflight_stats(base, key).await?;

        let url = format!("{base}/manifest/{app_id}");
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"))
            .timeout(FETCH_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("hubcap manifest request failed for app {app_id}: {err}");
                return Err(ProviderError::Transport(err.to_string()));
            }
        };
        // Status deliberately ignored (see doc comment): the body
        // shape decides, exactly like `download_to_tempfile` +
        // `read_lua_from_zip` + the HTML detection in `get_hubcap`.
        let bytes = match read_body_capped(response, MAX_BUNDLE_BYTES).await {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::debug!("hubcap manifest body read failed for app {app_id}: {err}");
                return Err(ProviderError::Transport(err));
            }
        };
        match bundle_from_zip_bytes(&bytes) {
            Ok(bundle) => Ok(bundle),
            Err(ProviderError::Transport(message)) => {
                let decoded = String::from_utf8_lossy(&bytes);
                let lowered = decoded.to_lowercase();
                let stripped = lowered.trim_start();
                if stripped.starts_with("<!doctype") || stripped.starts_with("<html") {
                    if lowered.contains("page not found") || lowered.contains("page-not-found") {
                        tracing::debug!(
                            "hubcap: app {app_id} is not in the Hubcap database (HTML page-not-found shape)"
                        );
                        Err(ProviderError::SourceEmpty)
                    } else {
                        tracing::debug!(
                            "hubcap returned an HTML interstitial instead of a bundle for app {app_id}"
                        );
                        Err(ProviderError::Transport(
                            "hubcap returned an HTML page instead of a Lua zip \
                             (rate limit, Cloudflare challenge, or service down)"
                                .to_string(),
                        ))
                    }
                } else {
                    Err(ProviderError::Transport(message))
                }
            }
            Err(err) => Err(err),
        }
    }

    /// The `/user/stats` pre-flight from `get_hubcap`: 401 is the
    /// only dead-key signal; other failures and a falsy
    /// `can_make_requests` abort before any download.
    async fn preflight_stats(&self, base: &str, key: &str) -> Result<(), ProviderError> {
        use crate::datasets::{py_bool, py_str};
        let url = format!("{base}/user/stats");
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {key}"))
            .timeout(PREFLIGHT_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("hubcap stats pre-flight failed: {err}");
                return Err(ProviderError::Transport(err.to_string()));
            }
        };
        let code = response.status().as_u16();
        if code == 401 {
            tracing::debug!("hubcap stats pre-flight: key rejected (HTTP 401)");
            return Err(ProviderError::KeyRejected);
        }
        if code != 200 {
            tracing::debug!("hubcap stats pre-flight returned HTTP {code}");
            let bytes = match read_body_capped(response, MAX_JSON_BYTES).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::debug!("hubcap stats error body unreadable: {err}");
                    Vec::new()
                }
            };
            let detail = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|value| value.get("detail").cloned())
                .filter(|value| py_bool(value))
                .map(|value| py_str(&value));
            return Err(ProviderError::Transport(match detail {
                Some(detail) if !detail.is_empty() => {
                    let lower = detail.to_lowercase();
                    let hint = if lower.contains("discord") {
                        " You must be a member of the Hubcap Discord server to use this API. \
                         Join at: https://discord.gg/hubcap — then re-authenticate to get a valid key."
                    } else if lower.contains("state") {
                        " OAuth state error — your authentication session expired or was already used. \
                         Go to https://hubcapmanifest.com and log in again to get a fresh API key."
                    } else {
                        ""
                    };
                    format!("hubcap stats HTTP {code}: {detail}{hint}")
                }
                _ => format!("Hubcap Manifest API returned HTTP {code}"),
            }));
        }
        let body = match read_body_capped(response, MAX_JSON_BYTES).await {
            Ok(body) => body,
            Err(err) => {
                tracing::debug!("hubcap stats response unreadable: {err}");
                return Err(ProviderError::Transport(format!(
                    "hubcap stats unparseable: {err}"
                )));
            }
        };
        let data: serde_json::Value = match serde_json::from_slice(&body) {
            Ok(data) => data,
            Err(err) => {
                tracing::debug!("hubcap stats response unparseable: {err}");
                return Err(ProviderError::Transport(format!(
                    "hubcap stats unparseable: {err}"
                )));
            }
        };
        let Some(stats) = data.as_object() else {
            tracing::debug!("hubcap stats response is not a JSON object");
            return Err(ProviderError::Transport(
                "hubcap stats response is not an object".to_string(),
            ));
        };
        if !stats.get("can_make_requests").is_some_and(py_bool) {
            let usage = stats
                .get("daily_usage")
                .map(py_str)
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "None".to_string());
            let limit = stats
                .get("daily_limit")
                .map(py_str)
                .filter(|text| !text.is_empty())
                .unwrap_or_else(|| "None".to_string());
            tracing::debug!("hubcap daily request limit reached ({usage}/{limit})");
            return Err(ProviderError::Transport(format!(
                "Daily limit exceeded! You used {usage}/{limit}"
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderError;
    use std::io::Write;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY: &str = "smm_testkey";
    const APP_ID: &str = "440";
    // 64 hex chars decoding to 01 23 45 67 89 ab cd ef (x4).
    const DEPOT_KEY_HEX: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const LUA: &str = "-- Hubcap bundle\naddappid(440)\n\
        addappid(441,0,\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\")\n\
        addappid(442,0,\"short\")\n\
        addappid(443,0,\"0000000000000000000000000000000000000000000000000000000000000000\")\n\
        setManifestid(441,\"123456789\")\n";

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
        for (i, chunk) in out.chunks_mut(8).enumerate() {
            for (j, byte) in chunk.iter_mut().enumerate() {
                *byte = [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef][j];
            }
            let _ = i;
        }
        out
    }

    #[tokio::test]
    async fn hubcap_check_key_verdicts() {
        // Mirrors `StoreApiClient.test_api_key`: 200 -> ok, 401/403 ->
        // invalid, 5xx -> server (Unknown), anything else -> invalid,
        // transport failure -> network (Unknown).
        let cases: &[(u16, KeyVerdict)] = &[
            (200, KeyVerdict::Ok),
            (401, KeyVerdict::Rejected),
            (403, KeyVerdict::Rejected),
            (500, KeyVerdict::Unknown),
            (404, KeyVerdict::Rejected),
        ];
        for (status, expected) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/user/stats"))
                .and(header("authorization", format!("Bearer {KEY}")))
                .and(header("user-agent", "NeoMidra/1.0"))
                .respond_with(
                    ResponseTemplate::new(*status).set_body_json(serde_json::json!({
                        "daily_usage": 1, "daily_limit": 100, "can_make_requests": true
                    })),
                )
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = HubcapClient { http: &http };
            let verdict = client
                .check_key_at(&format!("{}/api/v1", server.uri()), KEY)
                .await;
            assert_eq!(verdict, *expected, "HTTP {status}");
            server.verify().await;
        }

        // Blank key is rejected without any HTTP (`validate_api_key`).
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = HubcapClient { http: &http };
        assert_eq!(
            client
                .check_key_at(&format!("{}/api/v1", server.uri()), "  ")
                .await,
            KeyVerdict::Rejected
        );
        server.verify().await;

        // Unreachable host -> Unknown, never Rejected.
        let http = reqwest::Client::new();
        let client = HubcapClient { http: &http };
        assert_eq!(
            client.check_key_at("http://127.0.0.1:9/api/v1", KEY).await,
            KeyVerdict::Unknown
        );
    }

    #[tokio::test]
    async fn hubcap_availability_mapping() {
        // Mirrors `_bridge_simple_check_hubcap`: 404 -> missing,
        // 401/403 -> unknown, other non-200 -> unknown, 200 unparseable
        // -> current, otherwise the `status` text decides.
        let cases: &[(u16, &str, Availability)] = &[
            (200, r#"{"status":"available"}"#, Availability::Current),
            (200, r#"{"status":"Outdated"}"#, Availability::Outdated),
            (200, r#"{"status":"Game not found"}"#, Availability::Missing),
            // Python treats the literal word "unknown" in the
            // status text as missing-flavoured too.
            (200, r#"{"status":"unknown"}"#, Availability::Missing),
            (200, "not json at all", Availability::Current),
            (404, r#"{"detail":"nope"}"#, Availability::Missing),
            (401, r#"{"detail":"bad key"}"#, Availability::Unknown),
            (500, "boom", Availability::Unknown),
        ];
        for (status, body, expected) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/status/440"))
                .and(header("authorization", format!("Bearer {KEY}")))
                .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = HubcapClient { http: &http };
            let verdict = client
                .availability_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
                .await;
            assert_eq!(verdict, *expected, "HTTP {status} body {body}");
            server.verify().await;
        }

        // Non-numeric app ids never reach the API.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = HubcapClient { http: &http };
        assert_eq!(
            client
                .availability_at(&format!("{}/api/v1", server.uri()), KEY, "abc")
                .await,
            Availability::Unknown
        );
        server.verify().await;
    }

    const STATS_OK: &str = r#"{"daily_usage":1,"daily_limit":100,"can_make_requests":true}"#;

    async fn mount_stats_ok(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api/v1/user/stats"))
            .and(header("authorization", format!("Bearer {KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_string(STATS_OK))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn hubcap_fetch_bundle_zip_shape() {
        let server = MockServer::start().await;
        mount_stats_ok(&server).await;
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("441_123456789.manifest", b"fake-manifest-bytes"),
            ("readme.txt", b"ignore me"),
        ]);
        Mock::given(method("GET"))
            .and(path("/api/v1/manifest/440"))
            .and(header("authorization", format!("Bearer {KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
            .expect(1)
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let client = HubcapClient { http: &http };
        let bundle = client
            .fetch_bundle_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
            .await
            .expect("zip bundle parses");

        assert_eq!(bundle.lua, LUA);
        assert_eq!(bundle.manifests.len(), 1);
        assert_eq!(bundle.manifests[0].name, "441_123456789.manifest");
        assert_eq!(bundle.manifests[0].bytes, b"fake-manifest-bytes");
        // Only the well-formed 64-hex key survives: the short key and
        // the all-zero key are skipped (`is_valid_key`).
        assert_eq!(bundle.depot_keys.len(), 1);
        assert_eq!(
            bundle.depot_keys.get("441"),
            Some(&expected_depot_key()),
            "key hex {DEPOT_KEY_HEX} decoded"
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn hubcap_fetch_bundle_preflight() {
        // The `/user/stats` pre-flight is the only dead-key signal:
        // stats 401 -> KeyRejected with NO manifest request; stats
        // 200 with can_make_requests=false -> Transport (daily
        // limit), no manifest request; stats 500 -> Transport
        // carrying the detail text, no manifest request.
        // (status, stats body, kind)
        let cases: &[(u16, &str, &str)] = &[
            (401, r#"{"detail":"bad key"}"#, "key"),
            (
                200,
                r#"{"daily_usage":100,"daily_limit":100,"can_make_requests":false}"#,
                "limit",
            ),
            (500, r#"{"detail":"hubcap is down"}"#, "detail500"),
            (
                403,
                r#"{"detail":"discord membership required"}"#,
                "detail403",
            ),
        ];
        for (status, body, kind) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/user/stats"))
                .and(header("authorization", format!("Bearer {KEY}")))
                .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/v1/manifest/440"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = HubcapClient { http: &http };
            let err = client
                .fetch_bundle_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
                .await
                .err()
                .expect("pre-flight failure must abort the fetch");
            match *kind {
                "key" => assert!(matches!(err, ProviderError::KeyRejected), "{err:?}"),
                "limit" => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("Daily limit exceeded! You used 100/100")),
                    "{err:?}"
                ),
                "detail500" => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("hubcap is down") && m.contains("500")),
                    "{err:?}"
                ),
                _ => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("discord membership required")),
                    "{err:?} (403 on stats must NOT be KeyRejected: only 401 is)"
                ),
            }
            server.verify().await;
        }
    }

    #[tokio::test]
    async fn hubcap_fetch_bundle_errors() {
        // After a good pre-flight the manifest download ignores the
        // HTTP status (`download_to_tempfile`): the body shape
        // decides. HTML "page not found" -> SourceEmpty (Python
        // NOT_FOUND); other HTML, JSON errors and lua-less zips ->
        // Transport (generic failure).
        let shaped: &[(u16, Vec<u8>, &str)] = &[
            (
                200,
                b"<html><body>Page Not Found</body></html>".to_vec(),
                "source",
            ),
            (
                200,
                b"<!DOCTYPE html><html><title>page-not-found</title></html>".to_vec(),
                "source",
            ),
            (
                200,
                b"<html><body>Just a moment... Cloudflare challenge</body></html>".to_vec(),
                "transport",
            ),
            (
                200,
                br#"{"detail":"manifest not generated yet"}"#.to_vec(),
                "transport",
            ),
            (
                404,
                zip_bytes(&[("441_123456789.manifest", b"lonely")]),
                "transport",
            ),
        ];
        for (status, body, kind) in shaped {
            let server = MockServer::start().await;
            mount_stats_ok(&server).await;
            Mock::given(method("GET"))
                .and(path("/api/v1/manifest/440"))
                .and(header("authorization", format!("Bearer {KEY}")))
                .respond_with(ResponseTemplate::new(*status).set_body_bytes(body.clone()))
                .expect(1)
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = HubcapClient { http: &http };
            let err = client
                .fetch_bundle_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
                .await
                .err()
                .expect("non-bundle body must fail");
            if *kind == "source" {
                assert!(matches!(err, ProviderError::SourceEmpty), "{err:?}");
            } else {
                assert!(
                    matches!(err, ProviderError::Transport(_)),
                    "expected Transport, got {err:?}"
                );
            }
            server.verify().await;
        }

        // A 404 status carrying a valid zip still succeeds: status
        // is ignored on this download, shape decides.
        let server = MockServer::start().await;
        mount_stats_ok(&server).await;
        Mock::given(method("GET"))
            .and(path("/api/v1/manifest/440"))
            .respond_with(
                ResponseTemplate::new(404)
                    .set_body_bytes(zip_bytes(&[("440.lua", LUA.as_bytes())])),
            )
            .expect(1)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = HubcapClient { http: &http };
        let bundle = client
            .fetch_bundle_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
            .await
            .expect("zip body shape wins over the 404 status");
        assert_eq!(bundle.lua, LUA);
        server.verify().await;
    }
}
