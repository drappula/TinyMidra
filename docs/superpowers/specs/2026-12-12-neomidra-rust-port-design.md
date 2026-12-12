# NeoMidra Rust port — design

Status: approved 2026-12-12 · Date: 2026-12-12 · Scope decision: **Simple UI feature parity, Windows only**
Framework decision: **Iced 0.14** (see Approaches)

## Intent

Port NeoMidra from Python (PyQt6 shell + QWebEngine web UI over a shared `sff/` core) to a
native Rust application, covering every feature the **Simple UI** exposes today. The Advanced
UI, the CLI, and Linux are out of scope for this port (below).

Why, as we understand it (correct this if wrong): a single native binary removes the
Python/PyInstaller failure class the current app already guards against (hollow builds missing
PyQt6, AV false positives on packed exes, `.venv` setup friction), and Simple UI is small
enough to port completely instead of partially.

## UI parity rule

**The UI is reproduced 1:1 (directive, 2026-12-12).** Layout, copy, design tokens,
animations, and keyboard/focus behavior match the Python Simple UI (`index.html`,
`simple.css`, `DESIGN.md`, the three JS modules) screen for screen. Feature *behavior*
follows the Simple UI inventory below, but implementation choices that do not change what
the user sees — archive formats, update mechanics, background jobs, transport fallbacks —
stay as decided in review (see Calls) and are not held to a literal 1:1 standard.

## Goals

- Feature parity with today's Simple UI on Windows 11, flow for flow (inventory below),
  with the UI itself reproduced 1:1 (see UI parity under Architecture).
- Existing installations upgrade in place: same Steam folder layout, same `settings.bin`
  (byte-compatible, see Storage), provider keys and Steam path carried over.
- The Rust core is GUI-independent and unit-testable against fixture Steam trees, so backend
  behavior can be verified without launching Steam or the UI.
- GPL-3.0-or-later, matching the Python repo. Every new Rust source file starts with the
  project GPL header block, per the Python repo's `AGENTS.md` convention.

## Non-goals (v1)

- Advanced UI: Store browser (Hubcap browsing, version picker, DepotDownloaderMod, older
  versions), Fix Game emulator pipeline (Goldberg/ColdClient/SteamAutoCrack/Steamless),
  Cloud Saves (Ludusavi/Google Drive/rclone), Downgrade tab, Linux Guide, 37 themes,
  log viewer window, tutorial tour.
- CLI (`Main.py`) parity. The core crate is shaped so a CLI can be added later, but none is built.
- Linux. No SLSsteam/SLScheevo setup, no ACF writing, no native downloader, no .NET bootstrap.
  Linux is a phase-2 design constraint only: platform-specific code lives behind small traits
  in `core` so it can be filled in later without restructuring.
- Bulk import (folder/archive scan, drag-and-drop), settings export/import UI, profiles.
- Non-zip fix/LumaCore archives. Extraction is zip-only in v1; `.rar`/`.7z` fix entries report
  unsupported instead of applying (Python extracts all three).
- Self-updating the binary. The `auto_update_check` setting is honored as *check-and-notify*
  against the new **NeoMidra-rs** GitHub repository's releases (separate from the Python
  `drappula/NeoMidra` releases — pointing at the Python repo would flag every Rust build as
  outdated); replacing the running exe is out. Dev builds skip the check.
- Code signing / installer polish beyond producing a release binary and the NSIS installer
  shell. Unsigned-binary AV false positives carry over as a known issue, same as today.
- `midra://` URI handler registration and `-f/--file` lua forwarding from the Python GUI
  entry point. In-app behavior only (single-instance activation stays — see Calls).
- Tor fallback inside the free-provider manifest cascade (see Risks).

## Anti-goals

- A partial port that strands users mid-flow (e.g. provider cascade without dead-key recovery).
- Inventing new settings storage or a new Steam-folder layout. The Python app's on-disk
  contract is the spec.
- Reimplementing provider protocols from memory. The Python modules named in the port map
  are the source of truth at port time; behavior is pinned by fixture tests, not by recollection.

## Scope inventory: Simple UI today → Rust

The Python Simple UI is `sff/webui/index.html` (Simple sections) driven by three JS modules,
talking to `sff/gui/web_bridge.py` slots that delegate to `sff/gui/bridges/*.py`.

| Screen / flow | Python surface | Rust home |
|---|---|---|
| Search home: debounced live Steam search (120 ms), 30 s timeout, cover-art fallback chain, DRM badge, installed → Remove button | `simple.js` `runSearch`/`renderResults`; `simple_search` → `sff/network/steam_search.py` | `app` Search screen; `providers::steam_search` |
| Add-game provider cascade: Free → Hubcap → Ryuu (+DepotBox as initial chain when it's the only key), DRM warning, availability ranking, key prompt, dead-key detection + key removal + re-prompt, provider chooser, Not found / Not available, Ready → Open Steam | `simple.js` provider flow; `simple_download_game`, `simple_check_ryuu`, `simple_check_hubcap` → `sff/lua/provider.py`, `sff/manifest/*`, `sff/steam_tools_compat.py` | `app` ProviderFlow state machine; `providers::{freelua,hubcap,ryuu,depotbox}`, `providers::install` |
| LumaCore gate: setup row replaces search on Windows when LumaCore missing; install panel with FAQ, progress, cancel; version check `{installed, latest, update_available}` | `simple.js` `refreshLumacoreStatus`/`onLcTask`; `install_lumacore`, `lumacore_check_update` → `sff/lumacore/{lumacore_setup,auto_setup}.py`, `sff/app_injector/lumacore.py` | `app` LumaCore gate screen; `core::lumacore` |
| Settings panel: 5 toggles, Hubcap/Ryuu keys (save/remove, masked `••••••••••` display), guided Get-key wizard (multi-step, external URLs, key verification), Discord link | `simple.js` settings + key guide; `set_setting`/`get_setting`, `connect_store`, `save_ryuu_key`, `simple_check_key`, `simple_remove_provider_key` → `sff/core/storage/settings.py`, `sff/network/provider_credentials.py` | `app` Settings + KeyGuide screens; `core::settings` |
| Library panel: managed games with ACF-derived status chip (`not_downloaded/downloading/update_required/busy/incomplete/ready`), Play (`steam://rungameid/`), Install in Steam, Online Fix toggle (Steam-close prompt, `localconfig.vdf` edit), Remove (full / manifests / files) | `library_simple.js`; `library_list_games`, `get_installed_games_for`, `toggle_online_fix`, `delete_game` → `sff/core/storage/{acf,vdf}.py`, `sff/game/online_fix.py`, library scan helpers | `app` Library screen; `core::{library,online_fix,remove}` |
| Fixes panel: managed-game list with `has_fix` + readiness, staged apply (wait for Steam download → manifests → fix download → extract → done/error/cancelled) with % and MB/s progress, manual-download fallback (browser page + Downloads-folder watch + file pick), Open Steam download, Start game | `fixes.js`; `fixes_list_games`, `fixes_start`, `fixes_cancel`, `fixes_open_download`, `fixes_supply_file` → `sff/gui/bridges/fixes_bridge.py`, `sff/game/crack_fix.py` | `app` Fixes screens; `core::fixes` |
| Manifest preserver watcher (background, decided at review): restores `depotcache` manifests from NeoMidra's staging dir after Steam removes them | `sff/manifest_watcher/`, started in `SFFMainWindow.__init__` | `core::preserver` |
| Shell: toasts/notices, Discord link, first-run Steam-path selection when discovery fails | `components.js` toasts; `simple_notice`; `Main_gui.py` `get_steam_path_gui` loop | `app` shell; `core::steam_path` |

Settings keys the Simple UI reads/writes (compatibility surface, defaults from `index.html`):
`auto_update_check` (on), `close_to_tray` (on), `hide_store_images` (off),
`store_block_nsfw` (stored inverted: displayed "Show adult games" on ⇒ stored `False`),
`onlinefix_show_presence` (on), `steam_path`, `morrenus_key` (hidden/encrypted),
`ryuu_api_key` (hidden), `depotbox_key` (hidden), `hubcap_key_dead` / `ryuu_key_dead` /
`depotbox_key_dead` (string `"true"` means dead — `keyDead()` in `simple.js`).

## Approaches considered

### Framework: Iced (chosen) vs GPUI vs Rune vs Slint vs Tauri

Decided in conversation, 2026-12-12. Summary of the trade-off that mattered:

- **Iced 0.14** (chosen): Elm architecture maps 1:1 onto Simple UI's existing state machines
  (provider cascade, fixes stages, screen stack are already message-driven in JS); first-class
  async `Task`/`Subscription` fits search debounce, progress streams, and ACF polling; normal
  crates.io dependencies; wgpu renderer with a tiny-skia software fallback (the Python app has
  a long history of Linux GPU blank-screen failures — on Windows it is insurance for odd-calved
  drivers); 0.14 adds an Animation API, concurrent image decoding, IME support, and headless
  testing (`iced_tester`). Known weaknesses accepted: no AccessKit screen-reader tree in 0.14
  (keyboard navigation is implemented by us; semantics are not exposed to assistive tech), and
  the polished look (switches, chips, accordion) is custom-widget work.
- **GPUI 0.3.0 + gpui-component** (rejected for v1): best rendering feel, AccessKit, and it
  just reached crates.io (2026-12-09) with its own repo — but it is pre-1.0 with breaking
  changes expected per release, and the high-level widgets (input, lists, dialogs) come from a
  second pre-1.0 crate (gpui-component). Riding two churning crates through a long port was
  judged worse than Iced's limits. Revisit only if Iced blocks on something structural.
- **Rune** (`anomalyco/rune`) (rejected for v1, spike-worthy later): token-driven themes match
  `DESIGN.md` exactly, built-in springs/tray/AccessKit, and headless `--snap`/`--tree`/`--script`
  verification designed for agent-written apps. But it is pre-release (created 2026-10-22),
  consumed by pinning a `dev` git rev plus a `[patch.crates-io]` block for eight crates, with
  API changes without notice. Too much foundation risk under a whole-app port today.
- **Slint** (rejected): stable 1.x API and GPL-compatible licensing, tray landed in 1.17.
  Rejected on fit: a new DSL to learn, popup/modal desktop gaps the Slint team itself lists,
  and async work must be marshalled back to its event loop by hand.
- **Tauri/webview** (rejected): would reuse `simple.js`/`simple.css` almost verbatim, but it
  is not a native UI and depends on WebView2. Kept only as the known escape hatch.
- Also dropped without a slot: egui (immediate mode fights the retained screen-stack and
  panel animations), Freya/Xilem (pre-alpha), GTK4/Qt via bindings (Windows packaging pain).

### Workspace shape: three crates (chosen) vs one crate vs core+app

Chosen: Cargo workspace with `core`, `providers`, `app` (below). A single crate would force
GUI-linked builds for every backend test and let UI code leak into provider logic; two crates
would merge `core` (already testable without network or window) with `providers` (HTTP-bound)
for no benefit. Three crates match the three Python layers (`sff/core`+storage,
`sff/network`+`sff/lua`+`sff/manifest`, `sff/gui`+webui) closely enough that porting is mostly
transliteration with tests at the seams.

## Architecture

```
NeoMidra-rs/
  Cargo.toml                  workspace; Iced pinned =0.14.x
  crates/
    core/     neomidra-core       settings, steam_path, VDF/ACF storage, library scan,
                                  online-fix, remove modes, fixes engine, lumacore install
    providers/ neomidra-providers steam search, lua/manifest providers, manifest crypto,
                                  install-to-Steam
    app/      neomidra (binary)   Iced shell: screens are state machines mirroring simple.js,
                                  library_simple.js, fixes.js
  assets/                     NeoMidra.ico / NeoMidra.png (from the Python repo) plus bundled
                              datasets embedded at build time (fallback depotkeys gz,
                              store_metadata games/flags gz); the writable plain-JSON cache
                              in the shared data dir merges on top, and cache files left by
                              a Python install there are reused on upgrade
  tests/fixtures/             captured settings.bin, ACF/VDF samples, fake Steam tree
```

Dependency direction is one-way: `app → providers → core` (app may use core directly).
`core` must not depend on Iced or on HTTP provider code; `providers` must not depend on Iced.
All I/O that can block or stream runs as Iced `Task`s / `Subscription` streams in `app`,
calling plain async functions in `core`/`providers`; progress flows back as Messages
(the Rust replacement for the QWebChannel signals: `download_progress`, `task_finished`,
`fixes_progress`, `lc_progress`, `simple_search_results`, availability-ready events).
Cancelled work (search superseded, Fixes cancel) uses task-drop/`CancellationToken`
semantics matching the JS behavior of discarding stale results by query/app-id check.

### Screens (app crate)

One screen enum + per-screen state structs, mirroring the JS modules rather than inventing
new navigation:

- `FirstRun` — shown only when no valid Steam path can be found (setting → registry → picker).
  Replaces the Python blocking `QFileDialog` loop; folder pick via `rfd`.
- `LumaCoreGate` — modal panel state when check reports not-installed on Windows; hides search
  on the home screen until installed, FAQ accordion included.
- `Home` — wordmark, search field + results dropdown (cover images with the Fastly→Akamai
  fallback chain, DRM badge, Remove button when installed/managed), Discord/settings/library/
  fixes corner buttons, Advanced link **removed** (there is no Advanced UI in this app).
- `ProviderFlow` — the add-game cascade as an explicit state machine: `DrmWarning`,
  `Searching(source)`, `KeyPrompt`, `ProviderChoices` (ranked by availability),
  `NotFound`/`Unavailable`, `ReadyToDownload`, steps indicator (Download manifests →
  Register on Steam → Download), plus `RemoveGame` (full/unregister) reached from search.
- `Library` — list + `RemoveGame` (full/manifests/files) + Online Fix Steam-close confirm.
- `Fixes` — list + `FixFlow` driven by the backend stage enum
  (`start/manifests/download_required/waiting_download/manual_download/waiting_file/
  downloading/extracting/done/error/cancelled`) with progress bar and speed readout.
- `Settings` — toggles, provider-key rows, Get-key wizard (stepped cards, open-url steps,
  verify-then-save), key-state refresh on task completion.
- Toasts/notices mirror `simple_notice` + task-finished toasts.

Window behavior is shell plumbing owned by the Python entry point today and carried over
minimally: single-instance guard (named mutex; a second launch activates the existing
window — settings writes are atomic-rename in Python and must not race), close-to-tray via
`hide_store_images`-independent `close_to_tray` + `tray-icon` (show/hide/quit), file logging
to `debug.log` in the same data dir via `tracing`. No URI handler, no file association.

Styling follows `DESIGN.md` Simple tokens (near-black ground, single gold accent, no
gradients/shadows, 640px column, 44px targets, visible focus rings) as Iced theme tokens in
the app crate — not a reskin. System font stack only, matching the web UI.

#### UI parity (1:1)

The look is a reproduction, not a reinterpretation. Sources of truth, in order:
`sff/webui/index.html` (Simple sections), `sff/webui/css/simple.css`, `DESIGN.md` tokens,
and the three JS modules' rendered copy and behavior. Concretely: identical English copy
(including the LumaCore FAQ, key-guide steps, step labels, and toast wording); identical
layout metrics (640px column, action-row/input/button sizing, corner-button cluster,
bottom-center Advanced slot — empty here, see Calls); the same 190ms panel fade and
forward/back navigation transitions; Esc-as-Back hierarchy, Enter/Space row activation,
focus-visible rings, and focus-on-open matching `simple.js`; cover-image fallback chain and
DRM/installed states; smooth scrolling of dropdowns/panels (native scrollable tuned to
match; the JS rAF wheel easing is approximated, not reproduced tick-for-tick — see Calls).
Acceptance includes a side-by-side visual pass against the Python Simple UI at matched
window sizes.

### Storage compatibility (core crate)

- `settings.bin`: MessagePack string-keyed map, atomic write (temp file + rename), exactly as
  `sff/core/storage/settings.py`. Rust: `rmp-serde`. Location: same `sff_data_dir()` path the
  Python build uses (plan must pin the exact per-OS path from `sff/core/utils.py`).
- Hidden values (provider keys): NaCl `SecretBox` (XSalsa20-Poly1305) ciphertext bytes in the
  map; master key from OS keyring service `sff_tool` / account `master_key` (base64), falling
  back to the `.sff_encryption_key` file beside the settings — both as `sff/core/secret_store.py`.
  Rust: `crypto_secretbox` (same construction) + `keyring` crate with identical service/account
  names and file-fallback semantics. Fixture test: a captured Python `settings.bin` + key file
  must decrypt to the same key map, and Rust-written files must decrypt under the Python scheme.
- The settings map is **opaque-preserving**: `core::settings` keeps every key it doesn't
  understand verbatim (values and storage types — real bools vs `"True"`/epoch strings)
  across load/save, with typed accessors layered on top for known keys. Dropping unknown keys
  would silently delete Advanced-set flags and corrupt the file for a returning Python user.
  Replicate `migrate_settings` on load (write-on-load `_version` bump to `1.1.0`, legacy
  defaults such as `provider_contribute_keys`) and honor read fallbacks Python has (e.g.
  legacy `ryuu_key` → `ryuu_api_key`) at the accessor layer.
- Everything else the app writes keeps Python names/locations: lua to
  `Steam/config/stplug-in/`, manifests to `Steam/depotcache/`, depot keys registered the way
  `steam_tools_compat.install_lua_to_steam` does today, backups/queues only where a ported
  flow already uses them. No ACF *writing* on Windows (Steam owns ACFs after native download);
  ACF *reading* is required for Library/Fixes status.

### Subsystems to port (behavioral source of truth in the Python repo)

In rough dependency order; the implementation plan sequences these:

1. `core::settings` — msgpack load/save + SecretBox/keyring compat, `Settings` key enum with
   hidden flags and defaults above; `store_block_nsfw` inversion handled at the UI boundary
   exactly as `simple.js` does (`data-invert`).
2. `core::steam_path` — setting override → Windows registry (`sff/registry_access.py`,
   `sff/steam_path.py`) → validate (contains `steamapps`) → picker fallback in app.
   Library-folder resolution (`steamapps/libraryfolders.vdf`) for multi-library installs.
3. `core::storage` — VDF parser/writer sufficient for `libraryfolders.vdf`, ACF parser
   (AppState flags → the six reason codes Fixes/Library share), `localconfig.vdf` launch-option
   editing for Online Fix (case-insensitive tree navigation, SteamID3 from `loginusers.vdf`,
   `-onlinefix` toggle, `onlinefix_show_presence` handling) per `sff/game/online_fix.py`.
4. `core::library` — managed-game detection (`get_installed_games_for` semantics: installed
   and/or managed via lua/manifest presence), `library_list_games` rows
   (`ready`, `reason`, `online_fix`, `path`), delete modes `full|manifests|files` and the
   search-screen `full|applist` subset.
5. `providers::steam_search` — Simple UI search with Python's exact semantics
   (`_bridge_simple_search` in `sff/gui/bridges/store_bridge.py`): a purely numeric query
   (≤10 digits) resolves directly to that App ID (name cache → Steam appdetails) and skips
   suggestions; other queries use store suggestions (limit 10); **no `store_block_nsfw`
   filtering on this path** (the toggle is stored for compat but only the Advanced Store
   reads it — replicate the code, not the toggle's label). DRM badges come from
   `get_game_drm` (`sff/game_list_fallback.py`, merged games.json + name cache), backed by
   the embedded store-metadata dataset (see Assets in Architecture). Warm-up connection at
   startup like `_kick_steam_search_warmup`; cover fallback URLs owned by the app's image loader.
6. `providers::{freelua,hubcap,ryuu,depotbox}` + manifest transport/decryption —
   `sff/lua/{provider,endpoints,manager,generator}.py`, `sff/manifest/{downloader,crypto,
   manifestor,collections,id_resolver}.py`, `sff/network/{provider_credentials,ryuu_availability,
   manifest_transport}.py`. Port the endpoint cascade *order and retry semantics* (luastools
   manifest endpoint first, then GitHub mirrors/ManifestHub) via `reqwest`; skip the Tor
   fallback in v1 (see Risks). Hubcap auth via `morrenus_key`, Ryuu via `ryuu_api_key`,
   DepotBox for the initial-chain case; availability checks return
   `current|outdated|missing|unknown`; dead-key flags set/cleared where Python sets them
   (`hubcap_key_dead` etc. — the cascade's re-prompt behavior depends on reading them back).
   Also here: provider-database auto-refresh with Python's timer semantics (check every
   10 min, refresh when >6 h due, `provider_last_update_*` settings) so the embedded
   depot-key dataset does not decay, and the startup key probe — a background check of each
   configured provider key whose definite ok/rejected verdicts are the only writers of the
   `*_key_dead` flags outside the cascade (unknown verdicts leave flags untouched).
7. `providers::install` — `install_lua_to_steam`: write lua, drop manifests, register depot
   keys, emit the progress strings the JS maps to steps 1/2 (or replace with structured
   progress events — app-side mapping is ours to keep equivalent).
   Port `sff/lua/update_pins.py` transliterated in `core::update_pins`: startup migration of
   `00_LetUpdate_override.lua` (unless `let_update_helper_disabled`), add-game
   `apply_new_game_update_default` when `auto_enable_updates_new_games` is on, and the Fixes
   flow locking manifests via `set_game_allow_update(False)` before applying a fix.
8. `core::lumacore` — version check (installed/latest/update_available), GitHub-release
   download of `xinput1_4.dll` + `LumaCore.dll` + `LumaCorePayload.dll` into the Steam folder,
   removal of legacy GreenLuma/`dwmapi.dll`, pattern-cache prewarm
   (`prewarm_pattern_cache_if_missing`) as a background startup task, mirroring
   `sff/lumacore/lumacore_setup.py` + `auto_setup.py`.
   Runtime credential sync is part of this subsystem (parity:
   `sff/network/provider_credentials.py`): on relevant settings changes and after install,
   merge `lumacore.toml` (`[manifest_update]` credentials_file/enabled/sources,
   `ryuu_credential_type`, legacy `manifest_fetch` migration) and write the DPAPI-encrypted
   (`CryptProtectData`, user-bound) `lumacore/provider_credentials.dat`; the
   `onlinefix_show_presence` toggle likewise syncs `[onlinefix] show_presence`. Without this,
   LumaCore launches with stale or missing credentials and downloads break even though the
   add-game flow succeeded. The TOML merge is unit-tested; DPAPI output is machine/user-bound,
   so it is integration-tested on Windows only and never fixtured.
9. `core::fixes` — `fixes.json` index from `waylayers/game-fixes` (10-minute cache), ACF
   completeness gate (3 s poll, 6 h timeout), fix archive download (≤256 MiB, browser UA) or
   manual-download watch of the Downloads folder (partial suffixes ignored), zip extraction
   over the game folder (zip only — decided at review; `.rar`/`.7z` entries fail with an
   unsupported-format error), cooperative cancel — a transliteration of
   `sff/gui/bridges/fixes_bridge.py` stage semantics.
10. `app` shell — screens above, `rfd` file/folder dialogs (fixes file pick, first-run Steam
    pick), `open` crate for URLs/`steam://` URIs, `tray-icon`, single-instance mutex.
11. `core::preserver` — manifest preserver watcher (decided at review, included): watch
    `depotcache` for Steam removing manifests and restore them from NeoMidra's staging dir,
    transliterating `sff/manifest_watcher/` semantics; the staging dir shared with
    Fixes/Remove defines the interaction surface. Excluded by the same decision: the provider
    key contributor (harvests and submits depot keys to an external worker — not a Simple UI
    feature), download-queue resume, and ACF pending-edit retries.

## Testing strategy

- `core`: unit tests over fixture trees — a fake `Steam/` dir with `steamapps/*.acf`,
  `config/stplug-in/*.lua`, `depotcache/*.manifest`, `config/localconfig.vdf`,
  `config/loginusers.vdf`, `libraryfolders.vdf`. Covers reason-code mapping, managed
  detection, Online Fix VDF edit (byte-level expectations), delete-mode file effects in a
  tempdir.
- Settings compat: golden fixture (Python-generated `settings.bin` + `.sff_encryption_key`)
  decrypts identically in Rust; Rust round-trip re-encrypts and decrypts back. Keyring path
  tested behind the `keyring` crate's mock store — never against the developer's real keyring.
- `providers`: HTTP mocked (`wiremock`) for search parsing, availability responses, key-check
  endpoints, and manifest-cascade order/fallback; manifest decryption against a captured
  encrypted manifest + known depot key fixture from `sff/manifest/crypto.py` behavior.
- `app`: `iced_tester` headless tests for screen transitions (provider cascade happy path and
  dead-key path, fixes stage rendering, settings toggle inversion) — messages in, state out,
  no window. Pixel-level look is verified manually against `DESIGN.md`; there is no screenshot
  harness in v1.
- Provider fixtures are synthesized from the Python code (mocked HTTP shapes derived from
  `provider_credentials.py` / availability modules); no live Hubcap/Ryuu keys or Steam account
  are used during the build (decided at review). Auth-failure and dead-key shapes are pinned
  to the semantics in that code, and live verification happens in the manual acceptance below,
  run by the maintainer on a real install.
- Manual acceptance (checklist in the plan): real Steam install + each provider path adding a
  game end-to-end, LumaCore install from the gate, Library play/install/remove modes, Online
  Fix toggle with Steam running, one Fixes apply (auto-download and manual-file variants),
  settings/key flows, close-to-tray. This mirrors the Python repo's `py_compile` + manual-run
  verification culture, upgraded with the automated core/provider tests above.

## Risks and known unknowns

- **Provider protocol drift.** Hubcap/Ryuu/freelua endpoints and payloads are external and
  undocumented in-repo beyond the Python code. Mitigation: port transliteratively, pin with
  recorded-response fixtures; expect to re-sync when providers change (same exposure as today).
- **Manifest decryption details** (`sff/manifest/crypto.py`, VZip/depot-key handling) are the
  least obvious subsystem to port blind. The plan must budget a dedicated investigation step
  against that module before writing `providers::install`.
- **Tor fallback deferred.** If the free cascade's plain-HTTP endpoints are unreachable for a
  user, Python's Tor path may succeed where v1 fails over to the keyed providers / chooser.
  Accepted for v1; revisit if support reports justify carrying an arti dependency.
- **Iced 0.14 churn.** Pin `=0.14.x`; expect minor API breaks between 0.14.x releases.
  Mitigation: keep Iced types out of `core`/`providers` (crate boundary already enforces this).
- **Secret/keyring edge cases.** Keyring unavailable → file fallback must behave identically
  (including the always-save-file quirk in `secret_store.py`); a wrong decrypt must degrade to
  "key not set" (Python returns `None`), never a crash loop.
- **Steam client updates** breaking LumaCore patterns are an upstream reality today
  (prewarm + banner logic); v1 ports the check/install/prewarm behavior, not any new recovery UX.
- **Unsigned binary.** AV false positives possible, as with the current release. Noted, not solved.

## Calls made by the builder (correct at doc review if unwanted)

- Tray included on Windows (show/hide/quit) because the Simple settings panel exposes
  `close_to_tray`; Linux tray behavior is phase 2.
- Self-update is check-and-notify only (setting honored, no binary replacement).
- Single-instance guard included; URI handler / file forwarding excluded.
- First-run Steam-path selection is an in-app screen (folder picker), replacing Python's
  blocking dialog loop.
- `debug.log` file logging (same data dir) via `tracing`; no log-viewer window.
- Advanced-UI link removed from the home screen; persisted `ui_mode` setting is ignored
  (read-and-ignore for compat, never written by the Rust app).
- LumaCore runtime credential sync (toml merge + DPAPI credentials file) is in scope — it is
  triggered by Simple-UI-exposed settings, and omitting it breaks downloads from LumaCore itself.
- Bundled datasets embedded in the binary (no sidecar files); existing Python cache files in
  the shared data dir are reused and merged, matching upgrade-in-place.
- Update-pin subsystem (`00_LetUpdate_override.lua` migration, new-game update defaults,
  Fixes manifest locking) ported transliterated.
- Startup provider-key probe ported for flag semantics only (definite verdicts set/clear
  `*_key_dead`; unknown leaves flags untouched); the Python blocking dialog becomes a
  non-blocking notice — the cascade in `simple.js` depends on these flags, the modal does not.
- Simple search replicates Python exactly, including *not* applying `store_block_nsfw`
  (Advanced-Store-only filter) and resolving numeric queries directly to an App ID.
- Settings storage is an opaque-preserving map (unknown keys round-trip verbatim).
- Review decisions (2026-12-12): archives zip-only; update check against the new
  NeoMidra-rs repo; manifest preserver watcher included, key contributor excluded;
  provider fixtures synthesized from code, live verification via maintainer-run acceptance.
- UI deviations (complete list): the Advanced UI link is removed (no Advanced UI exists
  to link to); wheel-scroll easing is approximated by native scrolling.

## Success criteria

The port is done when, on a Windows 11 machine with a real Steam install:

1. A fresh start with no LumaCore offers Install LumaCore from the gate and installs it;
   with LumaCore present, search is available immediately.
2. Searching finds games with covers/DRM badges; adding a game succeeds through each provider
   path (Free, Hubcap, Ryuu — including wrong/dead-key recovery and the chooser when none has
   the game), and the game appears in Steam ready to download.
3. Library lists previously added games with correct status; Play/Install work; Online Fix
   toggles with Steam closed automatically; all remove modes behave as in Python.
4. A community fix applies end-to-end (both download paths) and cancels cleanly.
5. Settings toggles persist across restarts in the Python-compatible `settings.bin`; Hubcap
   and Ryuu keys save/verify/remove; an upgraded install keeps its existing keys and Steam path.
6. `cargo test` passes for core/providers/app suites; the release binary runs without Python,
   PyQt, or a WebView. A side-by-side visual pass against the Python Simple UI matches (UI parity).
