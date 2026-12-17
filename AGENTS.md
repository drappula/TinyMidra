# AGENTS.md

NeoMidra (Rust port): native Windows reimplementation of the Python app's
**Simple UI only**. Design authority: `docs/superpowers/specs/2026-12-12-neomidra-rust-port-design.md`;
task history: `docs/superpowers/plans/2026-12-12-neomidra-rust-port.md`. Manual verification: `docs/ACCEPTANCE.md`.

## Layout and boundaries

- Three crates, one-way deps: `crates/core` (`neomidra-core`: settings/secrets, Steam
  discovery, VDF/ACF storage, library, removal, online-fix, update pins, LumaCore,
  fixes engine, preserver) → `crates/providers` (`neomidra-providers`: datasets,
  Steam search, Hubcap/Ryuu clients, probe, freelua cascade, manifest
  decrypt, install-to-Steam, add-game) → `crates/app` (bin `neomidra`: Iced shell).
- Core must not depend on providers or Iced. Providers must not depend on Iced.
- The Python tree at `../NeoMidra` is the behavioral truth for every transliterated
  flow. Read it read-only; never edit it from this repo. Its module names map almost
  1:1 onto Rust files (`sff/lua/provider.py` → provider clients, `simple.js` → app screens).

## Commands

**Start the app (dev):**
```powershell
cargo run -p neomidra      # or: just run
```
Packed embedded metadata answers from frame 1; dev opt-level=1 keeps iced init snappy.

**Run tests:**
```powershell
cargo test --workspace --locked              # full gate; providers suite is the slow one
cargo test -p neomidra-core <test_name>      # focused: -p neomidra-providers / -p neomidra likewise
just test                                    # same as workspace test
```

**Build the Windows setup file:**
```powershell
cargo build --release --locked -p neomidra   # produces target\release\neomidra.exe (thin LTO, stripped); or: just build-release
& "C:\Program Files (x86)\NSIS\makensis.exe" "$PWD\crates\app\packaging\installer.nsi"   # __FILEDIR__ needs an absolute script path; relative path doubles it
```
Setup output: `crates\app\packaging\NeoMidra-0.1.0-Setup.exe`. `makensis` is not on PATH;
override the version with `/DVERSION=x.y.z`.

**Checks:**
```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked   # warn-only by design (pre-existing backlog); do not mass-fix
powershell -NoProfile -File scripts/check-license-headers.ps1   # GPL header gate (CI runs it)
just check                                   # fmt-check + clippy + headers + tests (just binary optional; raw cargo above is equivalent)
```

Toolchain is pinned (`rust-toolchain.toml`, channel 1.100.1 + rustfmt/clippy); rustup
auto-installs it. Windows 11 only — the workspace does not build on Linux
(`winreg`/`windows` cfgs, keyring native features).

## Hard constraints (break these and you break users' installs)

- **Settings compatibility is byte-level.** `settings.bin` lives **beside the exe**
  (`data_dir()` = exe parent, never a profile/AppData dir), MessagePack, and must stay
  readable by the Python app and vice versa: opaque-preserving (unknown keys round-trip
  verbatim with original types), migration-on-load to `_version = "1.1.0"` (newer files
  left untouched), corrupt/unreadable ≠ missing (io-error reads must NOT be overwritten
  by migration write-back). Secrets are NaCl SecretBox ciphertext; master key from OS
  keyring service `sff_tool` / account `master_key`, file fallback `.sff_encryption_key`
  beside `settings.bin`. `keyring` is pinned to v3 (v4 API restructured) — don't bump casually.
- **Never whole-map save from a stale instance.** `Settings::save` merges dirty/deleted
  keys onto a fresh reload under a process-wide lock (background tasks load fresh
  instances and hold them across awaits). Bypass paths (writing the map directly) will
  erase just-saved provider keys. New mutation paths must go through `set_*`/`clear`.
- **Steam on-disk contract:** lua → `config/stplug-in/{app_id}.lua`; manifests →
  `depotcache/` mirrored to `config/depotcache/` AND staged to `<data_dir>/manifests/`
  under canonical `{depot}_{gid}.manifest` names (the preserver restores from staging —
  add-game must stage, as fixes does); depot keys → `config/config.vdf`
  `InstallConfigStore/Software/Valve/Steam/depots/{id}/DecryptionKey`, add-if-absent,
  backup to `config.vdf.backup` first. Multi-library roots come from
  `steam_path::libraries()` (reads `config/libraryfolders.vdf` first — Python truth —
  then `steamapps/` fallback).
- **UI parity is literal:** copy, layout metrics, tokens, keyboard/Esc/focus behavior
  come from `../NeoMidra/sff/webui/{index.html,css/simple.css,js/simple.js,js/library_simple.js,js/fixes.js}`
  and `../NeoMidra/DESIGN.md`. When a plan sketch conflicts with those files, the files win.
- **Zip-only archives** (workspace `zip` dep is deflate-only by design): `.rar`/`.7z`
  and exotic codecs must fail loudly into existing error paths, never silently succeed.
- **Update check** compares `drappula/NeoMidra-rs` releases only (never the Python repo),
  notify-only (never replaces the binary), and skips entirely on dev builds
  (`0.0.0` version or `debug_assertions`).
- **Iced is pinned exactly** (`=0.14.0` in `crates/app/Cargo.toml`). Don't bump without
  instruction; 0.14 buttons have no `Status::Focused` — keyboard focus is the tracked
  `FocusTarget` ring in `screens/home.rs`, reuse it for new controls.

## Gotchas agents miss

- **Verify transliteration details in the Python source, not the plan.** The plan/briefs
  were wrong several times and Python won every time, e.g.: `libraryfolders.vdf` lives in
  `config/`; online-fix logic is in `launch_options.py` (real file
  `userdata/<sid3>/config/localconfig.vdf`), not `online_fix.py`; the freelua cascade is
  `get_freelua` (GitHub mirrors), luastools belongs to the download-time cascade;
  AppList removal deletes the Lua (keeps ACF); a downloading game reports `busy`, never
  `downloading`; title size is the CSS clamp, not the plan's 34px.
- **Generation-guard every spawn that can outlive its screen.** Search, provider flow,
  key checks and fixes stages all use generation tokens captured at spawn and dropped on
  mismatch — copy that pattern for any new async work; stale completions attaching to a
  new flow/game has bitten three separate times.
- **VDF semantics:** `storage::vdf` preserves duplicates/order; `get`/`get_mut` are
  **last-match** (Python dict parity), rendering preserves all duplicates. Parse depth
  is capped at 128 (`TooDeep`) — don't raise it casually.
- **`Metadata` embedded base is packed, cache overlays are not.** Boot uses
  `Metadata::embedded()` (static `.pack` blobs, binary-search lookups, zero parse);
  only writable-cache JSON layers parse, in the background overlay task. Regenerate
  packs with `cargo run -p neomidra-providers --example pack_metadata` after seed
  changes (deterministic output). Still share one `Arc<Metadata>`; never per-screen.
- **Tests must be hermetic:** tempdir fake Steam trees + wiremock only; never live
  network, real keys, or the real Steam install. Two known traps: `Settings` tests must
  seed the mock keyring (never touch the developer's Credential Manager), and
  `list_games`/`delete_game` scan the real exe-dir/cwd `saved_lua` roots (ambient pollution possible).
- **GUI smoke guardrail:** pre-arm an in-script kill timer before launching; never click
  Install/flow-to-install or save real keys against the real Steam/settings (a Task 23
  smoke installed Portal into the real tree during screenshot latency). View-only,
  clean exit, no leftover processes.
- **Logging is a convention, not decoration:** silent decisions (fallbacks, retries,
  verdicts, swallowed errors) need `tracing::debug!` breadcrumbs and long flows need
  step-entry logs; warn only for user-visible/data-loss failures. Never log secret
  material (keys, tokens, message payloads). `debug.log` sits beside the exe.
- **Headers are machine-checked:** every `.rs` file starts with the exact 17-line GPL
  block (`Copyright (c) 2025-2026 drappula (https://github.com/drappula)`);
  `scripts/check-license-headers.ps1` fails CI otherwise.

## Known accepted divergences (don't "fix" without checking the ledger)

Zip-only archives; no Advanced UI/CLI/Linux/`midra://` handler; Tor fallback deferred;
key contributor excluded (preserver included); check-and-notify-only updates; static
"…" spinners; dropdown flows under the field (iced `Stack` clamp); no screen-reader
tree (Iced 0.14 limitation); tray has no Recent Games submenu or balloons. Full list with
rationale: `README.md` (v1 limits) and `docs/ACCEPTANCE.md` (manual-verification items).
