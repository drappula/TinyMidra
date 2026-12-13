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

//! DepotBox API client. Port of `get_depotbox` in
//! `sff/lua/endpoints.py` (`X-API-Key` header, plain-Lua
//! `/api/direct-lua` response starting with `--`) and the startup key
//! probe in `sff/gui/web_bridge.py` (`/api/direct-lua?appid=440`).
//!
//! Python has no DepotBox availability check (there is no
//! `simple_check_depotbox` bridge and no manifest-info endpoint):
//! [`DepotBoxClient::availability`] therefore always reports
//! [`Availability::Unknown`] and never touches the rate-limited
//! direct-lua endpoint just to ask.

use crate::{
    Availability, KeyVerdict, LuaBundle, ProviderError, body_snippet, bundle_from_lua_text,
    is_digit_str,
};
use std::time::Duration;

pub(crate) const DEPOTBOX_BASE_URL: &str = "https://depotbox.lol";
/// Startup probe timeout in `web_bridge.py` (`timeout=30`).
const CHECK_KEY_TIMEOUT: Duration = Duration::from_secs(30);
/// `get_depotbox` read timeout (`timeout=(10, 300)`).
const FETCH_TIMEOUT: Duration = Duration::from_secs(300);

pub struct DepotBoxClient<'a> {
    pub http: &'a reqwest::Client,
}

impl DepotBoxClient<'_> {
    /// Validate a key against `GET /api/direct-lua?appid=440`,
    /// mirroring `_probe_depotbox` in `web_bridge.py`: 200 or 404 →
    /// Ok (the endpoint answered, so the key works even when app 440
    /// is not in the catalog), 401/403 → Rejected, anything else or
    /// a transport failure → Unknown. A blank key is Rejected
    /// without a request.
    pub async fn check_key(&self, key: &str) -> KeyVerdict {
        self.check_key_at(DEPOTBOX_BASE_URL, key).await
    }

    pub(crate) async fn check_key_at(&self, base: &str, key: &str) -> KeyVerdict {
        let key = key.trim();
        if key.is_empty() {
            return KeyVerdict::Rejected;
        }
        let url = format!("{}/api/direct-lua", base.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .query(&[("appid", "440")])
            .header("X-API-Key", key)
            .timeout(CHECK_KEY_TIMEOUT)
            .send()
            .await;
        match response {
            Err(err) => {
                tracing::debug!("depotbox key probe failed: {err}");
                KeyVerdict::Unknown
            }
            Ok(response) => match response.status().as_u16() {
                200 | 404 => KeyVerdict::Ok,
                401 | 403 => KeyVerdict::Rejected,
                code => {
                    tracing::debug!("depotbox key probe got HTTP {code}; verdict unknown");
                    KeyVerdict::Unknown
                }
            },
        }
    }

    /// Python has no DepotBox availability check, so this always
    /// reports [`Availability::Unknown`] without any HTTP (see the
    /// module docs). The `*_at` twin exists only so tests can prove
    /// no request is made.
    pub async fn availability(&self, key: &str, app_id: &str) -> Availability {
        self.availability_at(DEPOTBOX_BASE_URL, key, app_id).await
    }

    async fn availability_at(&self, _base: &str, _key: &str, _app_id: &str) -> Availability {
        Availability::Unknown
    }

    /// Download `GET /api/direct-lua?appid={app_id}` and read the
    /// plain-Lua body, mirroring `get_depotbox`: 401 → `KeyRejected`,
    /// 404 → `SourceEmpty`, 403/429/other statuses → `Transport`.
    /// A 200 body whose trimmed text does not start with `--` is not
    /// a Lua file and is a generic `Transport` failure (Python
    /// returns `None`, not `NOT_FOUND`, for that shape). DepotBox bundles carry
    /// no manifest files (Python seeds missing pins from the free
    /// mirrors afterwards — that seeding belongs to the install
    /// layer, not this client).
    pub async fn fetch_bundle(&self, key: &str, app_id: &str) -> Result<LuaBundle, ProviderError> {
        self.fetch_bundle_at(DEPOTBOX_BASE_URL, key, app_id).await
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
                "depotbox: invalid app id {app_id:?}"
            )));
        }
        let url = format!("{}/api/direct-lua", base.trim_end_matches('/'));
        let response = self
            .http
            .get(&url)
            .query(&[("appid", app_id)])
            .header("X-API-Key", key)
            .timeout(FETCH_TIMEOUT)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!("depotbox request failed for app {app_id}: {err}");
                return Err(ProviderError::Transport(err.to_string()));
            }
        };
        match response.status().as_u16() {
            200 => {
                let bytes = match response.bytes().await {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        tracing::debug!("depotbox body read failed for app {app_id}: {err}");
                        return Err(ProviderError::Transport(err.to_string()));
                    }
                };
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let lua = text.trim().to_string();
                if lua.is_empty() || !lua.starts_with("--") {
                    tracing::debug!(
                        "depotbox response for app {app_id} is not lua: {}",
                        body_snippet(&bytes)
                    );
                    return Err(ProviderError::Transport(format!(
                        "depotbox: response doesn't look like a valid .lua file: {}",
                        body_snippet(&bytes)
                    )));
                }
                Ok(bundle_from_lua_text(lua))
            }
            401 => {
                tracing::debug!("depotbox download for app {app_id}: key rejected (HTTP 401)");
                Err(ProviderError::KeyRejected)
            }
            404 => {
                tracing::debug!("depotbox download for app {app_id}: not in catalog (HTTP 404)");
                Err(ProviderError::SourceEmpty)
            }
            code => {
                tracing::debug!("depotbox download for app {app_id} returned HTTP {code}");
                let snippet = response
                    .bytes()
                    .await
                    .map(|bytes| body_snippet(&bytes))
                    .unwrap_or_default();
                Err(ProviderError::Transport(if snippet.is_empty() {
                    format!("depotbox direct-lua HTTP {code}")
                } else {
                    format!("depotbox direct-lua HTTP {code}: {snippet}")
                }))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderError;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const KEY: &str = "depotbox_test_key_1234567890";
    const APP_ID: &str = "440";
    const LUA: &str = "-- DepotBox lua\naddappid(440)\n\
        addappid(441,0,\"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\")\n\
        addappid(442,0,\"short\")\n\
        setManifestid(441,\"111\")\n";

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
    async fn depotbox_check_key_verdicts() {
        // Mirrors `_probe_depotbox`: 200 or 404 -> ok (the endpoint
        // answered, so the key works even when app 440 is not in the
        // catalog), 401/403 -> rejected, everything else -> unknown.
        let cases: &[(u16, KeyVerdict)] = &[
            (200, KeyVerdict::Ok),
            (404, KeyVerdict::Ok),
            (401, KeyVerdict::Rejected),
            (403, KeyVerdict::Rejected),
            (500, KeyVerdict::Unknown),
            (429, KeyVerdict::Unknown),
        ];
        for (status, expected) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/direct-lua"))
                .and(query_param("appid", "440"))
                .and(header("x-api-key", KEY))
                .respond_with(ResponseTemplate::new(*status))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = DepotBoxClient { http: &http };
            assert_eq!(
                client.check_key_at(&server.uri(), KEY).await,
                *expected,
                "HTTP {status}"
            );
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
        let client = DepotBoxClient { http: &http };
        assert_eq!(
            client.check_key_at(&server.uri(), " ").await,
            KeyVerdict::Rejected
        );
        server.verify().await;

        // Unreachable host -> Unknown.
        let http = reqwest::Client::new();
        let client = DepotBoxClient { http: &http };
        assert_eq!(
            client.check_key_at("http://127.0.0.1:9", KEY).await,
            KeyVerdict::Unknown
        );
    }

    #[tokio::test]
    async fn depotbox_availability_is_unknown_without_http() {
        // No availability endpoint exists in Python, so the client
        // must not spend a rate-limited direct-lua request on it.
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let client = DepotBoxClient { http: &http };
        assert_eq!(
            client.availability_at(&server.uri(), KEY, APP_ID).await,
            Availability::Unknown
        );
        assert_eq!(
            client.availability(KEY, APP_ID).await,
            Availability::Unknown
        );
        server.verify().await;
    }

    #[tokio::test]
    async fn depotbox_fetch_bundle_lua_shape() {
        let server = MockServer::start().await;
        // Surrounding whitespace is stripped, mirroring
        // `resp.text.strip()` in `get_depotbox`.
        let body = format!("\n  {LUA}\n");
        Mock::given(method("GET"))
            .and(path("/api/direct-lua"))
            .and(query_param("appid", APP_ID))
            .and(header("x-api-key", KEY))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        let client = DepotBoxClient { http: &http };
        let bundle = client
            .fetch_bundle_at(&server.uri(), KEY, APP_ID)
            .await
            .expect("lua body parses");

        assert_eq!(bundle.lua, LUA.trim());
        assert!(bundle.manifests.is_empty());
        assert_eq!(bundle.depot_keys.len(), 1);
        assert_eq!(bundle.depot_keys.get("441"), Some(&expected_depot_key()));
        server.verify().await;
    }

    #[tokio::test]
    async fn depotbox_fetch_bundle_errors() {
        // 401 -> KeyRejected (Python marks the key dead), 404 ->
        // SourceEmpty ("no depot keys"), 403/429/other -> Transport.
        // A 200 body that is not `--`-prefixed Lua -> Transport
        // (Python returns None there, not NOT_FOUND).
        let cases: &[(u16, &str, &str)] = &[
            (401, "bad key", "key"),
            (404, "no depot keys", "source"),
            (403, "plan required", "transport403"),
            (429, "slow down", "transport429"),
        ];
        for (status, body, kind) in cases {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/direct-lua"))
                .and(query_param("appid", APP_ID))
                .and(header("x-api-key", KEY))
                .respond_with(ResponseTemplate::new(*status).set_body_string(*body))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = DepotBoxClient { http: &http };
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
                    "{err:?}"
                ),
                _ => assert!(
                    matches!(&err, ProviderError::Transport(m) if m.contains("429")),
                    "{err:?}"
                ),
            }
            server.verify().await;
        }

        for body in ["addappid(440)\n", ""] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/direct-lua"))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let client = DepotBoxClient { http: &http };
            let err = client
                .fetch_bundle_at(&server.uri(), KEY, APP_ID)
                .await
                .err()
                .expect("non-lua body must fail");
            assert!(
                matches!(err, ProviderError::Transport(_)),
                "non-lua 200 body is a generic failure, got {err:?}"
            );
            server.verify().await;
        }
    }
}
