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

//! Startup provider key probe: flag semantics of
//! `_check_provider_keys_startup` in `sff/gui/web_bridge.py` (the part
//! scheduled ~3 s after launch), minus the blocking dialog — the app
//! turns the returned outcomes into a notice (Task 27).
//!
//! The probes run serially in Hubcap → Ryuu → DepotBox order, as in
//! Python, so the app never fires three requests at once. Only a
//! definite verdict moves a `*_key_dead` flag: `Ok` clears it,
//! `Rejected` sets it, and `Unknown` (network/server failure) leaves
//! it exactly as it was, so a hiccup can neither disable a working
//! key nor re-enable a dead one. Providers without a configured key
//! are skipped without any HTTP, as is a manually disabled Hubcap
//! (`hubcap_disabled`, Python's `_hubcap_unavailable`).

use crate::depotbox::{DEPOTBOX_BASE_URL, DepotBoxClient};
use crate::hubcap::{HUBCAP_BASE_URL, HubcapClient};
use crate::ryuu::{RYUU_BASE_URL, RyuuClient};
use crate::{KeyVerdict, ProviderKind};
use neomidra_core::settings::{Settings, keys};

/// One definite probe result: `dead` is true exactly when this probe
/// definitely rejected the provider's key (and set its `*_key_dead`
/// flag). `Unknown` verdicts produce no outcome at all, mirroring
/// Python's dead-name list, which only definite rejections feed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProbeOutcome {
    pub provider: ProviderKind,
    pub dead: bool,
}

/// Probe every configured provider key once, updating the
/// `*_key_dead` flags in `settings` (saved once at the end when a
/// definite verdict changed anything) and returning one
/// [`ProbeOutcome`] per definite verdict, in probe order.
pub async fn probe_keys(
    settings: &mut Settings,
    hubcap: &HubcapClient<'_>,
    ryuu: &RyuuClient<'_>,
    depotbox: &DepotBoxClient<'_>,
) -> Vec<ProbeOutcome> {
    probe_keys_at(
        settings,
        hubcap,
        ryuu,
        depotbox,
        HUBCAP_BASE_URL,
        RYUU_BASE_URL,
        DEPOTBOX_BASE_URL,
    )
    .await
}

/// [`probe_keys`] against explicit base URLs (the `*_at` test seam
/// the provider-client tests use, so wiremock servers can stand in
/// for the real endpoints).
pub(crate) async fn probe_keys_at(
    settings: &mut Settings,
    hubcap: &HubcapClient<'_>,
    ryuu: &RyuuClient<'_>,
    depotbox: &DepotBoxClient<'_>,
    hubcap_base: &str,
    ryuu_base: &str,
    depotbox_base: &str,
) -> Vec<ProbeOutcome> {
    let mut outcomes = Vec::new();
    let mut changed = false;

    if settings.get_bool(keys::HUBCAP_DISABLED, false) {
        tracing::debug!("probe: Hubcap disabled by user; skipping key probe");
    } else if let Some(key) = configured_key(settings.get_secret(keys::MORRENUS_KEY)) {
        let verdict = hubcap.check_key_at(hubcap_base, &key).await;
        changed |= apply_verdict(
            settings,
            ProviderKind::Hubcap,
            keys::HUBCAP_KEY_DEAD,
            verdict,
            &mut outcomes,
        );
    } else {
        tracing::debug!("probe: no Hubcap key configured; skipping key probe");
    }
    if let Some(key) = configured_key(settings.ryuu_key()) {
        let verdict = ryuu.check_key_at(ryuu_base, &key).await;
        changed |= apply_verdict(
            settings,
            ProviderKind::Ryuu,
            keys::RYUU_KEY_DEAD,
            verdict,
            &mut outcomes,
        );
    } else {
        tracing::debug!("probe: no Ryuu key configured; skipping key probe");
    }
    if let Some(key) = configured_key(settings.get_secret(keys::DEPOTBOX_KEY)) {
        let verdict = depotbox.check_key_at(depotbox_base, &key).await;
        changed |= apply_verdict(
            settings,
            ProviderKind::DepotBox,
            keys::DEPOTBOX_KEY_DEAD,
            verdict,
            &mut outcomes,
        );
    } else {
        tracing::debug!("probe: no DepotBox key configured; skipping key probe");
    }

    if changed {
        // Python's `_set_provider_key_dead` swallows persistence
        // failures (debug log); the in-memory flags and outcomes
        // still stand for this session.
        if let Err(err) = settings.save() {
            tracing::warn!("failed to save settings after key probe: {err}");
        }
    }
    outcomes
}

/// A configured key, trimmed the way Python's startup `_get` strips
/// what it reads: absent or whitespace-only means "no job".
fn configured_key(key: Option<String>) -> Option<String> {
    key.map(|key| key.trim().to_owned())
        .filter(|key| !key.is_empty())
}

/// Apply one verdict to its `*_key_dead` flag and outcome list.
/// Returns whether the flag write changed anything worth saving: a
/// dead-state flip, or a definite verdict materialising the flag
/// (Python writes the flag explicitly on every definite verdict).
/// `Unknown` writes nothing and records no outcome.
fn apply_verdict(
    settings: &mut Settings,
    provider: ProviderKind,
    dead_key: &str,
    verdict: KeyVerdict,
    outcomes: &mut Vec<ProbeOutcome>,
) -> bool {
    tracing::debug!("startup provider key probe {provider:?}: {verdict:?}");
    let dead = match verdict {
        KeyVerdict::Ok => false,
        KeyVerdict::Rejected => true,
        KeyVerdict::Unknown => return false,
    };
    let was_dead = settings.is_key_dead(dead_key);
    let was_present = settings.raw_get(dead_key).is_some();
    settings.set_bool(dead_key, dead);
    outcomes.push(ProbeOutcome { provider, dead });
    was_dead != dead || !was_present
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::depotbox::DepotBoxClient;
    use crate::hubcap::HubcapClient;
    use crate::ryuu::RyuuClient;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use neomidra_core::settings::keys;
    use std::path::Path;
    use std::sync::Once;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const HUBCAP_KEY: &str = "hubcap-test-key";
    const RYUU_KEY: &str = "ryuu-test-key";
    const DEPOTBOX_KEY: &str = "depotbox-test-key";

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

    async fn mount_probe_mocks(server: &MockServer) {
        // Hubcap definitely rejects its key, Ryuu cannot answer
        // definitively (500 with a "key"-free body), DepotBox accepts.
        Mock::given(method("GET"))
            .and(path("/api/v1/user/stats"))
            .and(header("authorization", format!("Bearer {HUBCAP_KEY}")))
            .respond_with(ResponseTemplate::new(401).set_body_string("{}"))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/requestupdate"))
            .and(query_param("appid", "440"))
            .and(header("x-auth-key", RYUU_KEY))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/direct-lua"))
            .and(query_param("appid", "440"))
            .and(header("x-api-key", DEPOTBOX_KEY))
            .respond_with(ResponseTemplate::new(200).set_body_string("-- lua"))
            .expect(1)
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn probe_sets_dead_only_on_definite_rejection() {
        // Hubcap 401 -> dead flag set + dead outcome; Ryuu 500
        // (Unknown) -> flag untouched in both pre-seed states and no
        // outcome; DepotBox 200 -> pre-seeded dead flag cleared.
        for ryuu_preseeded_dead in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = test_settings(dir.path());
            settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
            settings.set_secret(keys::RYUU_API_KEY, RYUU_KEY);
            settings.set_secret(keys::DEPOTBOX_KEY, DEPOTBOX_KEY);
            if ryuu_preseeded_dead {
                settings.set_bool(keys::RYUU_KEY_DEAD, true);
            }
            settings.set_bool(keys::DEPOTBOX_KEY_DEAD, true);

            let server = MockServer::start().await;
            mount_probe_mocks(&server).await;
            let http = reqwest::Client::new();
            let hubcap = HubcapClient { http: &http };
            let ryuu = RyuuClient { http: &http };
            let depotbox = DepotBoxClient { http: &http };
            let hubcap_base = format!("{}/api/v1", server.uri());
            let outcomes = probe_keys_at(
                &mut settings,
                &hubcap,
                &ryuu,
                &depotbox,
                &hubcap_base,
                &server.uri(),
                &server.uri(),
            )
            .await;

            assert!(
                settings.is_key_dead(keys::HUBCAP_KEY_DEAD),
                "hubcap 401 must set the dead flag (ryuu pre-seed {ryuu_preseeded_dead})"
            );
            assert_eq!(
                settings.is_key_dead(keys::RYUU_KEY_DEAD),
                ryuu_preseeded_dead,
                "ryuu Unknown must leave the flag untouched"
            );
            if !ryuu_preseeded_dead {
                assert!(
                    settings.raw_get(keys::RYUU_KEY_DEAD).is_none(),
                    "ryuu Unknown must not create a dead flag"
                );
            }
            assert!(
                !settings.is_key_dead(keys::DEPOTBOX_KEY_DEAD),
                "depotbox 200 must clear the pre-seeded dead flag"
            );
            assert_eq!(
                outcomes,
                vec![
                    ProbeOutcome {
                        provider: ProviderKind::Hubcap,
                        dead: true
                    },
                    ProbeOutcome {
                        provider: ProviderKind::DepotBox,
                        dead: false
                    },
                ],
                "only definite verdicts produce outcomes (ryuu pre-seed {ryuu_preseeded_dead})"
            );
            server.verify().await;

            // The definite writes were persisted with one save.
            let reloaded = Settings::load(dir.path());
            assert!(reloaded.is_key_dead(keys::HUBCAP_KEY_DEAD));
            assert_eq!(
                reloaded.is_key_dead(keys::RYUU_KEY_DEAD),
                ryuu_preseeded_dead
            );
            assert!(!reloaded.is_key_dead(keys::DEPOTBOX_KEY_DEAD));
        }
    }

    #[tokio::test]
    async fn probe_skips_providers_without_keys() {
        // No keys configured at all: no HTTP, no outcomes, no flags.
        {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = test_settings(dir.path());
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let hubcap = HubcapClient { http: &http };
            let ryuu = RyuuClient { http: &http };
            let depotbox = DepotBoxClient { http: &http };
            let hubcap_base = format!("{}/api/v1", server.uri());
            let outcomes = probe_keys_at(
                &mut settings,
                &hubcap,
                &ryuu,
                &depotbox,
                &hubcap_base,
                &server.uri(),
                &server.uri(),
            )
            .await;
            assert!(outcomes.is_empty());
            assert!(settings.raw_get(keys::HUBCAP_KEY_DEAD).is_none());
            assert!(settings.raw_get(keys::RYUU_KEY_DEAD).is_none());
            assert!(settings.raw_get(keys::DEPOTBOX_KEY_DEAD).is_none());
            server.verify().await;
        }

        // Whitespace-only keys trim to nothing and are skipped too
        // (Python `_get` strips before building the job list).
        {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = test_settings(dir.path());
            settings.set_secret(keys::MORRENUS_KEY, "   ");
            settings.set_secret(keys::RYUU_API_KEY, "   ");
            settings.set_secret(keys::DEPOTBOX_KEY, "   ");
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let hubcap = HubcapClient { http: &http };
            let ryuu = RyuuClient { http: &http };
            let depotbox = DepotBoxClient { http: &http };
            let hubcap_base = format!("{}/api/v1", server.uri());
            let outcomes = probe_keys_at(
                &mut settings,
                &hubcap,
                &ryuu,
                &depotbox,
                &hubcap_base,
                &server.uri(),
                &server.uri(),
            )
            .await;
            assert!(outcomes.is_empty());
            assert!(settings.raw_get(keys::HUBCAP_KEY_DEAD).is_none());
            assert!(settings.raw_get(keys::RYUU_KEY_DEAD).is_none());
            assert!(settings.raw_get(keys::DEPOTBOX_KEY_DEAD).is_none());
            server.verify().await;
        }

        // A manually disabled Hubcap (`hubcap_disabled`, Python's
        // `_hubcap_unavailable`) is not probed even with a key saved.
        {
            let dir = tempfile::tempdir().unwrap();
            let mut settings = test_settings(dir.path());
            settings.set_secret(keys::MORRENUS_KEY, HUBCAP_KEY);
            settings.set_bool(keys::HUBCAP_DISABLED, true);
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&server)
                .await;
            let http = reqwest::Client::new();
            let hubcap = HubcapClient { http: &http };
            let ryuu = RyuuClient { http: &http };
            let depotbox = DepotBoxClient { http: &http };
            let hubcap_base = format!("{}/api/v1", server.uri());
            let outcomes = probe_keys_at(
                &mut settings,
                &hubcap,
                &ryuu,
                &depotbox,
                &hubcap_base,
                &server.uri(),
                &server.uri(),
            )
            .await;
            assert!(outcomes.is_empty());
            assert!(settings.raw_get(keys::HUBCAP_KEY_DEAD).is_none());
            server.verify().await;
        }
    }
}
