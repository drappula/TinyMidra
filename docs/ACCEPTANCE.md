# NeoMidra Rust port — maintainer acceptance checklist

Manual verification for a release candidate, on Windows 11 with a
real Steam install. Part A mirrors the spec's Success criteria
(`docs/superpowers/specs/2026-12-12-neomidra-rust-port-design.md`,
items 1–6) as runnable steps. Part B collects the deferred
manual-verification items accumulated across the port's reviews —
things the unit suite cannot cover (live Steam mutation, tray/OS
behavior, real keys, real DPAPI, real releases).

## How to run this checklist

- Record for the run: build commit SHA, date, machine, Windows
  build, Steam install path, and whether LumaCore was installed
  before starting. Mark each item **Pass / Fail / Blocked** with
  notes (screenshot the failure; keep the `debug.log` lines beside
  the exe).
- Several items mutate a real Steam install (LumaCore install,
  Online Fix Steam-kill, library removes, fix applies). Run them
  only where the machine's Steam state allows it, with no downloads
  in flight, and prefer a throwaway game where a step says so.
  Where a step cannot run on this machine, mark it Blocked with the
  reason — never fake a pass.
- Before any item that touches settings or the Steam path, back up
  `settings.bin` and `.sff_encryption_key` from beside the exe, and
  restore them afterwards.

---

## Part A — spec success criteria

### 1. LumaCore gate

> A fresh start with no LumaCore offers Install LumaCore from the
> gate and installs it; with LumaCore present, search is available
> immediately.

- [ ] Machine with **no** LumaCore in the Steam folder: launch →
      the setup row replaces search, Install LumaCore is offered,
      FAQ rows expand/collapse one at a time.
- [ ] Machine **with** LumaCore present: launch → search is
      available immediately, no gate.
- [ ] The actual Install click-through on a live Steam install is
      item 7 below (run it there; do not click Install against a
      Steam install you are not willing to change).

### 2. Search and provider add-game paths

> Searching finds games with covers/DRM badges; adding a game
> succeeds through each provider path (Free, Hubcap, Ryuu —
> including wrong/dead-key recovery and the chooser when none has
> the game), and the game appears in Steam ready to download.

- [ ] Search a known game: cover art loads (fallback chain if a
      cover 404s), DRM badge correct, an installed result offers
      Remove instead of download. A numeric query resolves
      straight to that App ID, as in Python.
- [ ] Add the same game via **Free**: cascade completes, Ready →
      Open Steam, and Steam shows the game ready to download.
- [ ] Add a game via **Hubcap** with a valid key saved in Settings.
- [ ] Add a game via **Ryuu** with a valid key saved in Settings.
- [ ] (If DepotBox is the only configured key) the initial chain
      starts at DepotBox and the add completes.
- [ ] **Wrong-key recovery:** enter a wrong Hubcap/Ryuu key where
      the flow prompts for one — the key is rejected, the dead key
      is removed/not counted as keyed, and the flow re-prompts or
      falls through instead of failing the add.
- [ ] **Dead-key recovery:** with a previously-flagged dead key
      saved, the cascade skips that provider and still completes
      via the remaining providers (the startup-probe side of this
      is item 9).
- [ ] **Chooser:** pick a game no configured provider has → the
      provider chooser appears with the ranked choices; choosing
      one continues the add.
- [ ] Each added game appears in Steam (library/queue) ready to
      download; canceling mid-add leaves no half-added entry.

### 3. Library: status, Play/Install, Online Fix, removes

> Library lists previously added games with correct status;
> Play/Install work; Online Fix toggles with Steam closed
> automatically; all remove modes behave as in Python.

- [ ] Library lists the games added in item 2 (plus any previously
      added) with the correct status chip per game
      (not downloaded / downloading / update required / busy /
      incomplete / ready).
- [ ] **Play** launches the game (`steam://rungameid/<id>`).
- [ ] **Install** opens the game's Steam install page
      (`steam://install/<id>`) and Steam starts the download.
- [ ] **Online Fix toggle** (Steam already closed) flips the
      setting for the game and it persists across an app restart;
      toggling against a *running* Steam is item 17.
- [ ] **Remove modes**, one throwaway game per mode:
  - *Remove everything* — game files, manifest files, and the
    Steam entry are gone.
  - *Remove manifests only* — game leaves Steam and its manifests
    are deleted; the game files stay on disk.
  - *Remove game files only* — the game folder is deleted and the
    game is marked not installed; its manifests are kept, so
    installing again reuses them.

### 4. Community fixes end-to-end

> A community fix applies end-to-end (both download paths) and
> cancels cleanly.

- [ ] **Automatic download path:** pick a managed game with an
      available fix → Apply → stages advance (checking → manifests
      → downloading with %/MB/s → extracting) → done; the fix's
      files are present in the game folder and the game starts.
- [ ] **Manual-file path:** use "I have the file" / the browser
      manual-download fallback → supply the zip via the file
      picker → same extraction and done state.
- [ ] **Cancel:** start an apply on a large/slow fix and cancel —
      the stage reports cancelled, the app stays responsive, no
      extraction lock or partial state blocks a retry, and the
      retry then completes.
- [ ] A fix whose manifests differ from the game's ACF is item 14.

### 5. Settings persistence and the Python upgrade

> Settings toggles persist across restarts in the
> Python-compatible `settings.bin`; Hubcap and Ryuu keys
> save/verify/remove; an upgraded install keeps its existing keys
> and Steam path.

- [ ] Flip each Settings toggle (auto update check, close to tray,
      hide store images, show adult games — stored inverted as in
      Python — and Online Fix presence), restart, and confirm all
      five keep their values in `settings.bin` beside the exe.
- [ ] Hubcap key: save via the guided wizard (verified before it
      persists), masked display afterwards; Remove clears it.
- [ ] Ryuu key: same save/verify/remove cycle. (DepotBox key too
      if configured.)
- [ ] **Python → Rust upgrade on the same `settings.bin`:** back
      up the Python install folder's `settings.bin` +
      `.sff_encryption_key`, put the Rust `neomidra.exe` in that
      folder (or install over it with item 18's installer), launch
      → existing Steam path, toggles and keys are intact, no
      first-run flow, and unknown Python-era keys survive a later
      settings save.
- [ ] DPAPI credential file present after a key save: item 11.

### 6. Test suite, standalone binary, visual parity

> `cargo test` passes for core/providers/app suites; the release
> binary runs without Python, PyQt, or a WebView. A side-by-side
> visual pass against the Python Simple UI matches (UI parity).

- [ ] `cargo test --workspace --locked` is green at the release
      commit SHA (record the SHA).
- [ ] Launch `target\release\neomidra.exe` with the Python app
      closed: no `python*`/`PyQt*` helper processes appear, and
      the window is not a WebView (no WebView2 child processes).
- [ ] **Side-by-side visual pass** against the Python Simple UI,
      screen by screen: search results, add-game flow states
      (including key prompt and chooser), LumaCore gate, Settings,
      key guide, Library (incl. remove-mode page), Fixes stages,
      toasts/notices. Layout, copy, colors and focus behavior
      match. Accepted deviations only: no Advanced UI link (there
      is no Advanced UI to link to) and native wheel scrolling.
- [ ] Explorer shows the NeoMidra icon on the release exe (also
      covered by item 18).

---

## Part B — deferred manual-verification items

### 7. Live LumaCore Install click path

The gate's Install button against a real Steam install. Run **only**
if the maintainer machine's Steam state allows it (a Steam install
with no LumaCore and nothing downloading); otherwise record it as a
maintainer step still owed and mark Blocked with that reason.

- [ ] On the no-LumaCore machine from item 1, click
      **Install LumaCore** and let it run: progress lines advance,
      Steam is closed by the installer when required, and it
      finishes with the installed outcome.
- [ ] On success the panel closes, a forced re-check runs, the
      gate clears and search becomes available without relaunching.
- [ ] Steam folder afterwards contains `LumaCore.dll`,
      `LumaCorePayload.dll`, `xinput1_4.dll`, and
      `bin\lcoverlay.dll`; `lumacore\status.json` and
      `lumacore.toml` are written.
- [ ] Restart the app: LumaCore still detected, search immediate.
- [ ] Optional cancel pass (fresh machine again): cancel
      mid-install → Steam still usable, gate still offered,
      retry installs cleanly.

### 8. Tray creation failure and retry

Tray creation is attempted at window open; on failure the app
retries every 3 s for up to 5 min (100 attempts), then logs one
"system tray unavailable after 300s of retries — giving up" warning
and continues tray-less (close then quits instead of hiding). The
permanent wrong-thread failure branch is code-path only and is not
manually reproducible.

- [ ] Normal boot: tray icon appears with the NeoMidra tooltip;
      right-click menu shows Show / Hide / Quit (interactions in
      item 13).
- [ ] **Failure → recovery** (test VM or sacrificial profile):
      end `explorer.exe` (Task Manager) *before* launching the app
      → app still opens and works, `debug.log` shows
      `system tray unavailable…` warnings, and closing the window
      quits the app (no tray to hide to). Restart `explorer.exe`
      → the tray icon appears within ~3 s **without** relaunching
      the app (`debug.log`: tray creation retry succeeded).
- [ ] Optional, timeboxed on a VM: leave the shell tray absent for
      the full 5-minute budget → exactly one give-up warning in
      `debug.log`, app keeps running tray-less.

### 9. Startup probe against real keys (dead-flag + notice)

The probe runs ~3 s after launch against the real provider APIs.

- [ ] Save an intentionally **wrong** Hubcap (or Ryuu) key, restart
      the app, wait past the probe: a notice names that provider's
      key as rejected, and the provider no longer counts as keyed
      in the add-game cascade.
- [ ] Inspect `settings.bin` beside the exe: the corresponding
      `hubcap_key_dead` / `ryuu_key_dead` flag is persisted.
- [ ] Save the **valid** key again: the dead flag clears, and the
      next restart shows no notice for that provider.
- [ ] (Optional) With networking down, the probe must **not** set
      a dead flag — an unknown verdict leaves the flag untouched.

### 10. Pattern prewarm: ready vs missing cache

Prewarm runs ~8 s after launch when the Steam path is known (and
LumaCore is installed — without `LumaCore.dll`/`xinput1_4.dll` in
the Steam folder it is a complete no-op). A cache entry counts as
**ready** purely by existing and being non-empty: the file is named
`<sha256 of the current Steam DLL>.toml` under
`<Steam>\lumacore\pattern` (e.g. SHA-256 of `steamclient64.dll`;
compute it with `(Get-FileHash <Steam>\steamclient64.dll -Algorithm
SHA256).Hash.ToLower()`), and its age/content are NOT validated.

- [ ] **Control case (ready = no rewrite):** back up
      `<Steam>\lumacore\pattern`, then age/alter one existing
      non-empty SHA-named `.toml` (note its timestamp/hash first).
      Launch the app and wait past the prewarm delay. Expected:
      the file is **not** rewritten (content/timestamp unchanged)
      and `debug.log` shows the prewarm finishing with no write
      for it (`pattern prewarm done (… wrote=0 …)` if the other
      entries are also ready) — the internal "Pattern cache
      ready" verdict. A tester who expects aging alone to trigger
      a refresh will see a false Fail; that is not how "ready" is
      defined.
- [ ] **Rewrite case (missing/empty = fetch + write):** delete
      that SHA-named `.toml` (or truncate it to zero length).
      Launch again and wait past the delay. Expected: the file is
      recreated non-empty from the remote pattern source and
      `debug.log` shows `pattern prewarm done (… wrote>=1 …)`,
      with the UI responsive throughout. Repeat once with the
      zero-length variant if you only tested deletion.
- [ ] Delete the pattern cache entirely and repeat: prewarm
      recreates what it needs. Restore your backup afterwards if
      you need the old state.

### 11. Real DPAPI credential sync, end to end

Also runnable headlessly on a Windows dev box:
`cargo test -p neomidra-core real_dpapi -- --ignored`
(real `CryptProtectData`/`CryptUnprotectData` roundtrip).

- [ ] Save a Hubcap or Ryuu key in Settings → confirm
      `<Steam>\lumacore\provider_credentials.dat` exists and
      `lumacore.toml` references it.
- [ ] The `.dat` must be ciphertext: searching its bytes for the
      plaintext key finds nothing. (Decryption only succeeds as
      the same Windows user — that is the DPAPI guarantee.)
- [ ] Remove the key in Settings → the `.dat`/toml are re-synced
      (updated or removed) to match; restart and confirm the
      provider reads as unkeyed in the cascade.

### 12. Folder picker on a missing-Steam-path boot

Needs a boot where Steam discovery finds nothing: a VM/scratch
profile with no Steam registry entry, or the Steam registry path
backed up and temporarily removed — **restore it afterwards**.
(If registry discovery still finds Steam, this item is Blocked on
this machine; say so rather than forcing it.)

Use a scratch copy of the exe folder (no `settings.bin`) so the
real install is untouched.

- [ ] Launch → first-run screen ("Steam installation path could
      not be found…") — no crash, no partial startup jobs.
- [ ] **Choose Steam folder**, then **Cancel** the picker → the
      app exits (Python parity), leaving no settings behind.
- [ ] Relaunch, choose a folder that is **not** a Steam root →
      the warning `Invalid path — The selected folder does not
      appear to be a Steam installation (no steamapps folder).`
      shows and the app stays on the first-run screen.
- [ ] Relaunch, choose the real Steam folder → the app proceeds
      to Search, persists the path (restart boots straight in),
      and double-clicking Choose while the picker is open does
      not stack a second dialog.

### 13. Tray left-click Show and second-instance activation

- [ ] With *close to tray* on: close the window → it hides to the
      tray (process alive, tray icon remains). **Left-click** the
      tray icon → the window is shown and foregrounded;
      double-click does the same.
- [ ] Right-click menu: **Hide NeoMidra** hides again,
      **Show NeoMidra** brings it back, **Quit NeoMidra** really
      exits (process gone; relaunch works — the single-instance
      mutex was released).
- [ ] **Second instance, hidden state:** hide to tray, then launch
      `neomidra.exe` again (shortcut or a copy of the exe) → the
      hidden window is restored/foregrounded, the second process
      exits promptly, and exactly one NeoMidra process remains.
- [ ] Same check with the window visible: second launch foregrounds
      the existing window and exits; no second window appears.

### 14. Differing-manifest fix, end to end (Task 11b risk item)

The manifests sub-flow that publishes pins when a fix's bundled
manifests differ from the game's recorded ACF depots/gids. Needs a
maintainer-known fix+game pair where they actually differ; if none
is available, mark Blocked with that reason — do not substitute a
non-differing fix and pass it.

- [ ] Before applying, record the game's App ID, the fix name, and
      the ACF depot/gid values it currently records.
- [ ] Apply the fix → the manifests stage reports installing the
      manifests this fix needs; `setManifestid` pins for the
      bundled depot/gids land in the game's stplug-in Lua, the ACF
      error state clears, and the expect-gids wait completes
      before the update lock.
- [ ] Steam downloads the game with the pinned manifests; the fix
      extracts; the game launches.
- [ ] Contrast pass: a fix whose manifests already match applies
      without the republish stage doing anything visible.
- [ ] (Unit-suite anchor: `apply_fix_differing_manifests_publishes_pins_and_waits_for_gids`.)

### 15. Exotic-codec zip behavior (deflate-only diet)

The Rust build reads deflate/stored zip members only; bzip2/LZMA
members and `.rar`/`.7z` archives degrade to per-entry skips or the
unsupported-format error instead of extracting (Python extracts
all of them). This item characterizes that behavior live — record
the exact stage/error text and `debug.log` lines; the pass
condition is graceful, app stays responsive, nothing half-applies
silently.

- [ ] Prepare three small test archives of the same payload (e.g.
      with 7-Zip): deflate zip, bzip2 zip, LZMA zip. Use a
      throwaway managed game and the Fixes **manual-file** path.
- [ ] Deflate zip: applies fully (control case).
- [ ] Bzip2 and LZMA zips: observe and record the outcome — the
      app must not crash or hang, and any extracted/skipped state
      must match what the stage text reports.
- [ ] A `.rar` or `.7z` fix entry reports unsupported-format and
      leaves the game folder untouched.

### 16. Self-update re-check once NeoMidra-rs releases exist

The check runs at startup (when `auto_update_check` is on and the
build version is not the `0.0.0` dev placeholder) against
`drappula/NeoMidra-rs` releases and shows a notice bar — it never
replaces the binary. Until that repo has releases, parts (a)/(c)
are the live branches and (b) is Blocked-by-release.

- [ ] **(a) No newer release:** launch → no notice; `debug.log`
      records the check completing with no newer release (a 404
      before the first release is also a logged no-op, not an
      error dialog).
- [ ] **(b) Remote branch:** maintainer publishes a repo release
      tagged higher than the build's version → relaunch → the
      update notice bar shows the tag, **Open** goes to that
      release's page, **Dismiss** hides it for the session.
- [ ] **(c) Opt-out:** with *auto update check* off in Settings,
      relaunch → no notice and the log shows the check skipped.
- [ ] **(d) Forced branches:** after a LumaCore install, the
      forced re-check refreshes the gate without relaunch (item
      7); and with `lumacore_last_check` aged out in
      `settings.bin`, startup forces a remote LumaCore probe that
      refreshes `lumacore_latest_version`/`lumacore_last_check`.

### 17. Online Fix toggle against a running Steam (Steam-kill path)

Run only with no Steam downloads in flight — toggling will close
Steam. Restore the game's original Online Fix state and relaunch
Steam at the end.

- [ ] Start Steam, then in Library toggle Online Fix for a game →
      the "Steam must be closed to proceed." flow appears and
      Steam is closed automatically (`steam.exe` gone); NeoMidra
      stays responsive and the toggle then applies.
- [ ] Relaunch Steam → the game's Online Fix presence matches the
      new toggle state (fresh-read of the setting, not a stale
      in-memory value).
- [ ] Toggle back the same way to restore the original state.

### 18. Installer end to end

Build: `cargo build --release --locked -p neomidra`, then
`makensis crates\app\packaging\installer.nsi` (output:
`crates\app\packaging\NeoMidra-<VERSION>-Setup.exe`).

- [ ] Setup offers `%LOCALAPPDATA%\NeoMidra` by default; the
      components page lists only NeoMidra (required) and the two
      shortcut options — no .NET/VC++ runtime sections.
- [ ] Install with both shortcuts: Desktop and Start Menu
      shortcuts target `%LOCALAPPDATA%\NeoMidra\neomidra.exe` with
      the NeoMidra icon; the finish-page **Launch NeoMidra**
      checkbox starts the app.
- [ ] Install dir contains `neomidra.exe`, `NeoMidra.ico`, and
      `Uninstall.exe`; Add/Remove Programs shows NeoMidra with
      version, publisher, icon, and a working uninstall string.
- [ ] No `midra://` handler is registered (`reg query
      HKCU\Software\Classes\midra` → not found) and no Python/.NET
      prerequisite is prompted for.
- [ ] **Upgrade:** run setup again over an install whose folder
      holds a `settings.bin` (ideally a Python-era one, item 5) —
      the app is stopped cleanly if running, files are replaced,
      and settings/keys survive.
- [ ] **Dedicated-folder guards:** picking a folder not named
      `NeoMidra` prompts to append `\NeoMidra` (No returns to the
      picker); if the registry InstallDir no longer points at a
      `NeoMidra` folder containing the exe, the uninstaller aborts
      and deletes nothing.
- [ ] **Uninstall:** removes the install folder, both shortcuts,
      and the ARP/registry entries, and offers the LumaCore-file
      cleanup prompt for the Steam folder (answer **No** unless
      cleanup is the point of the test). Quiet uninstall (`/S`)
      also works. Note the uninstall wipes the install folder
      including `settings.bin`, same as the Python installer.

---

## Sign-off

| Item | Result (Pass/Fail/Blocked) | Notes / log refs |
|---|---|---|
| 1. LumaCore gate | | |
| 2. Search + provider adds | | |
| 3. Library + removes | | |
| 4. Fixes end-to-end | | |
| 5. Settings + Python upgrade | | |
| 6. Tests + visual parity | | |
| 7. Live LumaCore install | | |
| 8. Tray failure/retry | | |
| 9. Real-key probe | | |
| 10. Prewarm stale cache | | |
| 11. DPAPI sync | | |
| 12. Folder-picker boot | | |
| 13. Tray Show + second instance | | |
| 14. Differing-manifest fix | | |
| 15. Exotic-codec zips | | |
| 16. Self-update branches | | |
| 17. Online Fix Steam-kill | | |
| 18. Installer end to end | | |

Tester: __________  Date: __________  Build SHA: __________
