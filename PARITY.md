# NeoMidra parity — Python Advanced UI vs NeoMidra-rs

Generated 2026-12-14 by diffing the Python tree at `../NeoMidra` against this
repo (`crates/{app,core,providers}`).

**Scope.** The Python app's **Advanced UI** as shipped: `sff/webui/index.html`
(Advanced sections), `sff/webui/js/{app,store,library,downloads,fixgame,cloudsaves,settings,bulk_import,dlc_check,tutorial,components,tooltips,i18n,bridge}.js`,
backed by 179 `@pyqtSlot` methods in `sff/gui/web_bridge.py` delegating to
`sff/gui/bridges/{misc,store,download,game,cloudsaves,fixes}_bridge.py`, plus
the Qt shell in `Main_gui.py` / `sff/gui/main_window.py`. Features that exist
only in the Python CLI (`Main.py`) are listed separately in §9 so they are not
confused with Advanced UI.

**Verdicts used below**

- **Missing** — rs has no equivalent user-facing feature.
- **Partial** — rs has a reduced/internal version (backend only, no UI, or a
  subset of the Python behavior).
- **Present** — rs feature-for-feature equivalent (listed in §3 only where
  needed for contrast).
- **Dead in Python** — present in code/docs but removed, stubbed, or
  unreachable in the shipped Advanced UI. Do not port as-is (§8).

---

## 1. Advanced UI map (Python)

### 1.1 Shell & navigation

- Frameless-capable QWebEngine shell (`sff/gui/main_window.py`) hosting Simple
  UI (default) and Advanced UI in one `index.html`; persisted `uiMode`
  (`localStorage` + `get_ui_mode`/`set_ui_mode` bridge slots).
- Sidebar (index.html:243–301): **Home, Store, Library, Downloads, Downgrade**
  (Windows only), **Fix Game, Cloud Saves, Linux Guide** (Linux only),
  separator, **Settings**, **Logs** (action, not a page); bottom: **Simple UI**
  switch, **Restart Steam**.
- Live Log panel on Home (toggle/clear/copy, fed by the `log_message` signal,
  line cap from the `live_log_max_lines` setting); toast notifications
  (`Components.showToast`, 4 s); tooltip system (`tooltips.js`, 600 ms delay,
  any `[data-tooltip]`); generic confirm dialog; modal system
  (overlay/×/Cancel, no Esc-to-close in Advanced JS).
- Native dialogs (Qt, outside the web UI): **Global Log Window**
  (`sff/gui/log_window.py` — filterable DEBUG/INFO/WARNING/ERROR, Clear,
  Copy All), **SteaMidra migration wizard** (`sff/gui/dialogs/migration_dialog.py`),
  **self-update dialog** (`sff/gui/dialogs/self_update_dialog.py` — release
  notes Markdown, Download Now / Skip This Version / Remind Later).
- System tray (`sff/ui/tray_icon.py`): Show/Hide, **Recent Games submenu**
  (last 5), Quit; balloon notifications incl. an "icon added" balloon on
  creation; Explorer-restart recovery.
- Single-instance with second-instance forwarding of **file paths**
  (`FILE:<path>` — Explorer context-menu launches) and `midra://` URIs;
  `midra://` protocol registration (`sff/uri_handler.py`:
  `download/{id}`, `install/{id}`, `download/install/{id}`).
- Background music (MIDI player, `sff/ui/midi.py`) with mute; desktop
  notification balloons (`sff/ui/notifications.py`); first-run interactive
  **tutorial overlay** on switching to Advanced (`tutorial.js`, mock
  store/download-modal walkthrough, inline Hubcap/Ryuu key-ask modals,
  "back to Simple" step, `tutorial_asked`/`tutorial_seen` settings, replay
  button in Settings).
- i18n at runtime: `I18n.applyLanguage` loads `webui_{lang}.json` via
  `get_webui_translations`; 19 locale files on disk (ar, cs, de, en, es, fr,
  id, it, ja, ko, pl, pt, ru, th, tr, uk, vi, zh_CN, zh_TW), RTL for
  ar/he/fa/ur. (Settings dropdown mismatches the files — see §8.)
- 37 selectable themes (`settings.js` THEMES; 31 palettes + 6 photo themes in
  `css/themes.css` + `img/themes/`), theme search/filter picker, custom
  background image, custom button accent color.
- Startup jobs: self-update check (dialog, skip-version persistence),
  SteaMidra migration offer, LumaCore pattern prewarm, Steam search warmup,
  .NET 9 check (Linux/DDMod), SLSsteam update check (Linux), lua-folder
  migration check (`config/lua` → `config/stplug-in`).

### 1.2 Home page

- Game picker: custom dropdown of all installed games (scanned from every
  Steam library, auto-refresh after downloads + every 10 min, manual ↻
  rescan, in-menu search), or **outside-Steam folder mode** (explicit folder
  + optional name/App ID fields) for games not in Steam.
- LumaCore alert banner when LumaCore is missing/outdated → Auto LC Setup.
- Troubleshooting & FAQ banner (SteamStub errors 53/54/86, EAC) with a
  7-page **EAC guide modal** (verify-first-launch, launch options, rename
  EasyAntiCheat, executable swap, `steam_appid.txt`/`.bat`, firewall block,
  crack files).
- Quick-action cards: **LC Online Fix** (modal: arbitrary App ID, status
  check, toggle), **Multiplayer Fix** (online-fix.me browser search),
  **Auto LC Setup** (modal: installed/latest versions, Check for updates,
  Release/Debug build picker, Steam path browse, Block Steam Updates
  recommendation, Deactivate LumaCore, runtime-manifest-acquisition settings
  — enable + ordered source list + save/refresh/retry-last).
- Quick Start cards: **Apply Goldberg Emu** (gbe_fork crack; becomes Revert
  when a Goldberg fix is detected), **Remove SteamStub DRM** (Steamless),
  **SteamAutoCrack** (Steamless-only or full mode), **DLC Check**.
- "More tools" disclosure:
  - *Crack Files* — community fixes (CrakFiles).
  - *Bulk Import* — folder scan (recursive `.lua`/`.manifest` walk),
    archive select (`.lua`/`.zip`/`.rar`/`.7z`/`.manifest`), **drag-and-drop
    drop zone**, aggregate progress + cancel, per-file results list.
  - *Lua/Manifest Processing* — Download Games (Steam-home / DDMod-home
    modals, each with source picker incl. local `.lua` and **recent `.lua`**,
    Ryuu request-update, manifest-folder picker, depot-OS/Advanced depot
    picker, DDMod destination), Download Manifests Only (minimal processing:
    lua backup + manifests, no config.vdf/ACF), Recent `.lua` Files picker,
    Update All Games (modal: per-game checkboxes over saved-lua games,
    Select-all toggle, manifest excludes).
  - *Provider* — key contribution: View Provider Details (preview count),
    Contribute Keys (submit clean depot keys), Update Provider (refresh
    cache), Reset Submitted Keys; toggles "Contribute clean keys every 3
    hours" and "Fill missing metadata with Steam appinfo before submit".
  - *DLC Unlockers* — CreamInstaller-style manager (SmokeAPI, CreamAPI
    [+Koaloader option], Uplay R1/R2).
  - *Quick Tools* — Mute/Unmute (MIDI), Remove from Library, Start Menu
    entry, Explorer **Context Menu** install/remove (`.lua`/`.zip`),
    **Steam Updates** block/unblock (`BootStrapperInhibitAll` in `steam.cfg`),
    AppList IDs (Linux SLS injection IDs), Linux setup/hash-fix (Linux).

### 1.3 Store page

- Hubcap/Steam-catalog browser: search on Enter/Search only (not per
  keystroke), sort (Popular/Recently Updated/Newest/Oldest/Name"),
  13 genre chips, grid/list views, hide-cover-images toggle, NSFW toggle,
  dual pagination (20/page), loading skeletons.
- Tools menu: **Update List** (refresh games.json metadata from all sources),
  **Depot Keys** (refresh local provider cache), Hubcap disconnect/reconnect.
- Hubcap connect banner (API key field → `connect_store`) shown when no key;
  provider-cache status line.
- **Select mode**: multi-select across pages, select-all-on-page, source
  radios (Free/Hubcap/Ryuu), Download Selected → download queue.
- Card Download → **download modal**: source picker (Free/Hubcap/Ryuu/
  Local file), per-source key hints, **crack banner** (CrakFiles
  info + build-id match vs latest public; Download Older Version / Crack
  instructions shortcuts), Ryuu options (request-update checkbox, branch
  list + refresh + request-branch — note the selection is dropped by the
  download calls, §8), local `.lua/.zip/.rar/.7z` picker, optional manifest
  folder, **Depot OS** selector (Windows/Linux/All + *Advanced* → depot
  picker modal with per-depot OS/size, per-depot **file explorer** modal
  (manifest file tree, file selection, Open SteamDB)), DDMod download
  destination folder (+ outside-library warning).
- Three download paths: **Add to Library** (fastest: lua+keys+manifests to
  Steam, Steam downloads natively), **Native download (DDMod fallback)**
  (pure-Python CDN downloader, falls back to DepotDownloaderMod/.NET 9),
  **Download Older Version**.
- Older-version flow: method chooser (DDMod vs Steam Native, remembered),
  mode chooser (Manual vs Automatic), automatic **Build ID → manifest IDs**
  via provider lookup; **version picker modal** (depot/manifest history
  list, search by Manifest GID or Build ID with auto-download, Advanced:
  per-depot manifest table, Edit Depots add/remove, **Import HTML** of saved
  SteamDB depot pages, Manual Build/Depot/Manifest ID textarea). Ends with a
  Steam-library picker, then writes ACF with latest GIDs/buildid + real
  SizeOnDisk so Steam shows Play immediately.

### 1.4 Library page

- All installed games across Steam libraries as cover cards; refresh,
  **NeoMidra Only** filter (saved-lua / `config/stplug-in` managed set),
  text search, **disk-usage-by-drive widget** (per-drive free/total via
  `get_disk_usage`), Lure Fix info callout.
- Per-game actions: Play (`launch_game`) or Download (`steam://install`),
  **Fix Game** (jump to Fix Game page preselected), **DLC Check**,
  **Lure Fix** (rewrite ACF manifest IDs to latest Steam CM so the update
  prompt disappears), **Check for Updates** (per-game update state +
  popover; when a crack is outdated, offers apply-crack / download-older),
  delete (modal: Remove from library [AppList/lua only] vs Remove
  completely [game files], animated card removal).

### 1.5 Downloads page

- Active Downloads, Download History (last 100), Download Queue sections.
- Global queue controls: Pause all, Resume all, Clear finished.
- Per-item: Pause active (`download_pause_active`), Resume, Retry, Remove;
  Cancel opens a confirm modal: **Keep files** vs **Remove everything**
  (deletes partial game files). Queue state persisted server-side
  (`download_queue.json`, concurrency default 3); progress/speed per depot
  from native downloader `[PROG]`/`[native]` lines, DDMod lines normalized.

### 1.6 Downgrade page (Windows)

- Installed-game picker (or raw App ID) + Build ID paste from SteamDB →
  Downgrade (same `download_older_version_auto` as the Store older-auto
  flow); **Unlock Updates** removes the version pin for that game
  (`let_updates_add_game`).

### 1.7 Fix Game page

- Step 1 Select Game: dropdown, folder Browse, rescan ↻, auto-detected
  App ID from ACF.
- Step 2 User Identity (optional): username, Steam64 ID, avatar image
  (png/jpg).
- Step 3 Emulator Mode: **Regular** (replace `steam_api.dll` with Goldberg),
  **ColdClient Simple** (loader, auto DLC fetch), **ColdClient Advanced**
  (GSE Fork, anonymous or Steam-login auth with username/password),
  **ColdLoader DLL** (proxy DLL).
- Step 4 Options: auto-unpack SteamStub (Steamless) + experimental mode,
  check-for-Goldberg-updates, Create Launch.bat, `steam_settings` generation
  mode (Simple = DLC only / Advanced = DLC+depots+languages+achievements
  via Steam Web API).
- **Apply Fix** / **Revert Changes** (restore original DLLs, remove
  `steam_settings`) with a log pane. Backend: `sff/game/fix_game/service.py`
  (+ Goldberg updater/applier, GSE tool updater, config generator, cache).

### 1.8 Tools page — unreachable in shipped UI (§8)

Markup exists for a **GBE Token Generator** (Steam Web API key + App ID +
output folder → Goldberg config package) and a **VDF Depot Key Extractor**
(extract depot keys from `config.vdf` into a table), but there is no sidebar
entry, no `navigateTo('tools')` caller, `window.Tools` is never defined, and
the buttons have no JS listeners. Backend slots: `generate_gbe_token`
(removed stub) and `extract_vdf_keys` (live, no caller).

### 1.9 Cloud Saves page

- Providers: **Local folder** (configurable backup destination, default
  `<NeoMidra>\save_backups\`), **Google Drive** (connect once via browser
  OAuth, status, backups to `NeoMidra Backups/`), **rclone** (bundled
  `rclone.exe` autofill, Load Remotes, **Setup in Terminal** (`rclone config`
  in a new terminal), 17 provider chips — Dropbox, OneDrive, MEGA, pCloud,
  Box, Proton Drive, Backblaze B2, Amazon S3, Wasabi, Yandex, Jottacloud,
  Koofr, Storj, iCloud, SFTP, FTP, WebDAV — remote test, Save Provider Config;
  supports 70+ rclone backends).
- Setup: Steam path + Steam32 ID → Scan Games (Steam userdata save folders
  with sizes).
- **Import (Restore) Saves**: browse a previous backup folder → restore
  (single-game backup panel was removed in 6.2.4; backups are created via
  All Save Locations).
- **All Save Locations**: scan Steam userdata + bundled **Ludusavi manifest**
  (`sff/data/manifest.yaml`) paths + emu roots (CODEX, EMPRESS, RUNE,
  OnlineFix, Goldberg, GSE) + **custom per-game save paths** (add/remove,
  persisted); grouped multi-source backups (`NeoMidraAllSaves/<AppID - Game>/`,
  legacy `Games/` layout still readable), per-source restore detail, progress
  bar with ok/fail counts, **safety backup before any overwrite**, restore
  scan over local/rclone/Google-Drive backup roots.
- Backend: `sff/cloud/{cloud_saves,cloud_save_paths,google_drive,rclone_binary}.py`,
  plus an **auto-backup watcher** (see Settings).

### 1.10 Linux Guide page + Linux backend

- Static guide: SLSsteam overview, prerequisites (.NET 9, native Steam,
  Proton), SteamOS/Deck steps (Konsole fix, `passwd`,
  `steamos-readonly disable`), Gaming Mode patching (`steam-jupiter`,
  `LD_AUDIT`, SafeMode), troubleshooting, further-reading links.
- Quick actions: Set Up Linux Tools (SLSsteam via headcrab + .NET 9),
  Fix Hash Issue (steamclient.so hash mismatch), Patch Gaming Mode,
  AppList IDs.
- Backend: `sff/linux/*` (slssteam, slscheevo, dotnet, acf_writer,
  steam_process, permissions, flatpak/multi-location discovery,
  desktop shortcuts), `sff/app_injector/sls.py`, native downloader
  (zstandard), DDMod on Linux, Linux AppImage build.

### 1.11 Settings page (Advanced)

Sections (with a JS-generated jump-to-section index):

1. **Settings Backup** — Export Settings / Import Settings (JSON file;
   export skips secrets).
2. **Updates** — current version, Check for Updates (manual), Replay
   tutorial.
3. **Theme** — 37-theme picker (search + All/Dark/Light/Photo filters +
   current-theme preview), Custom Background (PNG/JPG/WebP, browse/clear),
   Button Accent color (save/reset).
4. **Paths & Keys** — Steam Installation Path (browse); Hubcap API key
   (save = connect/validate); Ryuu API key (save + **Test Key** button);
   Steam Web API key; ManifestHub API key.
5. **Account & Credentials** — Steam username, Steam password (encrypted),
   Steam32 ID.
6. **GBE Identity** — global GBE avatar (preview, browse, Apply Avatar to
   all games via GSE Saves/settings).
7. **Download Settings** — chunk download concurrency (8–64, default 32),
   DDMod depot timeout (min), download speed limit (MB/s), parallel
   download workers (1–20), download-queue max parallel (1–10, default 3),
   backup retention count, live-log line limit (50–5000), Use Parallel
   Downloads toggle, manifest-update excludes (comma-separated App IDs).
8. **DLC Unlockers** — unlocker cache directory, Prefer SmokeAPI over
   CreamAPI toggle.
9. **Preferences** — Language (16 entries + Auto); toggles: Desktop
   Notifications, Play Music, Advanced Mode, Hide Store Images, Check for
   updates on startup, Close-to-tray, Preserve manifests on uninstall,
   Show software in Store, Block NSFW in Store, Show real name with online
   fix, Auto-enable updates for newly added games.
10. **Auto Backup** — check interval (min, default 10, 0 = off), provider
    (Local / rclone / Google Drive) with per-provider destination fields
    (rclone Load Remotes), Save.
11. **About** — GitHub link, **Migrate from SteaMidra** button, provider
    Discord links (Hubcap/Ryuu).

### 1.12 Modal inventory (Advanced)

Download modal; DDMod-choose modal; Older-method modal; Older-mode modal;
Older-auto (Build ID) modal; Steam-home download modal (+ Steam game picker
modal); DDMod-home modal; Depot picker modal; Depot file explorer modal;
Version picker modal; Library-select modal; All-Update-Manifests modal;
Let-Games-Update modal (orphaned, §8); Library-delete modal; Queue-cancel
modal; Auto-LC-Setup modal; LC-Online-Fix modal; DLC-Check modal (incl.
bulk "download checked DLCs through Hubcap/Free/Ryuu/Local"); EAC guide
modal; generic confirm dialog; tutorial opt-in/key modals (JS-generated).

---

## 2. What NeoMidra-rs has today (baseline)

Single-window Iced app, Windows only, Simple UI only
(`crates/app/src/screens/{home,provider_flow,library,fixes,settings_screen,key_guide,lumacore_gate}.rs`;
core in `crates/core/src`, providers in `crates/providers/src`):

- Home: Steam-store search (debounced, covers + DRM badges, numeric App ID
  resolution), installed/managed results offer Remove; corner buttons for
  Discord, Library, Fixes, Settings.
- Provider add-game cascade (Free → Hubcap → Ryuu), availability
  checks, key prompts with wrong/dead-key recovery, ranked chooser, DRM
  warning page, "Open Steam" via `steam://install`. Install = lua →
  `config/stplug-in/`, manifests → `depotcache/` (+ mirror + preserver
  staging), keys → `config.vdf` (add-if-absent, backed up). Steam downloads
  the game itself.
- LumaCore gate: FAQ + Install (Release variant only, hard-coded), progress,
  forced re-check on success. Core also has `LcVariant::Debug`.
- Library: installed-OR-managed union across libraries (ACF + stplug-in/
  saved_lua + depotcache evidence, Steam-tool entries filtered), covers,
  status chips, Play/Install, LC Online Fix toggle (kills Steam when
  running), 3 remove modes (everything / manifests only / files only).
- Fixes: CrakFiles flow (list managed games with fixes, staged apply with
  auto-download or manual zip supply, cancel, manifest pin publishing).
- Settings panel: the 5 Simple toggles + Hubcap/Ryuu key rows (save verifies
  before persisting, DPAPI credential sync, remove), guided key wizard.
- Background: manifest preserver (setting-honored), store metadata
  (packed embedded base + local writable cache overlays loaded once at
  boot; no automatic refresh), key probe (~3 s), pattern prewarm (~8 s),
  LetUpdate helper migration/install at startup, notify-only update check.
- Tray: Show/Hide/Quit + left-click show; single-instance mutex + pipe
  activation (window focus only — no file/URI forwarding); first-run Steam
  folder picker; NSIS installer (shortcuts, uninstaller with optional
  LumaCore cleanup, no `midra://`, no file associations).

---

## 3. Corrections to common assumptions about the rs port

Verified during this diff; these affect how §4 should be read:

1. **Library scope is not managed-only.** It is the installed-OR-managed
   union with covers always loaded. What it lacks vs Advanced is the
   *all-installed browser* extras: search filter, NeoMidra-Only filter,
   per-drive disk usage, and the per-game Fix/DLC/Lure/Update-check actions.
2. **The NSFW toggle's only consumer is the Advanced Store search — in
   both apps.** `store_block_nsfw` flips in Settings in Python and rs alike,
   but Python's Simple search (`_bridge_simple_search`) never reads it
   either; only Advanced `search_games` filters rows (`_store_blocks_nsfw`,
   plus name/description heuristics). rs faithfully reproduces the Simple
   behavior (toggle persisted, Home search unfiltered), so this is not an
   rs defect — it becomes a real feature only with the missing Advanced
   Store page (§4.1), where rs currently has neither the consumer nor
   the page.
3. **Several Advanced settings are honored by rs core with no UI to change
   them:** `manifest_preserve`, `auto_enable_updates_new_games`,
   `manifest_update_enabled`/`manifest_update_sources` (synced into
   `lumacore.toml` `[manifest_update]` on key save/remove or LC install),
   `let_update_helper_disabled`, `hubcap_disabled`. They can only be changed
   by hand-editing `settings.bin` (or by the Python app).
4. **`provider_contribute_keys` / `provider_enrich_steam_metadata` are
   migration-defaulted to `true` on load but never consumed** — there is no
   contribution upload at runtime.
5. **LumaCore update state is computed but never shown**: no version display,
   no update banner, `last_skipped_version` is defined but never read/written.

---

## 4. Missing features — pages, screens, and download engine

### 4.1 Entire Advanced pages with no rs equivalent

- [ ] **Store page** (Hubcap/Steam-catalog browser: sort, genre chips,
  grid/list, pagination, cover/NSFW toggles, Update List, Depot Keys refresh,
  Hubcap connect/disconnect) — rs search is the Simple suggestion dropdown only.
- [ ] **Downloads page** (active/history/queue management, §4.3).
- [ ] **Downgrade page** (Build ID pin/unlock for installed games).
- [ ] **Fix Game page** (emulator pipeline, §5).
- [ ] **Cloud Saves page** (entire, §6).
- [ ] **Linux Guide page** + all Linux support (§7).
- [ ] **Advanced Settings page** (all sections beyond the 5 Simple toggles +
  Hubcap/Ryuu keys, §6/§10 below).
- [ ] **Logs window** (native floating log viewer with level filter, Clear,
  Copy All) — rs has only the `debug.log` file beside the exe.
- [ ] **Tutorial** (first-run Advanced-UI walkthrough + opt-in modals +
  Settings replay).
- [ ] **Advanced/Simple mode switch** itself (persisted `uiMode`) — rs has no
  Advanced UI to switch to.

### 4.2 Download paths and version/depot picking

- [ ] **Direct game-file download**: native CDN downloader
  (`sff/downloads/native_downloader.py`, chunked, speed-limited,
  verifiable) and **DepotDownloaderMod** execution (`.NET 9`, depot timeout,
  per-depot isolation). rs only installs lua/manifests/keys and lets Steam
  download.
- [ ] **Download Older Version** in all forms: version-history picker,
  manual depot/manifest ID entry, **Import HTML** (saved SteamDB depot
  pages), Edit-Depots override table, GID/Build-ID search box with
  auto-download, automatic **Build ID → manifest IDs** via provider lookup,
  Steam-Native older install (pinned manifests + ACF rewrite with latest
  GIDs/buildid/SizeOnDisk).
- [ ] **Depot picker** (per-depot OS/size selection for DDMod/native) and
  **depot file explorer** (browse a manifest's file tree, select files,
  Open SteamDB) — rs installs the whole provider bundle.
- [ ] **Depot OS targeting** (Windows/Linux/All depots) in download modals.
- [ ] **Local lua import** (`.lua`/`.zip`/`.rar`/`.7z` file) as a download
  source, optional local manifest folder, **recent `.lua`** as a source —
  rs has no local/recent source (`ProviderKind` is network-only). Partial:
  rs can *scan* `saved_lua` as managed evidence, but cannot process a file.
- [ ] **Download Manifests Only** (minimal lua processing without
  config.vdf/ACF steps; Advanced-Mode-gated in Python).
- [ ] **Update All Games** UI (bulk manifest refresh over saved-lua games
  with per-game selection and excludes) — rs has no such screen (fixes pin
  publishing is a different flow).
- [ ] **Ryuu branch support**: branch list/refresh, request-branch (premium),
  request-update-before-download checkbox (Python drops the selected branch
  on the floor — §8 — but the request-update path is real). rs Ryuu uses
  `default_branch`/`public` internally only.
- [ ] **Crack banner** in the download flow (`get_crack_info`: CrakFiles
  entry + build-id-vs-latest match, older-version/crack-instructions
  shortcuts) and **pixeldrain crack apply** (`apply_game_crack`, also
  reachable from Library update-check). Partial overlap: rs Fixes applies
  CrakFiles fixes from its own screen.
- [ ] **`.rar`/`.7z` archives and exotic zip codecs** (bzip2/LZMA) —
  rs is deflate-zip-only and fails loudly (documented divergence); Python
  extracts all of them. Sole rs exception: LumaCore `.rar` assets are
  handled via an external-tool subprocess.
- [ ] **Validate game files** (`validate_game_files`, DDMod verify without
  download; Linux-flavored in Python).
- [ ] **Steam-library destination choice** for DDMod installs
  (`set_active_library`, outside-library warning) and the **library picker**
  modal.

### 4.3 Download queue / manager

- [ ] Persistent **download queue** (`download_queue_enqueue/get_state`,
  Store select-mode multi-download) with concurrency control
  (default 3 parallel games, settings-tunable 1–10).
- [ ] Queue/active controls: Pause all / Resume all / Clear finished;
  per-item Pause (`download_pause_active`), Resume, Retry, Remove; cancel
  with **Keep files vs Remove everything** (`download_cancel_active` deletes
  partial files).
- [ ] **Download history** (persisted, last 100, `download_history.json`).
- [ ] Download tuning settings: chunk concurrency (8–64), parallel workers
  (1–20), speed limit (MB/s), DDMod depot timeout, parallel-downloads toggle.
  (rs has no download engine to tune; manifest fetching is fixed.)

### 4.4 Provider-side extras

- [ ] **Explicit provider/source choice per download** (Store modal source
  radios; Home Steam/DDMod modals). Partial: rs cascade auto-selects and
  offers a ranked chooser only after failures.
- [ ] **Provider key contribution** (preview/submit/reset-submitted, 3-hourly
  auto-contribute, Steam-appinfo metadata enrichment) — keys in rs are
  migration-defaulted but never uploaded (§3.4).
- [ ] **Manual provider cache refresh** ("Update Provider" / Depot Keys /
  Update List buttons) and provider-cache status display. Rs has no
  refresh task: it loads packed embedded metadata plus local writable
  cache overlays once at boot.
- [ ] **Local/recent lua folder migration** (`config/lua` → `config/stplug-in`
  detection prompt + move, `check_lua_folder_migration`/`migrate_lua_folder`).

---

## 5. Missing features — Home actions & Fix Game pipeline

Home `data-action` buttons (backend in parentheses). Present equivalents are
noted; everything else is missing:

- [ ] `crack` — **Apply Goldberg Emu** (gbe_fork), incl. the applied-state
  toggle to Revert (`fix_game` regular mode).
- [ ] `steamstub` — **Remove SteamStub DRM** (Steamless, achievement-safe).
- [ ] `steam_auto` — **SteamAutoCrack CLI** (Steamless-only / full mode,
  Steam or outside-Steam folder).
- [ ] `dlc_check` — **DLC Check modal** (per-DLC depot/"download required"
  vs pre-installed state, bulk download of checked DLCs through
  Hubcap/Free/Ryuu/Local via `download_dlc_free`). Also reachable from the
  Advanced Library per-game button.
- [ ] `folder_scan` / `archive_scan` — **Bulk Import** (recursive folder
  walk, archive queue, drag-and-drop `.lua`/archive/`.manifest` drop zone,
  aggregate progress + cancel, per-file results).
- [ ] `download_games` — Home download modals (Steam-home with game-picker
  modal + source/local/recent; DDMod-home with App ID entry) — see §4.2.
- [ ] `recent_lua` — re-process a recent `.lua` file (`recent_files.json`).
- [ ] `dlc_unlockers` — **DLC Unlocker manager** (SmokeAPI, CreamAPI,
  Uplay R1/R2; platform detection, active-unlocker tracking; settings for
  cache dir + Prefer-SmokeAPI).
- [ ] `multiplayer` — **Multiplayer Fix** (search online-fix.me, open best
  result in browser). Distinct from the LC Online Fix toggle, which rs has.
- [ ] `mute_toggle` — mute/unmute background MIDI music.
- [ ] `start_menu` — per-game **Start Menu entry** (`create_start_menu_entry`).
- [ ] `context_menu` — Explorer **context-menu** install/remove for
  `.lua`/`.zip` (open NeoMidra into Process-.lua with the file loaded).
- [ ] `steam_updates` — **block/unblock Steam client auto-updates**
  (`steam.cfg` `BootStrapperInhibitAll`).
- [ ] `applist_menu` — SLSsteam injection-ID manager (Linux; §7).
- [ ] Home game picker extras: **outside-Steam folder mode** (actions
  against a raw folder + name/App ID), picker auto-refresh every 10 min
  (rs rescans on demand only), EAC guide modal + FAQ banner.
- Partial: `auto_lc_setup` (rs gate installs but has no modal extras, §10),
  `lc_online_fix` (rs Library toggle covers managed games; the modal's
  arbitrary-App-ID check/toggle does not exist), `community_fixes` (Present
  as the rs Fixes screen), `update_manifests` (Missing UI, §4.2),
  `provider_*` (Missing, §4.4), `remove_game` (Present as Library remove),
  `download_manifests` (Missing, §4.2).

**Fix Game page** (entirely missing):

- [ ] Emulator modes: Regular (Goldberg), ColdClient Simple, ColdClient
  Advanced/GSE Fork (anonymous or Steam login), ColdLoader DLL — incl.
  `steam_settings` generation (Simple/Advanced) via Steam Web API key.
- [ ] User identity (username/Steam ID/avatar) inputs; GSE credential fields.
- [ ] Options: SteamStub auto-unpack + experimental Steamless, Goldberg
  update check, Launch.bat generation.
- [ ] **Revert Changes** (`restore_game`: original DLLs back, `steam_settings`
  removed) and `goldberg_status` applied-state detection.
- [ ] Manual folder browse + ACF App-ID autodetect; log pane.
- Related smaller items: `get_gse_identity` defaults, GBE global avatar
  (Settings, §10), achievement diagnostic dump
  (`dump_achievement_diagnostic`).

---

## 6. Missing features — Library extras, Cloud Saves, Settings

### Library page extras

- [ ] All-installed-games browsing as cover cards with **search filter**,
  **NeoMidra Only filter**, and **per-drive disk-usage widget**.
- [ ] Per-game **Fix** jump (preselect in Fix Game), **DLC Check** (§5),
  **Lure Fix** (`lure_fix_acf`: ACF manifest-ID rewrite to kill update
  prompts), **Check for Updates** (`check_game_update` +
  `get_game_update_state` badge/popover, crack-outdatedconfirm flow).
- [ ] **Let Games Update** per-game/global update overrides UI
  (`set_game_update_override`, `set_game_update_check`,
  `get_game_update_override`) — rs core can write pins
  (`update_pins::set_game_allow_update`) but the app never calls it; only
  the startup helper install and fixes-locking use the mechanism.
  (The bulk Let-Updates *modal* is orphaned in Python, §8; the Downgrade
  page's single-game Unlock is the live entry.)
- [ ] Library refresh semantics tied to lua-folder migration prompt (§4.4).

### Cloud Saves (entire subsystem missing)

- [ ] Scan Steam userdata games with save data (`scan_cloud_games`,
  Steam32 ID based, name resolution + sizes).
- [ ] Local backup/restore/delete with manifests
  (`backup_cloud_save`/`restore_cloud_save`, grouped multi-source, safety
  backup before overwrite).
- [ ] **Google Drive** provider (OAuth connect/status, API upload/download,
  `NeoMidra Backups/` folder mgmt) — `sff/cloud/google_drive.py`.
- [ ] **rclone** provider (bundled binary path, remote listing, terminal
  setup, remote test, 17 shortcut chips, 70+ backends) —
  `sff/cloud/rclone_binary.py`.
- [ ] **All Save Locations**: Ludusavi-manifest path DB
  (`sff/data/manifest.yaml`), emu save roots (CODEX/EMPRESS/RUNE/OnlineFix/
  Goldberg/GSE), **custom per-game save paths** CRUD, scan→select→backup
  with progress (local/rclone/GDrive destinations), restore by scanning a
  backup root (local/rclone/GDrive, incl. legacy `Games/` layout).
- [ ] **Auto Backup watcher** (Settings, below): periodic changed-save
  detection shipping to local/rclone/GDrive.

### Settings page extras (beyond rs's 5 toggles + 2 key rows)

- [ ] **Settings export/import** to JSON (secrets skipped on export).
- [ ] **Theme picker** (37 themes, search/filter/preview), **custom
  background image** (browse/clear), **custom accent color** (save/reset).
- [ ] **Steam path browse** in Settings (rs only picks a folder on a
  missing-path first-run boot; an existing wrong path cannot be repointed
  in-app).
- [ ] **Steam Web API key**, **ManifestHub API key** fields.
- [ ] **Account & credentials**: Steam username/password/Steam32 ID fields
  (needed by GSE login, Fix Game identity, Cloud Saves).
- [ ] **GBE Identity**: global avatar preview/browse/apply.
- [ ] **Download settings**: chunk concurrency, DDMod timeout, speed limit,
  parallel workers, queue concurrency, backup retention count, live-log
  line limit, parallel-downloads toggle, manifest-update excludes (§4.3).
- [ ] **DLC Unlocker settings**: cache directory, Prefer SmokeAPI toggle.
- [ ] **Language picker** (16 + Auto) and runtime i18n (19 locale files) —
  rs copy is hard-coded English.
- [ ] Toggles with no rs UI: Desktop Notifications, Play Music, Advanced
  Mode, Show software in Store (rs search has no software filter either),
  Preserve manifests (backend-honored, §3.3), Auto-enable updates for new
  games (backend-honored, §3.3).
- [ ] **Auto Backup section**: interval, provider chips, local/rclone
  destinations (+ Load Remotes), save.
- [ ] **About section actions**: Check for Updates (manual button),
  Replay tutorial, **Migrate from SteaMidra** (migration wizard:
  discover + import SteaMidra settings/keys/saves/lua/markers —
  `sff/migration/*`), current-version display.
- [ ] Settings backup-file dialogs, generic `set_setting`/`get_setting`/
  `get_all_settings` plumbing for the above keys (many keys exist in rs
  `settings.bin` but are unreachable).

---

## 7. Missing features — shell, platform, and Linux

### Shell / desktop integration

- [ ] **Restart Steam** sidebar button (confirm → kill + relaunch).
  Partial: rs kills `steam.exe` only inside the Online-Fix toggle flow.
- [ ] **Live Log panel** (Home, toggle/clear/copy, `log_message` stream) and
  the **Logs window** (§4.1) — rs logs only to `debug.log`.
- [ ] **Tray extras**: Recent Games submenu (5 games), balloon notifications
  (incl. "icon added" balloon), notification enablement setting — rs tray
  is Show/Hide/Quit only (accepted divergence in rs AGENTS.md).
- [ ] **Desktop notifications** for task completion/failure (Windows
  balloons), setting-gated.
- [ ] **Background MIDI music** + mute toggle + Play Music setting.
- [ ] **Explorer context menu** for `.lua`/`.zip` (§5) and the Python
  installer's file associations; rs installer registers neither (and
  explicitly no `midra://`).
- [ ] **`midra://` protocol handler** (`download`/`install`/
  `download+install` actions) and **second-instance file forwarding**
  (launching a second copy with a `.lua` path opens Process-.lua with it
  loaded) — rs single-instance passes a fixed activation byte only.
- [ ] **Self-update apply flow**: Python downloads the release zip,
  extracts, and self-replaces via an updater script (`.cmd`/`.sh`), with
  release-notes dialog + Skip-This-Version persistence + Remind Later.
  rs checks `drappula/NeoMidra-rs` and shows a dismissible notice bar only
  (no download/replace, no skip persistence, no manual Check button,
  skipped on dev builds).
- [ ] **SteaMidra migration wizard** (startup offer + Settings button;
  `sff/migration/{engine,discover,paths,local_data,drive_migrate,rclone_migrate,game_markers,state}.py`).
- [ ] **Lua-folder migration** prompt (§4.4).
- [ ] **Tooltips system**, custom scrollbar set, tutorial spotlight UI —
  cosmetic shell layers with no rs counterpart (rs uses native widgets).
- [ ] Window geometry restore: Python persists/restores window placement;
  rs saves geometry on close but deliberately never restores it.

### Linux (entire platform absent in rs)

- [ ] Linux build (AppImage) and Linux Steam discovery (multi-location,
  Flatpak), `sff/linux/*` + `sff/app_injector/sls.py`.
- [ ] **SLSsteam + SLScheevo** setup via headcrab, `.NET 9` install/check,
  SLSsteam update-check prompt at startup.
- [ ] Linux download paths: native downloader (zstandard), DDMod on Linux,
  ACF writer (`sff/linux/acf_writer.py`), download library picker.
- [ ] Quick tools: **Fix SLSsteam Hash Issue**, **Patch Gaming Mode**
  (`steam-jupiter` + SafeMode), **AppList IDs** manager, `enable_deck_safe_mode`,
  `is_steamos` handling, desktop `.desktop` shortcut creation.
- [ ] Linux Guide page content (§1.10), Linux Fix Game fallback modes
  (ColdClient/ColdLoader → Regular on Linux), platform-aware MIDI.

---

## 8. Dead or unreachable in Python — do not port as-is

Found during the diff; these inflate docs but are not working Advanced
features:

1. **Tools page** (GBE Token Generator + VDF Depot Key Extractor): markup
   only — no sidebar entry, no navigation caller, `window.Tools` undefined,
   buttons have no listeners. `generate_gbe_token` is a removed-stub
   ("GBE Token Generator has been removed"); `extract_vdf_keys` backend is
   live but callerless. USER_GUIDE still advertises both.
2. **Workshop browser/download**: `open_workshop`,
   `download_workshop_item`, `workshop_auto_import`,
   `workshop_bypass_download` all emit "has been removed"; no Advanced UI
   caller. (USER_GUIDE/feature docs still describe a Workshop Browser.)
3. **STFixer mode** for Cloud Saves: documented in USER_GUIDE, zero code
   matches in `sff/` or webui.
4. **Analytics dashboard**: backend menu exists
   (`ui.analytics_dashboard_menu()`, listed in the JS action dispatcher) but
   no Advanced button renders it. (Also missing in rs; CLI/main-menu only.)
5. **Let-Games-Update bulk modal**: full markup + JS + bridge slots, but no
   control anywhere opens it. The live per-game path is Downgrade →
   Unlock Updates (`let_updates_add_game`).
6. **Custom TitleBarWidget** (`sff/gui/title_bar.py`): defined, never
   instantiated; the shipped window uses the native title bar. The
   `window_minimize/maximize/close` bridge slots are shell plumbing for it.
7. **Cloud Saves leftovers**: the single-game backup panel was removed
   (JS handler for `#cloud-backup-btn` remains, element gone); the Local
   provider "Sync Folder Path" config is never shown/saved; Google Drive
   Disconnect button is UI-only (no bridge call).
8. **Ryuu branch selection is dropped** in the Store download modal
   (branch list/refresh/request work; the chosen branch is never forwarded
   to fastest/DDMod calls).
9. **Settings language dropdown mismatch**: offers `nl`, `el`, `bs`,
   `zh-Hant` (no files) and omits existing `cs/id/ja/ko/th/uk/vi/zh_TW`
   files.
10. **Keyboard shortcuts** (`sff/keyboard_shortcuts.py`) are CLI-only
    (1–9/Esc/Ctrl-C in terminal menus); Advanced web UI has only
    Enter/Esc affordances, no Ctrl-combinations.

---

## 9. Not Advanced UI, but also missing (scope notes)

So the "all features" list is complete, these Python features sit outside
the Advanced pages yet have no rs equivalent:

- [ ] **CLI** (`Main.py`): interactive menus, `--batch`, `--dry-run`,
  `--quiet`, `--version`, `--help`, keyboard shortcuts, fzf fuzzy search.
  rs `main()` takes no arguments.
- [ ] **Analytics dashboard** (local usage stats; §8.4).
- [ ] **Scan game library** menu action and **injection menu** (reached in
  Advanced only via the Linux AppList alias).
- [ ] **Offline Mode Fix** (`loginusers.vdf` flag toggle, USER_GUIDE menu).
- [ ] **Download UserGameStatsSchema** (achievements schema for offline play).
- [ ] **Workshop/mod-update checking** flows described in USER_GUIDE
  (slots removed, §8.2).
- [ ] **Tor fallback** for manifest fetching (deferred in rs by design),
  **ManifestHub API-key** manifest path (rs freelua uses public ManifestHub
  repos, no key-based client), **Pixeldrain** crack downloads (only inside
  the removed-workshop/`apply_game_crack` paths).
- [ ] **Backup machinery**: pre-change file backups with retention count
  (`sff/backup.py`, `save_backups/` for settings/config) — rs backs up
  `config.vdf` only.
- [ ] **Recent-files tracking** (`recent_files.json`) as a user feature
  (rs scans `saved_lua` as evidence but keeps no recents list).

---

## 10. LumaCore extras missing beyond the rs gate

rs installs LumaCore (Release only) from the gate. The Python Auto LC Setup
modal additionally has:

- [ ] Installed/latest **version display** + Check for updates +
  update-available banner (rs computes this at startup, logs it, never
  shows it).
- [ ] **Release/Debug variant picker** (rs core supports `LcVariant::Debug`;
  the gate hard-codes Release).
- [ ] **Deactivate LumaCore** (`lumacore_deactivate`; rs only via NSIS
  uninstaller prompt).
- [ ] **Block Steam updates** prompt/button in the setup flow
  (`steam.cfg` inhibition, §5 `steam_updates`).
- [ ] **Runtime manifest acquisition settings** (enable flag + ordered
  source list Free/Hubcap/Ryuu ×3 + saved-key status + save/refresh/
  retry-last-manifest). Partial: rs syncs `[manifest_update]` into
  `lumacore.toml` from settings keys on key-save/install, with no UI (§3.3).
- [ ] Steam-path browse inside the LC modal; GreenLuma/legacy cleanup
  messaging. (Core install steps themselves — GreenLuma removal, DLL
  placement, pattern prewarm — are present in rs.)

---

## 11. Appendix — bridge-slot map (Python slot → rs)

179 slots in `sff/gui/web_bridge.py`. Grouped verdicts; "Present" = rs
equivalent exists (§2), "Partial" = reduced/internal version, "Missing" =
no rs counterpart, "Dead" = §8.

- **Window/mode plumbing** (`signal_ready`, `window_minimize/maximize/
  is_maximized/close`, `get_ui_mode`, `set_ui_mode`): mostly N/A in rs (the
  rs window is always-maximized with close-to-tray/quit handling; no
  minimize or is-maximized query, no Advanced mode to switch — the
  `ui_mode` key only round-trips opaquely). The custom titlebar these slots
  serve is dead in Python anyway (§8.6), and several have no JS caller.
- **Present**: `simple_search`, `simple_download_game`, `simple_check_key`,
  `simple_check_hubcap`, `simple_check_ryuu`, `simple_remove_provider_key`,
  `install_lumacore` (Release only; no variant param in UI),
  `lumacore_check_update` (backend check present; result never displayed —
  §10), `toggle_online_fix`, `launch_game`, `open_url`, `open_steam_install`,
  `save_ryuu_key`, `steam_running` (internal probe), `browse_steam_path`
  (first-run folder picker only; no Settings repoint),
  `fixes_list_games`, `fixes_start`, `fixes_cancel`, `fixes_open_download`,
  `fixes_supply_file` (zip-only in rs), `library_list_games`/`load_library`/
  `refresh_library`, `delete_game`, `fetch_library_images` (rs library rows
  fetch and show covers via its own cover chain; strategy differs),
  `_scan_installed_games`/`get_installed_games_for` (internal equivalents).
- **Partial**: `search_games` (Store-page catalog search vs rs Simple
  suggestions), `get_cover_urls` (per-result fetch; Python's batch
  canonical/hashed-asset API deliberately dropped), `connect_store` (Hubcap
  save+validate; no StoreApiClient connection state), `store_disconnect`
  (`hubcap_disabled` honored by probe, never settable in rs UI),
  `get_stored_api_key` (internal only; UI shows masked presence),
  `test_ryuu_api_key` (folded into save-verify + startup probe; no
  standalone Test button), `download_game_fastest`/`download_game_with_source`
  (Windows provider-source add via Steam only; no local/branch/
  request-update params), `import_local_lua` (building blocks exist —
  `bundle_from_zip_bytes`/`install_lua_to_steam` — but no picker or entry
  point), `get_launch_option_status` (per-managed-game state only),
  `get_applist_games` (library list, no Update-All modal), `restart_steam`
  (kill half only — no relaunch), `get_platform`/`get_app_version`
  (implicit), `app_update_check` (present as a startup notify-only check;
  no manual button, no apply/skip), `set_setting`/`get_setting` (typed core
  API present; no generic JS bridge by design), `get_all_settings` (load
  internally; UI exposes 5 toggles + Hubcap/Ryuu rows only),
  `get_steam_libraries` (internal scan list; no picker UI),
  `steam_is_running` (same internal probe), `get_game_list` (no Advanced
  alias), `open_archive_dialog` (fixes zip picker only), `browse_game_folder`
  (steam-folder picker only), `extract_vdf_keys` (VDF parser + key writer
  exist internally; no user-facing extractor), `refresh_store_metadata`/
  `warm_store_metadata`/`update_store_lists` (rs has no dataset refresh:
  packed embedded metadata + local writable cache loaded once at boot;
  no `all_games.txt`/`games.json` name cache — rs never reads/writes
  `all_games.txt` — and no manual button),
  `manifest_runtime_get/save/retry` (write-only `[manifest_update]` sync on
  key save/install; no get/save/retry slot or panel),
  `provider_update_now` (no dataset refresh task in rs; no manual button),
  let-updates backend (`update_pins::set_game_allow_update` +
  `ensure_helper_installed` exist; no slot callers in the app).
- **Missing**: `search_games_file`, `get_games_file_info`, `update_games_file`
  (the `all_games.txt` game list the Steam-home picker uses),
  `validate_game_files` (no JS caller; DDMod verify), `get_game_platforms`,
  `get_app_depots`, `fetch_depot_history`, `fetch_depot_filetree`,
  `download_game_version`, `download_game_version_native`,
  `download_older_version_auto`, `download_game_ddmod`, `download_dlc_free`,
  `dlc_check_get_list`, `run_game_action`, `run_game_action_outside`,
  `create_start_menu_entry`, `fix_game`, `revert_game`, `goldberg_status`,
  `get_fix_game_list`, `get_bundled_tool_path`, all `scan/backup/
  restore_cloud_save(s)`, `scan_all_save_locations`,
  `backup_all_save_locations`, `scan_backup_root`, `restore_save_location`,
  `get/set_custom_save_paths`, `check_game_update`, `set_game_update_override`,
  `let_updates_list_games`, `let_updates_set_helper`, `let_updates_apply`,
  `let_updates_add_game`, `get_game_update_override`, `set_game_update_check`,
  `get_game_update_state`, `get_game_branches`, `refresh_game_branches`,
  `ryuu_request_branch`, `get_crack_info`, `apply_game_crack` (slot-level;
  CrakFiles apply exists only as the separate rs Fixes flow),
  `check_lua_folder_migration`, `migrate_lua_folder`,
  `lua_folder_migration_dismiss`,
  `download_queue_enqueue/get_state/pause/resume/remove/cancel/resume_item/
  retry/clear_finished`, `download_cancel_active`, `download_pause_active`,
  `lure_fix_acf`, `open_log_window`, `open_migration_wizard`,
  `copy_to_clipboard` (as a feature), `steam_updates_get_state`,
  `steam_updates_set_state`, `lumacore_deactivate`, `get_disk_usage`,
  `provider_contribute_preview/submit`, `provider_reset_submitted`,
  `get_provider_cache_status`, `linux_setup_now`, `fix_slssteam_hash`,
  `patch_gaming_mode`, `is_steamos`, `enable_deck_safe_mode`,
  `get_webui_translations`, `browse_ddmod_download_folder`,
  `browse_steam_path` (Settings context; first-run picker is Present above),
  `open_file_dialog`, `open_exe_file_dialog`, `browse_image_file`,
  `browse_custom_background_file`, `export_settings_file`,
  `import_settings_file`, `import_depot_manifest_html`,
  `set_custom_background`, `clear_custom_background`, `open_lua_file_dialog`,
  `open_manifest_folder_dialog`, `open_folder_scan`,
  `enqueue_dropped_files`, `enqueue_dropped_blobs`, `run_bulk_import`,
  `cancel_bulk_import`, `get_recent_lua_files`, `get_storage_paths`,
  `get_avatar_base64`, `set_global_avatar`, `toggle_music` (slot has no JS
  caller; mute rides `run_game_action`), `get_gse_identity`,
  `gdrive_authorize`, `gdrive_status`, `dump_achievement_diagnostic`,
  `set_active_library` (rs always scans all libraries).
- **Dead**: `generate_gbe_token`, `open_workshop`, `download_workshop_item`,
  `workshop_auto_import`, `workshop_bypass_download` (explicit "removed"
  stubs). Orphaned slots with no JS caller in the tree (Python-internal or
  dead): `download_queue_pause_item`, `warm_store_metadata`,
  `validate_game_files`, `toggle_music`, `open_exe_file_dialog`,
  `run_bulk_import`, `dump_achievement_diagnostic`, `get_storage_paths`,
  `set_game_update_override`, `get_game_update_override`,
  `set_game_update_check`, `fetch_library_images`, `window_*`.

Backend subsystems with no rs counterpart: `sff/downloads/{native_downloader
(file-download engine only; its manifest decryption is ported),
depot_downloader,dotnet_utils,filetree}.py`, `sff/store/{older_version,
ddmod_launcher}.py`, `sff/game/fix_game/*`, `sff/game/{steamauto,
start_menu,game_specific(outside-Steam)}.py`,
`sff/dlc_unlockers/*`, `sff/cloud/*`, `sff/linux/*`, `sff/migration/*`,
`sff/manifest/{depot_history,html_manifest_import,collections,update_check}.py`,
`sff/network/{pixeldrain,provider_quota,ryuu_availability}.py`,
`sff/analytics.py`, `sff/recent_files.py`, `sff/image_cache.py` (rs caches
covers in-process only), `sff/backup.py`, `sff/uri_handler.py`,
`sff/ui/{midi,notifications}.py`. Rs counterparts exist for:
`steam_path`/`storage/{vdf,acf}`, `lua/provider` cascade,
`manifest/crypto+identity` (decrypt/inspect), `manifest_watcher/preserver`,
`lumacore/*` (setup subset), `game/launch_options` (online-fix subset),
`game/crack_fix` (fixes index/apply subset), `core/storage/settings`.
