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
    Availability, KeyVerdict, LuaBundle, ProviderError, body_snippet, bundle_from_zip_bytes,
    is_digit_str,
};
use std::time::Duration;

const HUBCAP_BASE_URL: &str = "https://hubcapmanifest.com/api/v1";
/// `StoreApiClient(api_key, timeout=8.0)` default used by the key probe.
const CHECK_KEY_TIMEOUT: Duration = Duration::from_secs(8);
/// `_bridge_simple_check_hubcap` request timeout.
const AVAILABILITY_TIMEOUT: Duration = Duration::from_secs(12);
/// `download_to_tempfile(..., timeout=120)` for the manifest download.
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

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

    async fn check_key_at(&self, base: &str, key: &str) -> KeyVerdict {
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
            200 => match response.json::<serde_json::Value>().await {
                Err(_) => Availability::Current,
                Ok(data) => {
                    let Some(object) = data.as_object() else {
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
            },
            other => {
                tracing::debug!("hubcap status returned {other} for app {app_id}");
                Availability::Unknown
            }
        }
    }

    /// Download `GET /manifest/{app_id}` and unpack the zip bundle
    /// (`get_hubcap`'s download step; the Python `/user/stats`
    /// pre-flight collapses into the 401/403 → `KeyRejected` mapping
    /// here). 404 and any non-zip 200 body → `SourceEmpty`.
    pub async fn fetch_bundle(&self, key: &str, app_id: &str) -> Result<LuaBundle, ProviderError> {
        self.fetch_bundle_at(HUBCAP_BASE_URL, key, app_id).await
    }

    async fn fetch_bundle_at(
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
        let url = format!("{}/manifest/{app_id}", base.trim_end_matches('/'));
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
        match response.status().as_u16() {
            200 => {
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|err| ProviderError::Transport(err.to_string()))?;
                bundle_from_zip_bytes(&bytes)
            }
            401 | 403 => Err(ProviderError::KeyRejected),
            404 => Err(ProviderError::SourceEmpty),
            code => {
                let snippet = response
                    .bytes()
                    .await
                    .map(|bytes| body_snippet(&bytes))
                    .unwrap_or_default();
                Err(ProviderError::Transport(if snippet.is_empty() {
                    format!("hubcap manifest HTTP {code}")
                } else {
                    format!("hubcap manifest HTTP {code}: {snippet}")
                }))
            }
        }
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

    #[tokio::test]
    async fn hubcap_fetch_bundle_zip_shape() {
        let server = MockServer::start().await;
        let zip = zip_bytes(&[
            ("440.lua", LUA.as_bytes()),
            ("441_123456789.manifest", b"fake-manifest-bytes"),
            ("readme.txt", b"ignore me"),
        ]);
        Mock::given(method("GET"))
            .and(path("/api/v1/manifest/440"))
            .and(header("authorization", format!("Bearer {KEY}")))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(zip))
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
    async fn hubcap_fetch_bundle_errors() {
        // 404 (and HTML 200 pages, which Python maps to NOT_FOUND /
        // failure) -> SourceEmpty; 401 -> KeyRejected; 5xx -> Transport.
        let cases: &[(u16, &str, &str)] = &[
            (404, "missing", "source"),
            (401, "bad key", "key"),
            (500, "boom", "transport"),
        ];
        for (status, body, kind) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/v1/manifest/440"))
                .and(header("authorization", format!("Bearer {KEY}")))
                .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = HubcapClient { http: &http };
            let err = client
                .fetch_bundle_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
                .await
                .err()
                .expect("error status must fail");
            match *kind {
                "source" => assert!(matches!(err, ProviderError::SourceEmpty), "{err:?}"),
                "key" => assert!(matches!(err, ProviderError::KeyRejected), "{err:?}"),
                _ => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("500")),
                    "{err:?}"
                ),
            }
            server.verify().await;
        }

        // HTTP 200 HTML page instead of a zip (Hubcap catalog miss
        // shape in `get_hubcap`) -> SourceEmpty.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/manifest/440"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("<html><body>Page Not Found</body></html>"),
            )
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = HubcapClient { http: &http };
        let err = client
            .fetch_bundle_at(&format!("{}/api/v1", server.uri()), KEY, APP_ID)
            .await
            .err()
            .expect("HTML body must fail");
        assert!(matches!(err, ProviderError::SourceEmpty), "{err:?}");
        server.verify().await;
    }
}
