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
use std::time::Duration;

/// Per-request deadline for one chain hop, so a hanging CDN host
/// cannot stall the row's cover (and its siblings) indefinitely;
/// the next URL in the chain is tried after it.
const COVER_TIMEOUT: Duration = Duration::from_secs(10);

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

/// Whether `bytes` starts with a known raster-image magic header
/// (JPEG/PNG/GIF/WebP). A CDN error page served with a 200 (or an
/// HTML interstitial) must not be cached as a cover and then fail
/// decoding in the renderer; the chain walk continues instead —
/// the decode-side analogue of the browser rejecting a bad `src`.
fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF]) // JPEG
        || bytes.starts_with(&[0x89, b'P', b'N', b'G']) // PNG
        || bytes.starts_with(b"GIF8") // GIF87a/89a
        || (bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

/// Fetch the first cover in the [`cover_urls`] chain that answers
/// successfully, mirroring the JS `img.onerror = next` walk: stop at
/// the first 200 carrying image bytes, `Err(())` once the chain is
/// exhausted (the row then hides the image, like
/// `img.style.visibility = 'hidden'`). Each hop has a
/// [`COVER_TIMEOUT`] deadline.
pub(crate) async fn fetch_cover(app_id: &str) -> Result<Vec<u8>, ()> {
    let client = shared_client();
    for url in cover_urls(app_id) {
        let response = match client
            .get(&url)
            .header(reqwest::header::USER_AGENT, USER_AGENT)
            .timeout(COVER_TIMEOUT)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => {
                tracing::debug!(
                    "cover for app {app_id}: {url} returned {}",
                    response.status()
                );
                continue;
            }
            Err(err) => {
                tracing::debug!("cover for app {app_id}: request to {url} failed: {err}");
                continue;
            }
        };
        match response.bytes().await {
            Ok(bytes) if looks_like_image(&bytes) => return Ok(bytes.to_vec()),
            Ok(_) => {
                tracing::debug!(
                    "cover for app {app_id}: {url} did not return image bytes; trying next"
                );
            }
            Err(err) => {
                tracing::debug!("cover for app {app_id}: reading {url} failed: {err}");
            }
        }
    }
    tracing::debug!("cover for app {app_id}: no URL in the chain returned an image");
    Err(())
}

#[cfg(test)]
mod tests {
    use super::looks_like_image;

    #[test]
    fn image_magic_headers_accepted_and_rest_rejected() {
        assert!(looks_like_image(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00]));
        assert!(looks_like_image(&[0x89, b'P', b'N', b'G', 0x0D]));
        assert!(looks_like_image(b"GIF89a...."));
        assert!(looks_like_image(b"RIFF\x00\x00\x00\x00WEBPVP8 "));
        // CDN error pages and truncated bodies are not covers.
        assert!(!looks_like_image(b"<html>404 Not Found</html>"));
        assert!(!looks_like_image(b""));
        assert!(!looks_like_image(&[0xFF, 0xD8]));
        assert!(!looks_like_image(b"RIFF\x00\x00\x00\x00WAVE...."));
    }
}
