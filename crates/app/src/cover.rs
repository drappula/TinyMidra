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

//! Store-cover fetching for the home search rows.
//!
//! Transliteration of `setCover` in `sff/webui/js/simple.js` plus the
//! `Components.getCoverUrls` extras it appends: the Fastly host is
//! tried first (it connects far quicker than Akamai from many
//! regions), then the Akamai header, then the remaining
//! `components.js _CDN` templates. The web UI's localStorage
//! "already resolved" cache branch of `getCoverUrls` has no analogue
//! here — there is no canonical-URL input in this port (Task 14
//! deliberately dropped the bridge's cover attachment), so the chain
//! is a pure function of the app id.

use std::sync::OnceLock;

/// Steamworks `_HEADERS` User-Agent (see `steam_search.rs`): the CDN
/// is fetched with a browser UA like the web UI's `<img>` loads.
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:160.0) Gecko/20100101 Firefox/160.0";

/// The shared HTTP client for search and cover tasks. Built once —
/// a `reqwest::Client` is a cheap `Arc` internally, so tasks just
/// clone it.
fn http_client() -> reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(reqwest::Client::new).clone()
}

/// A clone of the shared HTTP client, for spawning network tasks.
pub(crate) fn shared_client() -> reqwest::Client {
    http_client()
}

/// The cover URL fallback chain for `app_id`, in order: `simple.js`'s
/// `setCover` list first, then the `components.js` extras it appends
/// (skipping any `library_600x900` URL and duplicates, exactly as the
/// JS `indexOf` checks do).
pub fn cover_urls(app_id: &str) -> Vec<String> {
    let mut urls = vec![
        format!(
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{app_id}/header.jpg"
        ),
        format!(
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{app_id}/capsule_616x353.jpg"
        ),
        format!(
            "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{app_id}/header.jpg"
        ),
    ];
    // `Components.getCoverUrls(appId)` with no canonical URL: the
    // `_CDN` templates in order (the localStorage cache-hit branch is
    // not ported — see the module docs).
    for template in [
        "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg",
        "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{id}/capsule_616x353.jpg",
        "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/library_600x900.jpg",
        "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/{id}/header.jpg",
        "https://shared.steamstatic.com/store_item_assets/steam/apps/{id}/capsule_616x353.jpg",
        "https://cdn.cloudflare.steamstatic.com/steam/apps/{id}/header.jpg",
    ] {
        let url = template.replace("{id}", app_id);
        if !url.contains("library_600x900") && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

/// Fetch the first cover in the [`cover_urls`] chain that answers
/// successfully, mirroring the JS `img.onerror = next` walk: stop at
/// the first 200, `Err(())` once the chain is exhausted (the row then
/// hides the image, like `img.style.visibility = 'hidden'`).
pub(crate) async fn fetch_cover(app_id: &str) -> Result<Vec<u8>, ()> {
    let client = shared_client();
    for url in cover_urls(app_id) {
        let response = match client
            .get(&url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => response,
            _ => continue,
        };
        match response.bytes().await {
            Ok(bytes) if !bytes.is_empty() => return Ok(bytes.to_vec()),
            _ => continue,
        }
    }
    Err(())
}
