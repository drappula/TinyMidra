# NeoMidra Rust Port Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Port every Simple UI feature of NeoMidra to a native Rust application (Iced) on Windows, with the UI reproduced 1:1, byte-compatible `settings.bin`, and the Python app's on-disk Steam contract unchanged.

**Architecture:** Cargo workspace with three crates mirroring the Python layers: `neomidra-core` (settings/secrets, Steam path discovery, VDF/ACF storage, library scan, online-fix, update pins, LumaCore install + credential sync, fixes engine, manifest preserver), `neomidra-providers` (bundled datasets, Steam search, Hubcap/Ryuu/DepotBox clients, free-lua cascade, manifest decryption, install-to-Steam, add-game orchestration), and `neomidra` app binary (Iced shell whose screens are state machines transliterated from `simple.js`, `library_simple.js`, `fixes.js`). Dependencies flow one-way: app → providers → core. All network/blocking work runs as Iced `Task`s calling plain async functions in core/providers; progress returns as Messages.

**Tech Stack:** Rust 2024, Iced `=0.14.0` (features `tokio`, `image`), tokio, reqwest (rustls), rmp-serde (MessagePack), crypto_secretbox (NaCl), keyring, prost (Steam protobuf wire formats), aes/cbc (RustCrypto), zip, toml_edit, winreg, windows (DPAPI + named mutex), notify, rfd, open, tray-icon, sysinfo, tracing + tracing-appender, wiremock + tempfile (tests).

**Spec:** `docs/superpowers/specs/2026-12-12-neomidra-rust-port-design.md`

## Global Constraints

- Windows only in v1. No Linux paths (no SLSsteam, no ACF writing, no .NET bootstrap); platform code stays behind the small seams named in tasks so Linux can slot in later.
- Iced pinned `iced = "=0.14.0"`; if a named 0.14.0 feature does not exist, stop and report rather than floating the version.
- Every new `.rs` file starts with the GPL header block (exact text in Task 1, Step 3).
- Settings storage is byte-compatible with Python: MessagePack map at `<exe-dir>/settings.bin` (`sff_data_dir()` is the exe parent — `std::env::current_exe()` parent), atomic temp-file + rename write, migration on load to `_version = "1.1.0"`, opaque-preserving (unknown keys round-trip verbatim, values and types).
- Secrets: NaCl SecretBox ciphertext bytes in the map; master key from OS keyring service `sff_tool`, account `master_key` (base64 32-byte key), file fallback `.sff_encryption_key` beside `settings.bin`, mirroring `sff/core/secret_store.py` exactly (including always-write-file behavior).
- On-disk Steam contract unchanged: lua at `Steam/config/stplug-in/{app_id}.lua`, manifests at `Steam/depotcache/` (synced to `Steam/config/depotcache/`), depot keys registered as `ConfigVDFWriter` does today.
- UI reproduced 1:1: copy, layout metrics, tokens, and behavior from `sff/webui/index.html` Simple sections, `sff/webui/css/simple.css`, `DESIGN.md`, `simple.js`, `library_simple.js`, `fixes.js`. English copy verbatim.
- Zip-only archive extraction in v1; `.rar`/`.7z` fix entries produce an unsupported-format error.
- Update check is check-and-notify against `https://api.github.com/repos/drappula/NeoMidra-rs/releases/latest` (new Rust repo); dev builds (`CARGO_PKG_VERSION` = `0.0.0`) skip it. No binary replacement.
- No live Hubcap/Ryuu/DepotBox keys or Steam account during the build: fixtures are synthesized (wiremock, tempdirs, captured-bytes fixtures). Live verification is the maintainer-run acceptance checklist (Task 28).
- Fixes constants: index `https://raw.githubusercontent.com/waylayers/game-fixes/refs/heads/main/fixes.json`, 600 s cache TTL, ACF poll 3 s, wait timeout 6 h, max download 256 MiB.
- Simple search endpoint: `https://store.steampowered.com/um/StoreQuery/SearchSuggestions/?input_protobuf_encoded=<base64url>`; Simple path limit 10; numeric queries (≤10 digits) resolve direct to App ID before suggestions; no NSFW filtering on the Simple path.
- Source of truth for every transliterated behavior is the Python module named in the task. Read it before writing the task's code; where this plan and the Python module disagree, the module wins and the plan is wrong — flag it in the task's commit message body.

## Review Focus

1. **Corrupt or foreign `settings.bin`** (truncated MessagePack, `_version` from a newer build, missing `.sff_encryption_key`): expect defaults + a warning log, never a crash loop or a wiped file on load. Pinned in Task 3 (`settings_corrupt_file_resets_to_defaults`, `settings_newer_version_preserved`).
2. **Saved `steam_path` goes stale** (Steam moved/uninstalled): expect validation to fail at startup and the FirstRun picker to appear, not downstream file errors. Pinned in Task 5 (`stale_saved_path_rejected`) and Task 21 (`missing_steam_path_shows_first_run`).
3. **Install interrupted mid-write** (lua written, manifests/key registration missing): expect a retry to overwrite cleanly with no stale mix of old/new files. Pinned in Task 19 (`reinstall_overwrites_partial_install`).
4. **Steam updates or uninstalls the game mid-Fixes-wait**: expect the stage machine to return to waiting/error and never extract over an incomplete install. Pinned in Task 11 (`apply_fix_aborts_when_acf_regresses`).
5. **DPAPI fails during LumaCore credential sync** (wrong user context, OS error): expect key saving to succeed anyway; the sync error is logged, settings are untouched. Pinned in Task 10 (`sync_failure_does_not_block_key_save`).

---

## File map

```
Cargo.toml                          workspace (members: crates/core, crates/providers, crates/app)
.gitignore
assets/NeoMidra.ico, NeoMidra.png   copied from the Python repo (packaging, Task 28)
crates/core/
  Cargo.toml                        deps: serde, rmp-serde, crypto_secretbox, keyring, base64,
                                    winreg, windows (DPAPI), toml_edit, reqwest, zip, tokio,
                                    tokio-util (CancellationToken), notify, tracing, thiserror
  src/lib.rs                        module list + GPL header
  src/secrets.rs                    Task 2: SecretBox compat + keyring/file key loading
  src/settings.rs                   Task 3: opaque msgpack settings + keys::* constants + data_dir()
  src/storage/mod.rs                Task 4: storage module (vdf, acf)
  src/storage/vdf.rs                Task 4: text-VDF parse/serialize, case-insensitive lookup
  src/storage/acf.rs                Task 6: ACF parse → AppState flags → Reason
  src/steam_path.rs                 Task 5: discovery (setting → registry), libraryfolders.vdf
  src/library.rs                    Task 6: installed/managed detection, list_games
  src/remove.rs                     Task 7: delete_game modes
  src/online_fix.rs                 Task 8: localconfig.vdf -onlinefix toggle
  src/update_pins.rs                Task 9: 00_LetUpdate_override + update defaults/locking
  src/lumacore.rs                   Task 10: check/install/prewarm
  src/provider_credentials.rs       Task 10: lumacore.toml merge + DPAPI credentials sync
  src/fixes.rs                      Task 11: fixes index/list/staged apply engine
  src/preserver.rs                  Task 12: depotcache manifest preserver watcher
crates/providers/
  Cargo.toml                        deps: neomidra-core, reqwest, tokio, serde, serde_json,
                                    prost, aes, cbc, cipher, flate2, zip, base64, tracing;
                                    dev: wiremock, tempfile
  src/lib.rs                        shared types: ProviderKind, Availability, KeyVerdict,
                                    LuaBundle, ManifestFile, ProviderError
  src/datasets.rs                   Task 13: embedded gz datasets + writable cache merge/refresh
  assets/*.gz, assets/ryuu_flags.json   copied from Python store_metadata/ + fallback depotkeys
  src/steam_search.rs               Task 14: StoreQuery suggestions + numeric AppID resolve
  src/hubcap.rs                     Task 15: Hubcap client
  src/ryuu.rs                       Task 15: Ryuu client
  src/depotbox.rs                   Task 15: DepotBox client
  src/probe.rs                      Task 16: startup key probe (flag writes)
  src/freelua.rs                    Task 17: free endpoint cascade → LuaBundle
  src/manifest.rs                   Task 18: manifest section parse + AES decrypt (crypto.py)
  src/install.rs                    Task 19: install_lua_to_steam transliteration
  src/add_game.rs                   Task 20: per-source orchestration used by the app cascade
crates/app/
  Cargo.toml                        package `neomidra`; deps: iced =0.14.0, neomidra-core,
                                    neomidra-providers, tokio, rfd, open, tray-icon, sysinfo,
                                    tracing, tracing-appender, windows (mutex), reqwest
  build.rs                          Task 28: embed NeoMidra.ico (winresource)
  packaging/installer.nsi           Task 28: NSIS installer (adapted from Python installer.nsi)
  src/main.rs                       entry point: single-instance, logging, steam-path gate, iced::run
  src/theme.rs                      Task 21: DESIGN.md Simple tokens as Iced theme
  src/state.rs                      Task 21: App state, Screen/Panel enums, Message enum (grows per task)
  src/single_instance.rs            Task 21: named-mutex guard + second-instance activation stub
  src/tray.rs                       Task 21: tray-icon show/hide/quit
  src/screens/home.rs               Task 22: search home + results + remove-from-search
  src/screens/provider_flow.rs      Task 23: add-game cascade state machine
  src/screens/settings_screen.rs    Task 24: toggles + provider key rows
  src/screens/key_guide.rs          Task 24: Get-key wizard
  src/screens/library.rs            Task 25: Library panel
  src/screens/fixes.rs              Task 26: Fixes panel
  src/screens/lumacore_gate.rs      Task 27: LumaCore install panel
  src/startup.rs                    Task 27: startup kicks (warmup, prewarm, probe, update notice, DB refresh timer)
docs/ACCEPTANCE.md                  Task 28: maintainer manual-acceptance checklist
README.md                           Task 28: build/run/packaging notes
```

Test convention: unit tests live in-module under `#[cfg(test)]` unless a task says otherwise. Run commands from the workspace root. Commits use Conventional Commits; one commit per task unless a step says otherwise.

### Task 1: Workspace scaffold

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `crates/core/Cargo.toml`, `crates/core/src/lib.rs`, `crates/providers/Cargo.toml`, `crates/providers/src/lib.rs`, `crates/app/Cargo.toml`, `crates/app/src/main.rs`
- Copy: `../NeoMidra/NeoMidra.ico` → `assets/NeoMidra.ico`, `../NeoMidra/NeoMidra.png` → `assets/NeoMidra.png`

**Interfaces:**
- Produces: workspace with members `crates/core` (`neomidra-core`), `crates/providers` (`neomidra-providers`), `crates/app` (bin `neomidra`); empty `lib.rs`/`main.rs` that compile.

- [ ] **Step 1: Initialize git and workspace manifests**

Root `Cargo.toml`:
```toml
[workspace]
resolver = "2"
members = ["crates/core", "crates/providers", "crates/app"]

[workspace.package]
edition = "2024"
license = "GPL-3.0-or-later"
version = "0.1.0"
```
`.gitignore`: `/target`, `settings.bin`, `.sff_encryption_key`, `debug.log`, `*.tmp`. Crate manifests with `[package] name/version.workspace = true`, `edition.workspace = true`, path dep `neomidra-providers` → `neomidra-core`, app → both. Copy the two asset files (PowerShell `Copy-Item`).

- [ ] **Step 2: GPL header and stub sources**

Every `.rs` file starts with this exact block (the Python repo's header, `//` comments):
```rust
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
```
`core/src/lib.rs` and `providers/src/lib.rs` contain only the header plus `//!` crate doc line. `app/src/main.rs` contains header + `fn main() {}`.

- [ ] **Step 3: Run build to verify**

Run: `cargo build`
Expected: PASS, three crates compile, `target/debug/neomidra.exe` exists and exits 0.

- [ ] **Step 4: Commit**

```bash
git init
git add Cargo.toml .gitignore assets crates docs
git commit -m "chore: scaffold rust workspace"
```
(`docs/` at this point holds the approved spec and this plan — commit them too.)

### Task 2: Secret storage (NaCl SecretBox + keyring compat)

**Files:**
- Create: `crates/core/src/secrets.rs`
- Modify: `crates/core/src/lib.rs`, `crates/core/Cargo.toml`

**Interfaces:**
- Consumes: Task 1 workspace.
- Produces:
```rust
pub struct Secrets { /* 32-byte key */ }
impl Secrets {
    pub fn load_or_create(data_dir: &Path) -> std::io::Result<Self>;
    pub fn encrypt(&self, plaintext: &str) -> Vec<u8>;      // nonce(24) || mac+ciphertext, PyNaCl SecretBox format
    pub fn decrypt(&self, ciphertext: &[u8]) -> Option<String>; // None on any failure (mirrors Python)
}
```

- [ ] **Step 1: Write the failing tests**

In `secrets.rs` under `#[cfg(test)]`:
```rust
#[test]
fn secrets_roundtrip_with_file_key() {
    let dir = tempfile::tempdir().unwrap();
    // fixed key file: base64 of [7u8; 32]
    std::fs::write(dir.path().join(".sff_encryption_key"), base64_of([7u8; 32])).unwrap();
    let s = Secrets::load_or_create(dir.path()).unwrap();
    let ct = s.encrypt("hubcap-test-key");
    assert_eq!(ct.len(), 24 + 16 + b"hubcap-test-key".len());
    assert_eq!(s.decrypt(&ct).as_deref(), Some("hubcap-test-key"));
    assert_eq!(s.decrypt(&ct[..ct.len() - 1]), None);
}
#[test]
fn secrets_missing_key_file_is_created() {
    let dir = tempfile::tempdir().unwrap();
    let s = Secrets::load_or_create(dir.path()).unwrap();
    assert!(dir.path().join(".sff_encryption_key").exists());
    assert_eq!(s.decrypt(&s.encrypt("x")).as_deref(), Some("x"));
}
```
Cross-language fixture: generate one captured ciphertext with the Python venv and commit it as a test constant:
`..\NeoMidra\.venv\Scripts\python.exe -c "import base64; from sff.core.secret_store import SecretBox; k=bytes([7]*32); print(base64.b64encode(SecretBox(k).encrypt(b'hubcap-test-key')).decode())"` run from the Python repo root. Add `secrets_decrypts_pynacl_fixture` asserting the pasted base64 decrypts to `"hubcap-test-key"` under the `[7u8;32]` key. (The keyring path is not exercised in tests — force the file fallback by using a temp data dir and a bogus keyring backend via `keyring` crate's mock store feature in dev if available, else the file-key test above covers the fallback branch.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core secrets`
Expected: FAIL — `Secrets` not defined / compile error.

- [ ] **Step 3: Implement `Secrets` in `crates/core/src/secrets.rs`**

Transliterate `sff/core/secret_store.py` `_load_or_create_secret_key` order exactly: (1) try OS keyring service `sff_tool` account `master_key`, base64-decode the stored value; (2) on miss/error, read `<data_dir>/.sff_encryption_key` (base64) if present; (3) else generate 32 random bytes, write the file (base64; on Windows set FILE_ATTRIBUTE_HIDDEN via `SetFileAttributesW` from the `windows` crate, ignore failures), then try keyring set. Note Python also always saves the file fallback even when the keyring worked — mirror that: after obtaining a key from any source, ensure the file contains it. `encrypt`/`decrypt` use `crypto_secretbox::SecretBox` with the XSalsa20-Poly1305 construction (PyNaCl-compatible); `decrypt` returns `None` on any error.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core secrets`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): secretbox settings-compatible secret storage"
```

### Task 3: Settings (opaque MessagePack map + migration + key accessors)

**Files:**
- Create: `crates/core/src/settings.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Secrets` (Task 2).
- Produces:
```rust
pub fn data_dir() -> PathBuf;    // current_exe() parent (sff_data_dir semantics)
pub struct Settings { /* opaque map + Secrets + path */ }
impl Settings {
    pub fn load(data_dir: &Path) -> Settings;                 // never fails; corrupt → empty + warn log
    pub fn save(&self) -> Result<(), SettingsError>;          // atomic temp + rename
    pub fn get_bool(&self, key: &str, default: bool) -> bool; // bool → itself; strings (any case): "true"/"1"/"yes"/"on" → true, "false"/"0"/"no"/"off" → false; else default
    pub fn set_bool(&mut self, key: &str, v: bool);
    pub fn get_string(&self, key: &str) -> Option<String>;
    pub fn set_string(&mut self, key: &str, v: &str);
    pub fn get_secret(&self, key: &str) -> Option<String>;    // decrypts; None if absent/undecryptable
    pub fn set_secret(&mut self, key: &str, v: &str);
    pub fn clear(&mut self, key: &str);
    pub fn is_key_dead(&self, dead_key: &str) -> bool;        // bool true OR string eq_ignore_case "true"
    pub fn steam_path(&self) -> Option<PathBuf>;
    pub fn ryuu_key(&self) -> Option<String>;                 // ryuu_api_key, else legacy ryuu_key
    pub fn raw_get(&self, key: &str) -> Option<&rmp_serde::value::Value>; // tests/round-trip checks
}
pub mod keys { pub const STEAM_PATH: &str = "steam_path"; /* …see Step 3 list… */ }
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn settings_corrupt_file_resets_to_defaults() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.bin"), b"\xde\xad\xbe\xef garbage").unwrap();
    let s = Settings::load(dir.path());
    assert_eq!(s.get_string("steam_path"), None);
    assert!(s.get_bool("auto_update_check", true)); // caller default applies
}
#[test]
fn settings_newer_version_preserved() {
    // write a msgpack map {_version: "9.9.9", some_future_key: 42} via rmp_serde in the test,
    // load, save, reload raw bytes: some_future_key == 42 still present, _version untouched "9.9.9"
}
#[test]
fn settings_unknown_keys_roundtrip_verbatim() {
    // map {ui_mode: "advanced", window_geometry: [1,2,3], flag_str: "False", flag_bool: false}
    // load → set_bool("close_to_tray", false) → save → raw reload: all four keys byte-identical values
}
#[test]
fn settings_migration_runs_on_load() {
    // empty map file → load → raw_get("_version") == "1.1.0",
    // raw_get("provider_contribute_keys") == true, raw_get("provider_enrich_steam_metadata") == true
}
#[test]
fn settings_secret_and_dead_key_semantics() {
    // set_secret("morrenus_key", "abc"); save; reload; get_secret == Some("abc")
    // set raw bool true for "hubcap_key_dead" → is_key_dead true
    // set raw string "True" for "ryuu_key_dead" → is_key_dead true; "False" → false
    // legacy: only "ryuu_key" secret set → ryuu_key() returns it
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core settings`
Expected: FAIL — `Settings` not defined.

- [ ] **Step 3: Implement `Settings` in `crates/core/src/settings.rs`**

Map type: `rmp_serde::value::Value` map (preserve insertion order is not required; verbatim values/types are). Load: read `<data_dir>/settings.bin`; missing/empty → empty map; undecodable → empty map + `tracing::warn!` (mirrors Python reset-to-defaults). Migration (`migrate_settings` transliteration): if `_version != "1.1.0"`: insert `provider_contribute_keys=true`, `provider_enrich_steam_metadata=true` when absent; set `_version="1.1.0"`; **write back immediately** (Python writes on load) — except when loaded version is *newer* than `1.1.0` (lexicographic compare like Python's `< "1.1.0"` branch): leave map and file untouched (pinned by `settings_newer_version_preserved`). Save: serialize msgpack to temp file in same dir (`settings.<rand>.tmp`), `rename` over `settings.bin`. `keys` constants (storage names from `sff/core/structs.py`, verbatim): `steam_path`, `morrenus_key`, `hubcap_key_dead`, `hubcap_disabled`, `ryuu_api_key`, `ryuu_key`, `ryuu_key_dead`, `depotbox_key`, `depotbox_key_dead`, `hide_store_images`, `close_to_tray`, `auto_update_check`, `store_block_nsfw`, `onlinefix_show_presence`, `manifest_preserve`, `manifest_update_enabled`, `manifest_update_sources`, `lumacore_installed_version`, `lumacore_latest_version`, `lumacore_last_check`, `last_skipped_version`, `provider_contribute_keys`, `provider_enrich_steam_metadata`, `auto_enable_updates_new_games`, `let_update_helper_disabled`, `provider_last_update_hubcap`, `provider_last_update_ryuu`, `provider_last_update_depotbox`, `_version`. (If any name above is absent from `structs.py`, use the Python name and note it in the commit body.) Secret accessors go through `Secrets` (Task 2) loaded from the same data dir.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core settings`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): opaque-preserving settings with python migration"
```

### Task 4: Text VDF storage (parse / serialize / targeted mutation)

**Files:**
- Create: `crates/core/src/storage/mod.rs`, `crates/core/src/storage/vdf.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Produces:
```rust
pub enum VdfValue { Str(String), Table(Vec<(String, VdfValue)>) }
pub fn parse(text: &str) -> Result<VdfValue, VdfError>;
pub fn render(v: &VdfValue) -> String;   // quoted keys/values, tab indent, Steam-style like Python `vdf` dumps
impl VdfValue {
    pub fn get(&self, key: &str) -> Option<&VdfValue>;        // case-insensitive
    pub fn get_mut(&mut self, key: &str) -> Option<&mut VdfValue>;
    pub fn as_str(&self) -> Option<&str>;
    pub fn as_table(&self) -> Option<&Vec<(String, VdfValue)>>;
}
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn vdf_parses_libraryfolders() {
    let v = parse("\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Steam\"\n\t}\n}\n").unwrap();
    assert_eq!(v.get("LIBRARYFOLDERS").unwrap().get("0").unwrap().get("Path").unwrap().as_str(), Some("C:\\Steam"));
}
#[test]
fn vdf_roundtrip_preserves_entries() {
    let src = "\"AppState\"\n{\n\t\"appid\"\t\t\"400\"\n\t\"StateFlags\"\t\t\"4\"\n}\n";
    let v = parse(src).unwrap();
    let again = parse(&render(&v)).unwrap();
    assert_eq!(again.get("appstate").unwrap().get("stateflags").unwrap().as_str(), Some("4"));
}
#[test]
fn vdf_mutation_keeps_siblings() {
    let mut v = parse("\"a\" { \"b\" \"1\" \"c\" \"2\" }").unwrap();
    *v.get_mut("A").unwrap().get_mut("c").unwrap() = VdfValue::Str("9".into());
    assert_eq!(v.get("a").unwrap().get("b").unwrap().as_str(), Some("1"));
    assert_eq!(v.get("a").unwrap().get("c").unwrap().as_str(), Some("9"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core vdf`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement the parser/renderer**

Hand-rolled recursive descent for Steam text VDF: quoted and bare tokens, `{`/`}` nesting, `//` comments skipped, escape handling matching the Python `vdf` package's reader (read `sff/core/storage/vdf.py` usage sites to confirm no conditional/edge syntax is relied on — if a site uses features beyond this grammar, extend minimally and add a test). Renderer: `"key"\n{\n\t…\n}` with tab indentation, `"key"\t\t"value"` leaf lines (Steam/Python style), trailing newline. Duplicate keys preserved in order (Vec).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core vdf`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): text vdf parser and renderer"
```

### Task 5: Steam path discovery + library folders

**Files:**
- Create: `crates/core/src/steam_path.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `Settings::steam_path` (Task 3), `storage::vdf` (Task 4).
- Produces:
```rust
pub fn validate(path: &Path) -> bool;                    // is_dir && <path>/steamapps is_dir
pub fn find(settings: &Settings) -> Option<PathBuf>;     // saved (validated) → registry (validated) → None
pub fn libraries(steam_path: &Path) -> Vec<PathBuf>;     // [steam_path] + libraryfolders.vdf "path" entries (existing dirs), steam_path first
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn stale_saved_path_rejected() {
    let dir = tempfile::tempdir().unwrap(); // no steamapps/ inside
    let mut s = Settings::load(dir.path());
    s.set_string("steam_path", dir.path().to_str().unwrap());
    assert!(!validate(dir.path()));
    match find(&s) { None => {}, Some(p) => assert!(validate(&p), "find must never return the stale path") }
}
```
(Write it deterministically: assert `find(&s)` returns `None` **or** a path that passes `validate` — never the stale dir.) Plus:
```rust
#[test]
fn valid_saved_path_wins() { /* temp steam root with steamapps/ → find returns it */ }
#[test]
fn libraries_includes_primary_and_vdf_entries() { /* fixture libraryfolders.vdf with two paths, one missing on disk → only existing, primary first */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core steam_path`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement in `crates/core/src/steam_path.rs`**

`validate`: mirror `sff/steam_path.py:validate_steam_path`. `find`: setting first (validated), then Windows registry mirror of `sff/registry_access.py:find_steam_path_from_registry` (read it for exact hives/keys — HKCU `Software\Valve\Steam` value `SteamPath` expected; use `winreg`), validated. `libraries`: parse `<steam>/steamapps/libraryfolders.vdf` via Task 4; collect each numbered entry's `path`, keep existing dirs, primary first, de-duplicated. Linux finder code from Python is **not** ported (Windows-only v1).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core steam_path`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): steam path discovery and library folders"
```

### Task 6: ACF status + library scan

**Files:**
- Create: `crates/core/src/storage/acf.rs`, `crates/core/src/library.rs`
- Modify: `crates/core/src/storage/mod.rs`, `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `storage::vdf` (Task 4), `steam_path::libraries` (Task 5).
- Produces:
```rust
pub enum Reason { NotDownloaded, Downloading, UpdateRequired, Busy, Incomplete, Ready }
impl Reason { pub fn key(&self) -> &'static str; } // "not_downloaded" | "downloading" | "update_required" | "busy" | "incomplete" | "ready"
pub fn status_for(steam_paths: &[PathBuf], app_id: &str) -> (bool, Reason); // (ready, reason)
pub struct InstalledInfo { pub installed: bool, pub managed: bool, pub path: PathBuf }
pub fn installed_games_for(steam_paths: &[PathBuf], app_ids: &[String]) -> HashMap<String, InstalledInfo>;
pub struct LibraryGame { pub app_id: String, pub name: String, pub path: PathBuf, pub installed: bool, pub ready: bool, pub reason: Reason, pub online_fix: bool }
pub fn list_games(steam_paths: &[PathBuf]) -> Vec<LibraryGame>;
```

- [ ] **Step 1: Write the failing tests**

Build a tempdir fake Steam tree in the test (`steamapps/appmanifest_400.acf` with `StateFlags`, `config/stplug-in/400.lua`, `depotcache/401.manifest`, `config/localconfig.vdf` via Task 8's fixture shape — for the online_fix flag, seed a LaunchOptions containing `-onlinefix`):
```rust
#[test]
fn acf_reason_mapping_matches_python() {
    // StateFlags 4 (fully installed) → (true, Ready)
    // StateFlags with StateDownloading bit → (false, Downloading)
    // no ACF file → (false, NotDownloaded)
    // use the exact flag values from sff/core/storage/acf.py AppState in fixtures
}
#[test]
fn installed_and_managed_detection() {
    // 400: ACF + lua → installed && managed
    // 401: manifest only, no ACF → !installed && managed
    // 402: nothing → neither
}
#[test]
fn list_games_carries_status_and_online_fix() { /* seeded tree → one row, ready/Reason::Ready, online_fix true */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core library`
Expected: FAIL — modules missing.

- [ ] **Step 3: Implement `acf.rs` + `library.rs`**

ACF parse via Task 4 VDF (case-insensitive `AppState` table; read `name`, `installdir`, `StateFlags`). Reason mapping: transliterate the logic in `sff/gui/bridges/fixes_bridge.py` (`_REASON_TEXT`, `_BUSY_FLAGS`, and the function that derives reason from `AppState` flags — read it and copy the precedence; the JS labels in `fixes.js`/`library_simple.js` are the six `Reason::key()` strings). Managed detection: mirror the bridge behind `get_installed_games_for` (find it via grep in `sff/gui/bridges/` — lua presence in `config/stplug-in/` and/or manifest presence counts as managed; copy its exact predicate). `installed` = ACF present with installdir existing. `list_games`: every appid that is installed or managed, name from ACF `name` else from lua parse else `App {id}`; `online_fix` via Task 8's predicate **inlined as a localconfig scan** (Task 8 lands next — implement the read helper here and have Task 8 reuse it; to keep tasks independent, Task 6 reads LaunchOptions directly with the same rules Task 8 documents).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core library`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): acf status reasons and managed library scan"
```

### Task 7: Game removal modes

**Files:**
- Create: `crates/core/src/remove.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: Task 6 library scan predicates.
- Produces:
```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RemoveMode { Full, Manifests, Files, AppList }
pub fn delete_game(steam_path: &Path, app_id: &str, game_path: &Path, mode: RemoveMode) -> Result<(), RemoveError>;
```

- [ ] **Step 1: Write the failing tests**

Tempdir Steam tree with game folder, `steamapps/appmanifest_400.acf`, `depotcache/400.manifest`, `config/stplug-in/400.lua`:
```rust
#[test]
fn remove_full_deletes_files_manifests_and_entry() { /* Full → lua, manifest, acf, game dir all gone */ }
#[test]
fn remove_manifests_only_keeps_game_files() { /* Manifests → lua+manifest+acf gone, game dir remains */ }
#[test]
fn remove_files_only_keeps_manifests() { /* Files → game dir + acf gone, manifest+lua remain */ }
#[test]
fn remove_applist_keeps_everything_on_disk() { /* AppList → only the library registration/acf removed (mirror Python), lua+manifest+files remain */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core remove`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `delete_game` in `crates/core/src/remove.rs`**

Transliterate the Python `delete_game` bridge implementation (grep `def delete_game` / `_bridge_delete_game` in `sff/gui/bridges/`; read the whole mode switch incl. lua/manifest cleanup and library-entry removal) — the four modes above map to Python's `full|manifests|files|applist` strings. Missing files are not errors (mirror Python tolerance); log via `tracing::debug!` on swallowed failures. Return `Err` only when `steam_path` itself is unusable.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core remove`
Expected: PASS (4 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): game removal modes full/manifests/files/applist"
```

### Task 8: Online Fix launch-option toggle

**Files:**
- Create: `crates/core/src/online_fix.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `storage::vdf` (Task 4).
- Produces:
```rust
pub fn is_enabled(steam_path: &Path, app_id: &str) -> bool;
pub fn set_enabled(steam_path: &Path, app_id: &str, enabled: bool) -> Result<(), OnlineFixError>;
pub fn active_steam_id3(steam_path: &Path) -> Option<String>; // most-recent user from loginusers.vdf, mirror Python choice
```

- [ ] **Step 1: Write the failing tests**

Fixture `config/localconfig.vdf` with `UserLocalConfigStore/software/Valve/Steam/apps/400/LaunchOptions "-novid"` and `config/loginusers.vdf` with two users (older + `Timestamp`-newest):
```rust
#[test]
fn toggle_adds_and_removes_onlinefix_token() {
    // set_enabled(400, true) → LaunchOptions == "-novid -onlinefix" (order per Python)
    // is_enabled → true; set_enabled(400, false) → "-novid" only; siblings untouched
}
#[test]
fn toggle_creates_launch_options_when_missing() { /* apps/401 without entry → created with -onlinefix */ }
#[test]
fn active_user_is_newest_loginusers_entry() { /* mirrors sff/game/online_fix.py selection rule */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core online_fix`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement in `crates/core/src/online_fix.rs`**

Transliterate `sff/game/online_fix.py`: active SteamID3 selection from `loginusers.vdf`, case-insensitive navigation (`UserLocalConfigStore` → `software` → `Valve` → `Steam` → `apps` → `{appid}` → `LaunchOptions`), token add/remove of `-onlinefix` (exact-spacing rules from Python — read it; do not invent), atomic-ish rewrite via Task 4 render. Caller is responsible for closing Steam first (app Task 25); this module only edits files.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core online_fix`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): online fix launch option toggle"
```

### Task 9: Update pins (LetUpdate override + new-game defaults + locking)

**Files:**
- Create: `crates/core/src/update_pins.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: Task 4 VDF (only if a pinned format needs it — most work is text lines), `Settings` keys (Task 3).
- Produces:
```rust
pub fn migrate_override_format(steam_path: &Path) -> bool;              // 00_LetUpdate_override.lua old→new format; true if rewritten
pub fn apply_new_game_update_default(steam_path: &Path, app_id: &str, enabled: bool); // per sff/game/auto_update_defaults.py
pub fn set_game_allow_update(steam_path: &Path, app_id: &str, allow: bool);          // per sff/lua/update_pins.py
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn override_migration_rewrites_old_format_only() { /* old-format fixture → migrated=true, new-format fixture → false, content matches Python's migrated shape */ }
#[test]
fn allow_update_false_pins_game_lua_and_override() { /* fixture stplug-in luas + 00_LetUpdate_override.lua → pin lines/exclusions present; true removes them */ }
#[test]
fn new_game_default_applies_when_enabled() { /* enabled=true → pin applied for the new app; enabled=false → untouched */ }
```
Build fixtures by copying the exact lua line shapes from `sff/lua/update_pins.py` tests/fixtures if present in the Python repo, else from the functions' string literals.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core update_pins`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement in `crates/core/src/update_pins.rs`**

Transliterate, in order: `sff/game/update_prompt_override.py:migrate_old_format` (startup, unless `let_update_helper_disabled` setting — caller in app checks the setting; this fn just migrates), `sff/game/auto_update_defaults.py:apply_new_game_update_default`, `sff/lua/update_pins.py:set_game_allow_update` (discovers pin lines across the game's lua files plus the global override exclusions — copy its discovery rules). These are text-rewrite functions: read whole file, rewrite lines per Python, write back only when changed.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core update_pins`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): update pin subsystem transliteration"
```

### Task 10: LumaCore — check, install, prewarm, credential sync

**Files:**
- Create: `crates/core/src/lumacore.rs`, `crates/core/src/provider_credentials.rs`
- Modify: `crates/core/src/lib.rs`, `crates/core/Cargo.toml` (add `windows` with `Win32_Security_Cryptography` + `Win32_System_Threading` features if needed here, `toml_edit`)

**Interfaces:**
- Consumes: `Settings` (Tasks 2–3), `zip` crate.
- Produces:
```rust
pub struct LcStatus { pub installed: Option<String>, pub latest: Option<String>, pub update_available: bool }
pub async fn check_update(settings: &mut Settings) -> LcStatus;   // persists lumacore_* keys; installed from setting/file probe per Python
pub async fn install(steam_path: &Path, progress: &(dyn Fn(String) + Sync)) -> Result<(), LumacoreError>;
pub struct PrewarmOutcome { pub complete: bool, pub wrote: usize, pub absent: Vec<String> }
pub fn prewarm_pattern_cache(steam_path: &Path) -> PrewarmOutcome;
pub fn sync_provider_credentials(steam_path: &Path, settings: &Settings) -> Result<(), SyncError>;
pub fn sync_onlinefix_presence(steam_path: &Path, show: bool) -> Result<(), SyncError>;
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn toml_merge_adds_manifest_update_section() {
    // fixture lumacore.toml with an unrelated section + comment → after sync_provider_credentials
    // (DPAPI part stubbed via #[cfg(test)] no-op hook — see Step 3): [manifest_update]
    // credentials_file = "lumacore/provider_credentials.dat", enabled/sources from settings,
    // unrelated section and comment preserved
}
#[test]
fn toml_merge_migrates_legacy_manifest_fetch() { /* legacy key fixture → migrated per provider_credentials.py */ }
#[test]
fn presence_sync_writes_onlinefix_section() { /* → toml [onlinefix] show_presence = true/false */ }
#[test]
fn sync_failure_does_not_block_key_save() {
    // steam_path = tempdir WITHOUT write permission simulation: use a file-as-dir path so writes fail;
    // assert sync_provider_credentials returns Err AND settings.set_secret+save still round-trips
}
#[test]
fn prewarm_reports_absent_for_empty_steam_dir() { /* empty temp steam → complete=false, absent contains steamclient+steamui (mirror Python return) */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core lumacore`
Expected: FAIL — modules missing.

- [ ] **Step 3: Implement `lumacore.rs` + `provider_credentials.rs`**

Transliterate from `sff/lumacore/lumacore_setup.py` + `auto_setup.py`: version check (installed version source + GitHub latest release of `drappula/LumaCore`, `lumacore_installed_version`/`lumacore_latest_version`/`lumacore_last_check` settings writes), install (download release zip asset → extract only `xinput1_4.dll`, `LumaCore.dll`, `LumaCorePayload.dll` into `steam_path`, remove legacy GreenLuma files and `dwmapi.dll` — exact filename list from `auto_setup.py`), progress strings forwarded to the closure at the same points Python logs them. `prewarm_pattern_cache`: transliterate `prewarm_pattern_cache_if_missing` (line 385) returning `(complete, wrote, absent)` as `PrewarmOutcome`.
Credential sync (`sff/network/provider_credentials.py`): merge `lumacore.toml` with `toml_edit` — set `[manifest_update] credentials_file/enabled/sources`, `ryuu_credential_type`, migrate legacy `manifest_fetch` (read the module for exact keys/order), preserve comments; write `lumacore/provider_credentials.dat` = DPAPI `CryptProtectData(plaintext, "LumaCore provider credentials v1", None, None, None, 1)` via `windows` crate (same args as the pywin32 call at line 198), file ACL restricted to current user mirroring Python. Plaintext payload format: read the module's serialization function and mirror byte-for-byte. **Testability seam:** put the DPAPI call behind `fn protect(data: &[u8]) -> Result<Vec<u8>, SyncError>`; under `#[cfg(test)]` replace with identity-with-prefix so TOML tests run anywhere; the real `CryptProtectData` path is exercised only by the manual acceptance (Task 28), never by captured fixtures (DPAPI output is user-bound).
`sync_onlinefix_presence`: set `[onlinefix] show_presence` in the same toml (module line ~262).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core lumacore`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): lumacore install, pattern prewarm, credential sync"
```

### Task 11: Fixes engine (index, list, staged apply)

**Files:**
- Create: `crates/core/src/fixes.rs`
- Modify: `crates/core/src/lib.rs`, `crates/core/Cargo.toml` (add `zip`)

**Interfaces:**
- Consumes: `Settings`, `library` status (Task 6), `update_pins::set_game_allow_update` (Task 9), `steam_path::libraries` (Task 5).
- Produces:
```rust
pub const INDEX_URL: &str = "https://raw.githubusercontent.com/waylayers/game-fixes/refs/heads/main/fixes.json";
#[derive(Clone, Debug, PartialEq)]
pub enum FixStage { Start, Manifests, DownloadRequired{reason: Reason}, WaitingDownload{pct: f32},
    ManualDownload{url: String, name: String}, WaitingFile, Downloading{bytes_done: u64, bytes_total: u64},
    Extracting, Done, Error{message: String}, Cancelled }
pub struct FixesCtx { pub steam_paths: Vec<PathBuf>, pub data_dir: PathBuf,
    pub poll_interval: Duration, pub wait_timeout: Duration }   // defaults 3s / 6h via FixesCtx::new()
pub struct FixGameRow { pub app_id: String, pub name: String, pub ready: bool, pub reason: Reason, pub has_fix: bool }
pub async fn list_games(ctx: &FixesCtx) -> Vec<FixGameRow>;
pub async fn apply_fix(ctx: &FixesCtx, app_id: &str, cancel: CancellationToken,
    mut supply: tokio::sync::mpsc::Receiver<PathBuf>,
    events: tokio::sync::mpsc::Sender<FixStage>) -> Result<(), FixError>;
pub fn steam_install_uri(app_id: &str) -> String;   // format!("steam://install/{app_id}")
```

- [ ] **Step 1: Write the failing tests**

Tempdir Steam tree + tiny in-test zip (built with `zip` crate) as the fix archive; ctx with `poll_interval = 50ms`, `wait_timeout = 2s`; ACF state flipped by the test between polls:
```rust
#[tokio::test]
async fn apply_fix_happy_path_extracts_zip_over_game() {
    // ACF ready from start → stages contain Manifests…Downloading…Extracting…Done;
    // fix file content present in game dir; update_pins lock applied (pin line present)
}
#[tokio::test]
async fn apply_fix_waits_for_download_then_proceeds() {
    // ACF StateDownloading → first stages DownloadRequired{reason: Downloading}/WaitingDownload;
    // flip ACF to ready mid-run → proceeds to Done
}
#[tokio::test]
async fn apply_fix_aborts_when_acf_regresses() {
    // ready → flip back to downloading during Manifests wait → Error, zip NOT extracted, game dir untouched
}
#[tokio::test]
async fn apply_fix_manual_file_path() {
    // index entry flagged manual (mirror Python's manual-download detection) →
    // ManualDownload stage with url/name; test sends supplied path → proceeds → Done
}
#[tokio::test]
async fn apply_fix_cancel_stops_at_stage_boundary() { /* cancel pre-set → Cancelled stage, nothing extracted */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core fixes`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `fixes.rs`**

Transliterate `sff/gui/bridges/fixes_bridge.py` stage semantics (read the whole module; the constants at its top — `_INDEX_TTL_S=600`, `_POLL_S=3`, `_WAIT_TIMEOUT_S=6*3600`, `_MAX_DOWNLOAD_BYTES=256MiB`, browser UA string, `_PARTIAL_SUFFIXES`, `_BUSY_FLAGS` — are copied verbatim into consts). Index fetch/cache in data_dir (10-min TTL, mirror Python cache file handling). `list_games`: intersect index app_ids with Task 6 library rows; `has_fix` from index presence (mirror Python's `has_fix` rule; not-ready games sort last — ordering is the app's job, mirror it here anyway: ready first). `apply_fix` stages in Python order: lock manifests (`set_game_allow_update(false)`) → ACF completeness gate (poll `status_for`, emit DownloadRequired/WaitingDownload with pct from ACF progress fields as Python computes it) → manifests refresh stage → manual-or-auto archive acquisition (auto: download ≤256 MiB with the browser UA, emit Downloading bytes; manual: emit ManualDownload{url,name}, await `supply` OR watch `~/Downloads` for the named file ignoring partial suffixes, whichever Python prefers — copy that precedence) → Extracting (zip only; non-zip → `Error{message}` unsupported-format) → Done. Cancellation checked at every stage boundary and during download chunks. All waits use `ctx.poll_interval`/`wait_timeout` so tests stay fast.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core fixes`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): community fixes engine with staged apply"
```

### Task 12: Manifest preserver watcher

**Files:**
- Create: `crates/core/src/preserver.rs`
- Modify: `crates/core/src/lib.rs`, `crates/core/Cargo.toml` (add `notify`)

**Interfaces:**
- Consumes: `manifests_staging_dir` rule — read `sff/core/utils.py:69+` (`manifests_staging_dir()`) and mirror the exact path computation in a `pub fn staging_dir(data_dir: &Path) -> PathBuf` in this module.
- Produces:
```rust
pub struct PreserverHandle { /* owns watcher + thread */ }
pub fn start(steam_paths: Vec<PathBuf>, staging_dir: PathBuf, enabled: bool) -> Option<PreserverHandle>;
pub fn backup_manifests(steam_paths: &[PathBuf], staging_dir: &Path); // copy depotcache manifests → staging (mirror Python backup step)
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn deleted_manifest_is_restored_from_staging() {
    // temp steam/depotcache/400.manifest + staging copy; start watcher;
    // delete the depotcache file (simulating Steam uninstall wipe);
    // poll up to 5 s: file restored with identical bytes
}
#[test]
fn disabled_preserver_does_not_restore() { /* enabled=false → start returns None; deletion stays deleted */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-core preserver`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement in `crates/core/src/preserver.rs`**

Transliterate `sff/manifest_watcher/` semantics (read the package; copy its debounce/restore rules): `notify` watcher (non-recursive per library `depotcache` dir) on a background thread; on removal of a `*.manifest` file, copy back from staging dir if present there. `backup_manifests` mirrors Python's backup-on-install/uninstall copies into staging. Respect `manifest_preserve` setting at the call site (app), this module takes the bool.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-core preserver`
Expected: PASS (2 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): manifest preserver watcher"
```

### Task 13: Bundled datasets (embed + writable cache merge + refresh)

**Files:**
- Create: `crates/providers/src/datasets.rs`, `crates/providers/assets/` (copied `.gz` files + `ryuu_flags.json`)
- Modify: `crates/providers/src/lib.rs`

**Interfaces:**
- Consumes: `Settings` (Task 3) for refresh timestamps.
- Produces:
```rust
pub struct Metadata { /* parsed maps */ }
impl Metadata {
    pub fn load(data_dir: &Path) -> Metadata;                 // embedded gz + writable cache merge (cache wins)
    pub fn drm_flag(&self, app_id: u32) -> bool;
    pub fn app_name(&self, app_id: u32) -> Option<String>;
    pub fn depot_key_hex(&self, depot_id: &str) -> Option<String>;
}
pub async fn maybe_refresh(http: &reqwest::Client, data_dir: &Path, settings: &mut Settings);
```

- [ ] **Step 1: Copy datasets and write the failing tests**

Copy from the Python working tree (list first, copy all): every file in `../NeoMidra/store_metadata/` and the fallback depotkeys dataset (`fallback_depotkeys.json.gz` — locate via grep in `sff/` for its path/loader) into `crates/providers/assets/`. Embed with `include_bytes!`. Tests:
```rust
#[test]
fn embedded_metadata_loads() { /* Metadata::load(tempdir) → drm_flag/app_name answer for one appid known present in the copied games data (pick from the actual file and pin it) */ }
#[test]
fn writable_cache_overrides_embedded() { /* write a small cache JSON in temp data_dir marking a known appid drm=true → load reflects cache */ }
#[test]
fn depot_key_lookup_from_fallback_db() { /* known depot id from the copied fallback_depotkeys.json.gz → Some(hex 64 chars) */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers datasets`
Expected: FAIL — module missing (or asset files missing).

- [ ] **Step 3: Implement `datasets.rs`**

Mirror the merge/precedence logic in `sff/game_list_fallback.py` + `sff/lua/provider.py` depotkey fallback (read both): embedded gz is the base layer; writable plain-JSON cache in data_dir overrides per-entry; existing Python-install cache files in the same data_dir are reused as-is. `maybe_refresh`: transliterate the provider-DB auto-refresh timer semantics from `sff/gui/web_bridge.py` (check due when `provider_last_update_*` older than 6 h; refresh sources/URLs copied from Python) and stamp the `provider_last_update_*` settings keys. This runs only from the app's 10-minute timer (Task 27).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers datasets`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): embedded datasets with cache merge"
```

### Task 14: Steam search (suggestions + numeric AppID resolve)

**Files:**
- Create: `crates/providers/src/steam_search.rs`
- Modify: `crates/providers/src/lib.rs`

**Interfaces:**
- Consumes: `datasets::Metadata` (Task 13).
- Produces:
```rust
pub struct SearchResult { pub app_id: String, pub name: String, pub drm: bool }
pub async fn search(http: &reqwest::Client, metadata: &Metadata, query: &str, limit: usize) -> Vec<SearchResult>;
pub async fn resolve_app_id(http: &reqwest::Client, metadata: &Metadata, query: &str) -> Vec<SearchResult>;
pub async fn warmup(http: &reqwest::Client);
```

- [ ] **Step 1: Write the failing tests**

Wiremock the two endpoints (shapes copied from `sff/network/steam_search.py` `_parse_results`):
```rust
#[tokio::test]
async fn suggestions_parsed_and_limited() {
    // mock /um/StoreQuery/SearchSuggestions/ → protobuf bytes built from the same field layout
    // _parse_results reads; search(.., "portal", 10) → names/appids as mocked, len ≤ 10, drm from Metadata stub
}
#[tokio::test]
async fn numeric_query_resolves_direct_appid() {
    // resolve_app_id("400") → cache hit path first (Metadata with 400→"Portal") → [{400, Portal, drm per metadata}]
    // cache-miss path: mock appdetails success → name from mock
}
#[tokio::test]
async fn non_numeric_or_long_query_skips_resolve() { /* "portal" and 11-digit numeric → empty vec, no HTTP call */ }
#[tokio::test]
async fn http_failure_yields_empty_not_error() { /* mock 500 → search returns [] */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers steam_search`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `steam_search.rs`**

Transliterate `sff/network/steam_search.py`: `_encode_query` protobuf construction (prost structs with the field numbers that module uses), endpoint `https://store.steampowered.com/um/StoreQuery/SearchSuggestions/?input_protobuf_encoded=` + base64url-no-pad, `Referer: https://store.steampowered.com/` header, `_parse_results` field extraction (app_id/name/thumb field numbers from the module), timeout 6 s, failures → empty vec + `tracing::warn!`. Session reuse: one `reqwest::Client` built by the app and passed in (keep-alive warmup = `warmup()` issuing one cheap request like Python's `warmup()`). **Do not port `_attach_covers`** (data-URI cover fetching): the app's image loader fetches covers from the URL chain itself (Task 22) — the visible result is identical. Numeric resolve mirrors `_appid_search_result` in `store_bridge.py`: digits only, ≤10 chars, `str(int(query))` normalization, name-cache → `https://store.steampowered.com/api/appdetails?appids={id}&l=en` (8 s timeout), then DRM attached from `Metadata` (as the bridge does after both paths).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers steam_search`
Expected: PASS (4 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): steam store suggestions and appid resolve"
```

### Task 15: Provider clients (Hubcap, Ryuu, DepotBox)

**Files:**
- Create: `crates/providers/src/hubcap.rs`, `crates/providers/src/ryuu.rs`, `crates/providers/src/depotbox.rs`
- Modify: `crates/providers/src/lib.rs` (shared types below)

**Interfaces:**
- Produces (in `lib.rs`):
```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProviderKind { Free, Hubcap, Ryuu, DepotBox }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Availability { Current, Outdated, Missing, Unknown }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyVerdict { Ok, Rejected, Unknown }
pub struct ManifestFile { pub name: String, pub bytes: Vec<u8> }
pub struct LuaBundle { pub lua: String, pub manifests: Vec<ManifestFile>, pub depot_keys: std::collections::HashMap<String, [u8; 32]> }
#[derive(Debug, thiserror::Error)]
pub enum ProviderError { #[error("source empty")] SourceEmpty, #[error("key rejected")] KeyRejected, #[error("transport: {0}")] Transport(String) }
```
- Produces (per client, same shape):
```rust
pub struct HubcapClient<'a> { pub http: &'a reqwest::Client }
impl HubcapClient<'_> {
    pub async fn check_key(&self, key: &str) -> KeyVerdict;
    pub async fn availability(&self, key: &str, app_id: &str) -> Availability;
    pub async fn fetch_bundle(&self, key: &str, app_id: &str) -> Result<LuaBundle, ProviderError>;
}
```
(`RyuuClient`, `DepotBoxClient` identically; DepotBox has no `check_key` in Python if absent — mirror the Python surface exactly and note it.)

- [ ] **Step 1: Write the failing tests**

One wiremock test per client operation group (12 small tests total), with request assertions (path, auth header/query param exactly as Python sends) and verdict mapping:
```rust
#[tokio::test]
async fn hubcap_check_key_verdicts() { /* 200-shape → Ok; 401/403-shape → Rejected; 500/timeout-shape → Unknown (use the status/shape rules from provider_credentials.py) */ }
#[tokio::test]
async fn hubcap_availability_mapping() { /* current/outdated/missing payload shapes → Availability::*; garbage → Unknown */ }
#[tokio::test]
async fn hubcap_fetch_bundle_zip_shape() { /* mocked zip bundle (lua + manifest entries built with zip crate) → LuaBundle parsed; empty/not-found shape → SourceEmpty */ }
```
Repeat the trio for Ryuu (`ryuu_availability.py` shapes) and DepotBox (its client module in `sff/lua/provider.py` / `sff/network/` — locate via grep for `depotbox`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers hubcap`
Expected: FAIL — modules missing. (Then ryuu/depotbox filters likewise.)

- [ ] **Step 3: Implement the three clients**

Endpoints, auth headers/params, payload parsing, and error-shape→verdict mappings transliterated from: Hubcap — `sff/network/provider_credentials.py` + Hubcap paths in `sff/lua/provider.py`; Ryuu — `sff/network/ryuu_availability.py` + Ryuu paths in `sff/lua/provider.py`; DepotBox — grep `depotbox` under `sff/` and mirror its client + availability. `fetch_bundle` returns the same `LuaBundle` the free cascade produces (lua text, manifest files, depot keys map — hex-decoded to `[u8;32]`, skipping malformed entries with a debug log). Clients take `&reqwest::Client` and explicit key args; they never read `Settings` (key persistence is the app's job, Task 24).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers`
Expected: PASS (all provider client tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): hubcap, ryuu, depotbox clients"
```

### Task 16: Startup key probe (flag semantics)

**Files:**
- Create: `crates/providers/src/probe.rs`
- Modify: `crates/providers/src/lib.rs`

**Interfaces:**
- Consumes: clients (Task 15), `Settings` (Task 3).
- Produces:
```rust
pub struct ProbeOutcome { pub provider: ProviderKind, pub dead: bool }
pub async fn probe_keys(settings: &mut Settings, hubcap: &HubcapClient<'_>, ryuu: &RyuuClient<'_>, depotbox: &DepotBoxClient<'_>) -> Vec<ProbeOutcome>;
```

- [ ] **Step 1: Write the failing tests**

Wiremock-backed clients (or trait-free stub servers):
```rust
#[tokio::test]
async fn probe_sets_dead_only_on_definite_rejection() {
    // hubcap 401 → settings.is_key_dead(hubcap_key_dead) == true, outcome dead=true
    // ryuu 500 (Unknown) → ryuu_key_dead unchanged (pre-seed true → stays true; pre-seed absent → stays absent)
    // depotbox 200 → depotbox_key_dead cleared
}
#[tokio::test]
async fn probe_skips_providers_without_keys() { /* no keys set → empty outcomes, no HTTP */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers probe`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `probe.rs`**

For each provider with a configured key (Hubcap `morrenus_key`, Ryuu via `Settings::ryuu_key()`, DepotBox `depotbox_key`): run its `check_key`; `Ok` → clear `<p>_key_dead`, `Rejected` → set `<p>_key_dead = true`, `Unknown` → leave untouched. Save settings once at the end if anything changed. Verdict→flag rules are the whole semantics (mirror `sff/gui/web_bridge.py` probe writes; the blocking dialog is **not** ported — app shows a notice from the outcomes, Task 27).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers probe`
Expected: PASS (2 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): startup key probe flag semantics"
```

### Task 17: Free-provider cascade → LuaBundle

**Files:**
- Create: `crates/providers/src/freelua.rs`
- Modify: `crates/providers/src/lib.rs`

**Interfaces:**
- Consumes: `datasets::Metadata` (depotkey DB fallback, Task 13), shared types (Task 15).
- Produces:
```rust
pub async fn fetch_bundle_free(http: &reqwest::Client, metadata: &Metadata, app_id: &str) -> Result<LuaBundle, ProviderError>;
```

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test]
async fn free_cascade_tries_luastools_first_then_mirrors() {
    // wiremock: luastools manifest endpoint returns bundle → used, mirrors not called
    // luastools 404 → next endpoint in the transcribed order is tried (assert request order via mock hit counts)
}
#[tokio::test]
async fn free_cascade_all_miss_is_source_empty() { /* every endpoint 404/empty → Err(SourceEmpty) */ }
#[tokio::test]
async fn free_bundle_lua_generated_with_depotkeys_from_db() { /* lua endpoint shape per Python generator → LuaBundle.lua contains setManifestid/depot lines built from Metadata depot keys (shape from sff/lua/generator.py) */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers freelua`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `freelua.rs`**

Transliterate the fetch order and retry semantics from `sff/lua/endpoints.py` + `sff/manifest/downloader.py` (+ `sff/network/manifest_transport.py`): transcribe the endpoint list **in Python's order** into a const array with a comment citing the source files (luastools manifest endpoint first, then GitHub mirrors / ManifestHub per the spec's port map). **Tor fallback is not ported** (spec decision). Assembly of the bundle (lua text via `sff/lua/generator.py`/`manager.py` transliteration incl. depotkey fallback to `Metadata`, manifest files, depot_keys map) mirrors `sff/lua/provider.py`'s freelua path. HTML/error-page bodies saved as manifests are rejected via `manifest::has_manifest_magic` (Task 18) — call it here for manifest entries.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers freelua`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): free lua cascade bundle fetch"
```

### Task 18: Manifest decryption (crypto.py transliteration)

**Files:**
- Create: `crates/providers/src/manifest.rs`
- Modify: `crates/providers/src/lib.rs`, `crates/providers/Cargo.toml` (add `aes`, `cbc`, `cipher`, `prost`)

**Interfaces:**
- Produces:
```rust
pub fn has_manifest_magic(bytes: &[u8]) -> bool;
pub struct ManifestInfo { pub depot_id: String, pub manifest_gid: String, pub size_on_disk: u64 }
pub fn decrypt_manifest(bytes: &[u8], depot_key: &[u8; 32]) -> Result<ManifestInfo, ManifestError>;
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn manifest_magic_detects_payload_and_html() {
    assert!(has_manifest_magic(&[0xD0, 0x17, 0xF6, 0x71, 0x00])); // little-endian 0x71F617D0 + slack
    assert!(!has_manifest_magic(b"<html>404</html>"));
    assert!(!has_manifest_magic(&[]));
}
#[test]
fn decrypt_minimal_manifest_fixture() {
    // Build fixture bytes in-test: payload section (magic 0x71F617D0) containing a prost-encoded
    // payload with one depot entry for depot "400", metadata section (0x1B81B817 signature magic
    // per crypto.py's section readers — copy the exact section order crypto.py expects),
    // encrypted with AES-CBC under key [3u8;32] the way crypto.py decrypts.
    // Assert decrypt_manifest returns depot_id "400".
}
#[test]
fn decrypt_wrong_key_errors() { /* same fixture, key [9u8;32] → Err */ }
```
Before writing the fixture builder, read all of `sff/manifest/crypto.py` (the whole module) — the section order, which sections are encrypted, padding, and protobuf fields it reads are the spec for both fixture and implementation.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers manifest`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `manifest.rs`**

Transliterate `crypto.py`: unwrap zip entry 0 when input is a zip (`sff/zip.py:read_nth_file_from_zip_bytes` behavior), read sections by expected magics (payload `0x71F617D0`, metadata `0x1F4812BE`, signature `0x1B81B817`, end `0x32C415AB`) with the same `struct <II` header logic, parse payload/metadata protobufs with prost structs containing **only the fields crypto.py reads** (field numbers from the Python pb2 definitions — read them via the extracted `steam` package protos or the generated module), AES-CBC decrypt + PKCS7 unpad (RustCrypto `aes`+`cbc`) exactly where Python calls `AES.new(...MODE_CBC)`/`unpad`. `ManifestInfo` fields: whatever depot_id/gid/size the Python functions return to their callers (grep callers in `sff/manifest/` and mirror the outputs).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers manifest`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): steam manifest section parse and decrypt"
```

### Task 19: Install-to-Steam (steam_tools_compat transliteration)

**Files:**
- Create: `crates/providers/src/install.rs`
- Modify: `crates/providers/src/lib.rs`

**Interfaces:**
- Consumes: `LuaBundle` (Task 15), `core::storage::vdf` (Task 4) for config writes.
- Produces:
```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum InstallStep { Lua, Manifests, Registering }
pub fn install_lua_to_steam(steam_path: &Path, app_id: &str, bundle: &LuaBundle,
    progress: &(dyn Fn(InstallStep) + Sync)) -> Result<(), InstallError>;
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn install_writes_lua_manifests_and_keys() {
    // temp steam root; bundle with lua "addappid(400)" + 1 manifest + depotkey for depot 401
    // after: config/stplug-in/400.lua == bundle.lua; depotcache/<name> and config/depotcache/<name> bytes equal;
    // config depot-key registration present in the file ConfigVDFWriter manages (assert per lua/writer.py shape)
    // progress steps observed in order [Lua, Manifests, Registering]
}
#[test]
fn reinstall_overwrites_partial_install() {
    // pre-seed stplug-in/400.lua with garbage and a stale manifest; install → both replaced with bundle content
}
#[test]
fn install_rejects_html_manifest_bytes() { /* manifest starting "<html" → Err, nothing written */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers install`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `install.rs`**

Transliterate `sff/steam_tools_compat.py:install_lua_to_steam` (line 68) + `sync_manifest_to_config_depotcache` (line 104) + the depot-key registration from `sff/lua/writer.py` (`ConfigVDFWriter`): write lua to `config/stplug-in/{app_id}.lua`, manifests to `depotcache/` and mirror to `config/depotcache/`, register depot keys exactly as Python does (read writer.py for the target file/format — do not invent a new registration format). Progress closure called at the Python logging points (Lua after lua write, Manifests after manifests, Registering after key registration). Writes are overwrite-in-place (idempotent retry, Review Focus 3). Manifest bytes failing `has_manifest_magic` (Task 18) abort before any write.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers install`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): install lua and manifests into steam"
```

### Task 20: Add-game orchestration

**Files:**
- Create: `crates/providers/src/add_game.rs`
- Modify: `crates/providers/src/lib.rs`

**Interfaces:**
- Consumes: clients (Task 15), `freelua` (Task 17), `install_lua_to_steam` (Task 19), `core::update_pins` (Task 9), `Settings` (Task 3).
- Produces:
```rust
pub struct AddGameCtx<'a> { pub steam_path: &'a Path, pub settings: &'a Settings }
pub async fn add_game(ctx: &AddGameCtx<'_>, http: &reqwest::Client, metadata: &Metadata,
    app_id: &str, source: ProviderKind, progress: &(dyn Fn(InstallStep) + Sync)) -> Result<(), ProviderError>;
```

- [ ] **Step 1: Write the failing tests**

Wiremock-backed Hubcap client + temp Steam root:
```rust
#[tokio::test]
async fn add_game_hubcap_happy_path() { /* mocked bundle → Ok; lua+manifest on disk; update_pins applied when auto_enable_updates_new_games=true (assert via Task 9 observable), skipped when false */ }
#[tokio::test]
async fn add_game_missing_key_is_key_rejected() { /* no morrenus_key in settings → Err(KeyRejected), zero HTTP calls */ }
#[tokio::test]
async fn add_game_empty_source_is_source_empty() { /* client returns SourceEmpty → propagates; nothing installed */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra-providers add_game`
Expected: FAIL — module missing.

- [ ] **Step 3: Implement `add_game.rs`**

Dispatch by `source`: Free → `freelua::fetch_bundle_free`; Hubcap/Ryuu/DepotBox → key from settings (`morrenus_key` / `Settings::ryuu_key()` / `depotbox_key`; missing → `KeyRejected` before any HTTP) → client `fetch_bundle`. On bundle: decrypt-validate manifests if depot keys present (Task 18; skip validation for entries without keys, mirroring Python), `install_lua_to_steam`, then `update_pins::apply_new_game_update_default(steam_path, app_id, settings.get_bool("auto_enable_updates_new_games", false))` (absent ⇒ false, per `auto_enable_new_games_enabled()` in `auto_update_defaults.py`). Dead-key **flag writes stay out of this fn** (the cascade in the app reloads settings and decides re-prompt, mirroring `simple.js` `onProviderTask`).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra-providers add_game`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/providers
git commit -m "feat(providers): add-game orchestration per source"
```

### Task 21: App shell scaffold (window, theme, state, single-instance, tray, logging)

**Files:**
- Create: `crates/app/src/theme.rs`, `crates/app/src/state.rs`, `crates/app/src/single_instance.rs`, `crates/app/src/tray.rs`
- Modify: `crates/app/src/main.rs`, `crates/app/Cargo.toml`

**Interfaces:**
- Produces:
```rust
// theme.rs
pub struct SimpleTheme; // iced Theme constructed from DESIGN.md tokens (palette fn below)
pub fn palette() -> Palette;
pub struct Palette { pub bg: Color, pub surface: Color, pub surface_hover: Color, pub border: Color,
    pub fg: Color, pub muted: Color, pub accent: Color, pub accent_soft: Color, pub danger: Color }
// values: bg #0e1113, surface #15191c, surface_hover #1b2024, border #272e33, fg #edf1f3,
// muted #98a4ac, accent #d7b46a, accent_soft rgba(215,180,106,0.12), danger #ff4d4f
// state.rs
pub enum Panel { None, Settings, Library, Fixes, Lumacore, KeyGuide }
pub struct App { pub screen: Screen, pub panel: Panel, pub settings: Settings,
    pub steam_path: Option<PathBuf>, pub toasts: Vec<Toast>, /* grown by later tasks */ }
pub enum Screen { FirstRun, Home, ProviderFlow }
pub enum Message { WindowOpened, SteamPathChosen(Option<PathBuf>), OpenPanel(Panel), ClosePanel,
    ToastShown(String), ToastDismissed(usize), TrayCommand(TrayCommand), /* later tasks append variants — additions only */ }
impl App { pub fn update(&mut self, msg: Message) -> Task<Message>; pub fn view(&self) -> Element<'_, Message>; }
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn palette_matches_design_tokens() {
    let p = palette();
    assert_eq!(p.bg, Color::from_rgba(0x0e as f32/255.0, 0x11 as f32/255.0, 0x13 as f32/255.0, 1.0));
    assert_eq!(p.accent, Color::from_rgba(0xd7 as f32/255.0, 0xb4 as f32/255.0, 0x6a as f32/255.0, 1.0));
}
#[test]
fn missing_steam_path_shows_first_run() {
    // App::new with settings pointing at invalid path and registry path invalid/absent in test env:
    // construct via App::with_settings_for_test(settings, None) → screen == Screen::FirstRun
    // SteamPathChosen(Some(valid)) → screen == Home, settings.steam_path() == Some(path)
    // SteamPathChosen(None) → quit requested flag set (app exit mirrors Python sys.exit(0))
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra first_run`
Expected: FAIL — app types missing.

- [ ] **Step 3: Implement shell**

`main.rs`: init `tracing` file appender writing `debug.log` in `data_dir()` (exe dir); install a panic hook writing `crash.log` beside it (mirror Python's excepthook behavior); single-instance mutex (`single_instance.rs`: `windows` `CreateMutexW` with a fixed name derived from the app name — second instance: `FindWindowW("NeoMidra")` + `SetForegroundWindow`, then exit 0; file forwarding is excluded in v1, so activation is all a second launch does). Load settings; `steam_path::find` → valid path or `Screen::FirstRun` (folder pick via `rfd::FileDialog::pick_folder`, loop on invalid with the Python warning text: "Invalid path — The selected folder does not appear to be a Steam installation (no steamapps folder)."; cancel → exit 0 — this in-app screen is the design's chosen deviation from Python's blocking dialog; the loop/exit semantics stay). Window: title "NeoMidra", icon from `assets/NeoMidra.png` embedded via `include_bytes!`, size from Python `SFFMainWindow` defaults (read `sff/gui/main_window.py` for the exact default geometry and use it). `tray.rs`: `tray-icon` with menu Show/Hide + Quit NeoMidra; close button hides to tray iff `settings.get_bool(close_to_tray, true)`, else quits. Quit releases preserver watcher (Task 12 handle stored in App).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra`
Expected: PASS (shell tests), and `cargo run -p neomidra` opens a window with the dark Simple palette and a placeholder home (wordmark only) without panicking; close-to-tray hides it.

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): iced shell scaffold with theme and tray"
```

### Task 22: Home / search screen (+ remove-from-search)

**Files:**
- Create: `crates/app/src/screens/mod.rs`, `crates/app/src/screens/home.rs`, `crates/app/src/cover.rs`
- Modify: `crates/app/src/state.rs` (add Message variants + Home state), `crates/app/src/main.rs`

**Interfaces:**
- Consumes: `steam_search::search/resolve_app_id` (Task 14), `core::library::installed_games_for` (Task 6), `core::remove::delete_game` (Task 7), `Settings::get_bool(hide_store_images)`.
- Produces (additions only):
```rust
pub struct HomeState { pub query: String, pub results: Vec<SearchResult>, pub searching: bool,
    pub installed: HashMap<String, InstalledInfo>, pub search_deadline: Option<Instant>,
    pub pending_search_result: Option<SearchResult> }
Message += SearchQueryChanged(String), SearchDebounceElapsed(String), SearchFinished(String, Vec<SearchResult>),
           SearchTimedOut(String), CoverLoaded(String, Result<Vec<u8>, ()>), ResultClicked(SearchResult),
           RemoveFromSearch(String), RemoveModeChosen(RemoveMode), RemoveConfirmed, RemoveCancelled
pub fn cover_urls(app_id: &str) -> Vec<String>; // simple.js setCover chain, in order
```

- [ ] **Step 1: Write the failing tests**

State-level tests driving `App::update` with a stub search task replaced by direct messages:
```rust
#[test]
fn stale_results_discarded_by_query() {
    // SearchQueryChanged("portal") → debounce; SearchFinished("porta", vec![...]) → ignored (results still empty)
    // SearchFinished("portal", vec![one]) → results len 1
}
#[test]
fn numeric_query_uses_resolve_path() { /* update fn selects resolve for all-digit ≤10 queries — assert via injected search-kind recorder field */ }
#[test]
fn cover_url_chain_order() {
    assert_eq!(cover_urls("400")[0], "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/400/header.jpg");
    assert!(cover_urls("400").iter().any(|u| u.contains("akamai")));
    // last is the akamai header.jpg (components.js extras appended after, per simple.js)
}
#[test]
fn remove_from_search_modes() { /* RemoveModeChosen(AppList) → confirm screen state; RemoveConfirmed → delete_game called (assert via temp steam tree unchanged files for AppList) */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra home`
Expected: FAIL — variants/state missing.

- [ ] **Step 3: Implement home screen**

Layout per `index.html` Simple shell + `simple.css`: 640px centered column; eyebrow/title "NeoMidra" (display 28–38px clamp → fixed 34px at desktop widths); search field (icon, input, dropdown below); results rows per `simple.js renderResults` (cover 42px tile left, name + app_id, DRM badge `DRM` when `drm`, Remove button when installed/managed, row spinner while provider flow starts); corner buttons bottom-right in Python order (Discord, Library, Fixes, Settings — wire Discord/Library/Fixes/Settings to panels in their tasks; Discord opens `https://discord.gg/steamidra` now); "Advanced UI" text link at bottom center **removed** (spec deviation). Behavior transliterated from `simple.js`: 120 ms debounce (`Task::perform(sleep)` tagged with the query), 30 s timeout → empty text `Steam did not respond. Try again.`, empty → `No games found.`, Esc closes dropdown, Enter/Space activates focused row, focus ring `:focus-visible` equivalents via Iced focus styles. On results: fire `installed_games_for` task for the result appids and re-render rows with Remove buttons (mirror `refreshInstalledGames`). Covers: `cover.rs` fetches bytes per appid with the URL fallback chain (stop at first 200, cache `HashMap<String, image::Handle>` in App; failures → hide image), skipped entirely when `hide_store_images` is on. Row click → `Message::ResultClicked` sets `pending_search_result` and `Screen::ProviderFlow` (placeholder view until Task 23 lands the real flow; Task 22's commit must compile standalone with the placeholder). Remove-from-search: mode choice (Remove all files / Unregister from Steam — copy from `simple.js showRemovePage`), confirm copy, then `delete_game(Full|AppList)` in a Task and close panel (mirror `showRemoveConfirm`). Native scrolling approximates the JS rAF wheel easing (recorded UI deviation).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra home`
Expected: PASS (4 tests). Manual: type a query in the running app — live results with covers appear; numeric AppID resolves; Esc closes dropdown.

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): search home with live results and remove"
```

### Task 23: Provider flow (add-game cascade state machine)

**Files:**
- Create: `crates/app/src/screens/provider_flow.rs`
- Modify: `crates/app/src/state.rs`, `crates/app/src/screens/home.rs` (ResultClicked handoff)

**Interfaces:**
- Consumes: `providers::add_game` (Task 20), clients' `availability` (Task 15), `Settings` key accessors (Task 3), `core::update_pins` indirectly via add_game.
- Produces (additions only):
```rust
pub enum ProviderScreen { DrmWarning, Searching(ProviderKind), KeyPrompt(ProviderKind),
    ProviderChoices, NotFound(ProviderKind), Unavailable, ReadyToDownload, RemoveGame }
pub struct ProviderFlowState { pub app_id: String, pub name: String, pub drm: bool,
    pub chain: Vec<ProviderKind>, pub index: usize, pub attempted: HashSet<ProviderKind>,
    pub step: u8, /* 1..3 */ pub ryuu_status: Availability, pub hubcap_status: Availability,
    pub back_stack: Vec<ProviderScreen> }
pub fn rank_choices(attempted: &HashSet<ProviderKind>, ryuu: Availability, hubcap: Availability) -> Vec<ProviderKind>; // pure, unit-tested
Message += ProviderStarted(SearchResult), ProviderNext, ProviderChosen(ProviderKind), ProviderKeySaved(String),
           AddGameFinished(ProviderKind, Result<(), ProviderError>), AvailabilityReady(ProviderKind, String, Availability),
           InstallProgress(InstallStep)
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn rank_choices_matches_simple_js() {
    // specs initial order [Ryuu, Hubcap, Free]; rank: current/outdated=0, unknown=1, missing-or-attempted=2, free=3; stable by initial index
    // ryuu=Current, hubcap=Unknown, free unattempted → [Ryuu, Hubcap, Free]
    // ryuu=Missing, hubcap=Missing → [Free, Ryuu, Hubcap] (ranks 3,2,2 → stable order among 2s keeps Ryuu before Hubcap... verify against simple.js sort: providerRank then index)
}
#[test]
fn chain_starts_at_first_keyed_provider() {
    // settings with morrenus_key → chain [Free, Hubcap, Ryuu] index 1; only ryuu key → index 2;
    // only depotbox key → chain [DepotBox, Ryuu] index 0; no keys → index 0 (Free first)
}
#[test]
fn dead_hubcap_key_reprompts() {
    // AddGameFinished(Hubcap, Err(KeyRejected)) with settings hubcap_key_dead=true →
    // morrenus_key cleared, screen == KeyPrompt(Hubcap), attempted Hubcap cleared
}
#[test]
fn failure_advances_to_next_keyed_then_choices() {
    // Free fails (SourceEmpty) with hubcap key present → Searching(Hubcap) auto-advance
    // all attempted/keyed exhausted → ProviderChoices
}
#[test]
fn ready_screen_opens_steam_install() { /* ReadyToDownload + OpenSteam → open::that(format!("steam://install/{app_id}")) via injected opener recorder in tests */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra provider_flow`
Expected: FAIL — types missing.

- [ ] **Step 3: Implement provider flow**

Transliterate `simple.js` provider flow function-by-function: `beginProviderFlow` (chain/index selection from key presence + dead flags via `Settings::is_key_dead`; DRM screen first when `game.drm`), `runNextProvider` (keyless Hubcap/Ryuu → `KeyPrompt` screen with Save & search / Skip / Cancel, copy from `showKeyPrompt`), `showSearching` (steps markup: 1 Download manifests, 2 Register on Steam, 3 Download; progress from `InstallStep` mapping — Lua→1, Manifests→1, Registering→2, ready→3 — replacing JS string matching with the typed steps, same visible states), `onProviderTask` failure handling (`source_empty` sets that provider's availability to Missing; hubcap dead-key branch reloads settings → clear key + re-prompt), `continueAfterFailure` continuation order (next keyed Hubcap/Ryuu → else Free if unattempted → else `ProviderChoices`), `showProviderChoices` (badges copy: "Available on {name}", "Game will be outdated on {name}", "Not on {name}", exhausted "Not on {name}"; Get key buttons when no key; all-tried message with the two Discord links), availability kicks (`simple_check_ryuu`/`simple_check_hubcap` equivalents fired when choices render; results update in place via `AvailabilityReady`), `showNotFound` (Try {next} / Cancel), `showUnavailable`, `showReadyToDownload` ("{name} is registered with Steam. Open Steam to start the download." + Open Steam button → `steam://install/{app_id}`, stays on screen with text change "Steam is open. Start the download there and start playing through steam." and button relabel "Open Steam again"), back-stack/Esc = Back behavior (`goBackScreen` pops; terminal Ready screen Back leaves the flow). Screen-stack rendering mirrors JS `renderProvider`/`setScreen` semantics.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra provider_flow`
Expected: PASS (5 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): add-game provider cascade state machine"
```

### Task 24: Settings panel + Get-key wizard

**Files:**
- Create: `crates/app/src/screens/settings_screen.rs`, `crates/app/src/screens/key_guide.rs`
- Modify: `crates/app/src/state.rs`

**Interfaces:**
- Consumes: `Settings` accessors (Task 3), clients `check_key` (Task 15), `provider_credentials::sync_*` (Task 10), `open` crate.
- Produces (additions only):
```rust
pub struct ToggleDef { pub label: &'static str, pub desc: &'static str, pub key: &'static str, pub default_on: bool, pub invert: bool }
// exact rows from index.html: auto_update_check "Check for updates on startup" d=true;
// close_to_tray "Close to system tray" d=true; hide_store_images "Hide store cover images" d=false;
// store_block_nsfw "Show adult games in search" d=true invert=true; onlinefix_show_presence
// "Show real game name with online fix" d=true (descriptions copied from index.html verbatim)
pub fn toggle_defs() -> Vec<ToggleDef>;
pub struct GuideStep { pub text_html: String, pub url: Option<&'static str>, pub has_input: bool, pub show_auth_key_mock: bool }
pub fn key_guide(provider: ProviderKind) -> (String, Vec<GuideStep>); // (title, steps) from simple.js KEY_GUIDES verbatim
Message += ToggleFlipped(&'static str), ProviderKeySaved(ProviderKind, String), ProviderKeyRemoved(ProviderKind),
           KeyCheckFinished(ProviderKind, KeyVerdict), OpenKeyGuide(ProviderKind), GuideNext, GuideBack
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn toggle_invert_semantics() {
    // defs: store_block_nsfw invert=true default_on=true →
    // stored absent → displayed on; flip → stored bool false; flip → true
    // auto_update_check: absent → on (default true); flip → stored false
}
#[test]
fn key_guide_content_matches_simple_js() {
    let (title, steps) = key_guide(ProviderKind::Hubcap);
    assert_eq!(title, "Get a Hubcap key");
    assert_eq!(steps.len(), 5);
    assert_eq!(steps[0].url, Some("https://discord.gg/hubcapsmanifest"));
    let (rtitle, rsteps) = key_guide(ProviderKind::Ryuu);
    assert_eq!(rtitle, "Get a Ryuu key"); assert_eq!(rsteps.len(), 4);
}
#[test]
fn key_save_persists_only_on_ok() { /* KeyCheckFinished(Hubcap, Ok) → settings.get_secret(morrenus_key) == pasted; Rejected → unchanged + status text set */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra settings_screen`
Expected: FAIL — types missing.

- [ ] **Step 3: Implement settings panel + wizard**

Panel layout/copy from `index.html` `#simple-panel-settings`: Behaviour section (the 5 toggles above, whole-row click target, switch reflects stored value with invert applied at display/write boundary exactly as `simple.js` `loadSettings` + row handler do — stored value written is bool; note Python JS wrote `"True"`/`"False"` strings and our accessors accept both, we write bools), Provider keys section (Hubcap/Ryuu rows: state label `Saved`/`Not set` from secret presence, masked `••••••••••` in input when saved and untouched, Save/Remove buttons, Get key buttons). Save → `check_key` task → `KeyCheckFinished`: Ok → `set_secret` + clear `*_key_dead` + `sync_provider_credentials` + toast; Rejected → error toast, nothing stored. Remove → clear secret + dead flag, sync credentials. Presence toggle flip → `sync_onlinefix_presence`. Any key change also re-runs nothing else (Python `setting_changed` hook = the sync calls above).
KeyGuide: stepped card carousel per `simple.js` (title, numbered steps, Open buttons via `open::that(url)`, Ryuu auth_key mock block, final-step password input + Check → `KeyCheckFinished`: Ok → button becomes Done → save + close; Rejected → status `That key was not accepted. Check it and try again.`; Ok status `Key verified. Click Done to save it.`), Back walks steps back then closes, Next hides on last step. "All settings in Advanced UI" row: removed (no Advanced UI — spec deviation, same as the home link).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra settings_screen`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): settings panel and provider key guides"
```

### Task 25: Library panel

**Files:**
- Create: `crates/app/src/screens/library.rs`
- Modify: `crates/app/src/state.rs`

**Interfaces:**
- Consumes: `core::library::list_games` (Task 6), `core::online_fix` (Task 8), `core::remove` (Task 7), `open` crate, `sysinfo` (Steam-running check).
- Produces (additions only):
```rust
Message += LibraryOpened, LibraryLoaded(Vec<LibraryGame>), PlayGame(String), InstallInSteam(String),
           OnlineFixClicked(String), OnlineFixSteamCloseConfirmed(String), OnlineFixToggled(String, bool),
           RemoveFromLibrary(String), RemoveModePicked(RemoveMode), RemoveFromLibraryConfirmed
pub fn reason_label(reason: Reason) -> &'static str; // Not downloaded | Downloading | Update needed | Steam busy | Incomplete | Ready (library_simple.js REASON_LABEL)
pub fn steam_running() -> bool; // sysinfo: any process named steam.exe (mirror Python check)
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn library_rows_carry_chips_and_actions() { /* loaded rows: ready→chip "Ready"; not_downloaded→chip+Install button; installed→Play+Online Fix buttons */ }
#[test]
fn online_fix_prompts_when_steam_running() { /* inject steam_running=true (test seam: App field fn pointer/struct flag `steam_running_override: Option<bool>`) → click → confirm screen state, no toggle yet; confirm → toggle task message */ }
#[test]
fn remove_flow_modes() { /* Full/Manifests/Files choices with copy from library_simple.js; confirm → delete_game args recorded */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra library`
Expected: FAIL — types missing.

- [ ] **Step 3: Implement library panel**

Transliterate `library_simple.js`: list rows (cover via Task 22 loader, name, status chip with ready/waiting styling, Online Fix toggle button only when installed, Install button only when not installed, Play button when installed → `open::that("steam://rungameid/{id}")`, trash → remove flow), empty state copy `No games added through NeoMidra yet. Search for a game on the home screen to add one.`, loading state `Reading your library…`. Online Fix: if `steam_running()` → confirm screen (copy: "Steam must be closed to proceed." + explanation paragraph with the game name, buttons Cancel / "Close Steam and continue"); confirm → close Steam (mirror Python bridge: kill steam process via `sysinfo` kill — check `toggle_online_fix` bridge for its exact close behavior and mirror) then `online_fix::set_enabled` task → row flips from result `enabled` (no full rescan, mirror `applyRowState`); failure clears busy state. Remove flow: three modes with exact titles/descriptions from `library_simple.js` (Remove everything / Remove manifests only / Remove game files only), confirm copy ("Are you sure you want to remove **{name}**?", "This cannot be undone." for full/files), on task finish → reload list (mirror `onTask` delete_game branch).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra library`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): library panel with online fix and removal"
```

### Task 26: Fixes panel

**Files:**
- Create: `crates/app/src/screens/fixes.rs`
- Modify: `crates/app/src/state.rs`

**Interfaces:**
- Consumes: `core::fixes` (Task 11), `rfd` archive dialog, `open` crate.
- Produces (additions only):
```rust
Message += FixesOpened, FixesListLoaded(Vec<FixGameRow>), FixGameClicked(String), FixStageReceived(FixStage),
           FixOpenSteamClicked, FixOpenPageClicked, FixPickFileClicked, FixFileSupplied(PathBuf),
           FixCancelClicked, FixStartGameClicked, FixBackToGames
pub fn stage_step(stage: &FixStage, manual_reason_manifests: bool) -> u8; // fixes.js stageStep() transliteration, returns 1..4
pub fn smooth_speed(prev: f64, instant: f64) -> f64; // 0.7/0.3 blend from fixes.js _downloadingText path
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn stage_step_mapping() {
    assert_eq!(stage_step(&FixStage::Manifests, false), 2);
    assert_eq!(stage_step(&FixStage::Downloading{bytes_done:0,bytes_total:1}, false), 3);
    assert_eq!(stage_step(&FixStage::Extracting, false), 4);
    assert_eq!(stage_step(&FixStage::DownloadRequired{reason: Reason::NotDownloaded}, true), 2);
}
#[test]
fn speed_smoothing_and_format() { /* smooth_speed(0.0, 10.0)==10.0; smooth_speed(10.0, 20.0)==13.0 (±eps) */ }
#[test]
fn fix_buttons_per_stage() { /* stage DownloadRequired → [Download in Steam, Cancel]; ManualDownload → [Open download page, I have the file, Cancel]; Done → [Start game, Back] */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra fixes`
Expected: FAIL — types missing.

- [ ] **Step 3: Implement fixes panel**

Transliterate `fixes.js`: list (loading `Reading your library…`; empty copy "There are no fixes for the games you have installed. If you're having trouble running a game, join the Discord server to have it resolved." + Discord button; rows with status chip — ready+has_fix → `Available`, ready+no-fix → `No fix yet`, else reason label; muted rows when not ready; explanatory copy "Fixes replace files inside a game you already downloaded. Games that still need downloading come last."), flow screen (3 steps Full download / Manifests / Apply fix via `stage_step`, status line per `_messageForStage` including MB/MB/s formatting from bytes fields, progress bar only for WaitingDownload/Downloading with pct>0), stage buttons per `flowButtons` (Download in Steam → `open::that(steam_install_uri)` then disabled "Steam is open"; Open download page → `open::that(manual.url)`; I have the file → `rfd` pick (filter zip per zip-only decision) → send into the core supply channel; Cancel → token cancel; Start game → `steam://rungameid/{id}`; Back/Close → reload list). In-place label/bar updates without re-render per chunk: in Iced this is just state mutation on `FixStageReceived` (no widgets rebuilt beyond dirty regions — note in code comment). Back during an active flow cancels via the token (mirror `bindBack`).

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra fixes`
Expected: PASS (3 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): fixes panel with staged apply flow"
```

### Task 27: LumaCore gate + startup jobs

**Files:**
- Create: `crates/app/src/screens/lumacore_gate.rs`, `crates/app/src/startup.rs`
- Modify: `crates/app/src/state.rs`, `crates/app/src/main.rs`, `crates/app/src/screens/home.rs` (gate hides search)

**Interfaces:**
- Consumes: `core::lumacore` (Task 10), `providers::probe` (Task 16), `providers::datasets::maybe_refresh` (Task 13), `steam_search::warmup` (Task 14), `Settings` (Task 3).
- Produces (additions only):
```rust
Message += LcStatusChecked(LcStatus), LcInstallClicked, LcProgress(String), LcInstallFinished(Result<(), LumacoreError>),
           LcFaqToggled(usize), ProbeFinished(Vec<ProbeOutcome>), UpdateNoticeChecked(Option<String>),
           OpenUrl(String), NoticeDismissed
pub const FAQ: [(&str, &str); 3] = [ /* exact Q&A copy from index.html #simple-panel-lumacore */ ];
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn gate_hides_search_until_installed() {
    // LcStatusChecked{installed: None} on Windows → setup row visible, search hidden (state flags)
    // installed: Some(..) → search visible, setup hidden
}
#[test]
fn probe_dead_keys_become_notice_not_dialog() { /* ProbeFinished with one dead → notice toast text names the provider; no modal state */ }
#[test]
fn update_notice_only_when_newer() { /* tag "v9.9.9" vs CARGO_PKG_VERSION "0.1.0" → Some; equal/older → None (pure helper `is_newer_tag(a,b)` transliterated from sff/updater.py _parse_version/is_newer_version) */ }
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p neomidra lumacore_gate`
Expected: FAIL — types missing.

- [ ] **Step 3: Implement gate + startup**

Gate panel per `index.html`: heading "Install LumaCore", intro paragraph, 3-item FAQ accordion (copy constant above; one open at a time), status line, Install/Cancel buttons. Install click → `lumacore::install` task with progress → status text; success → close panel + re-check (`LcStatusChecked` force) mirroring `onLcTask`; failure → status shows error, button re-enabled. Home screen: Windows && not installed → setup action row replaces search field (mirror `refreshLumacoreStatus`); Linux branch does not exist (Windows-only build — `cfg(windows)` assumptions are fine, note in code).
Startup (`WindowOpened` handler tasks, all background): `lumacore::check_update`, `steam_search::warmup`, 3 s-delayed `probe::probe_keys` → notice per dead provider (`{Provider} key was rejected — open Settings to fix it.` style copy mirroring Python dialog's provider naming; exact wording is builder's choice recorded here: use provider display names Hubcap/Ryuu/DepotBox), update check iff `get_bool(auto_update_check, true)`: fetch `https://api.github.com/repos/drappula/NeoMidra-rs/releases/latest` tag → `is_newer_tag` vs `env!("CARGO_PKG_VERSION")` → notice with Open button (`OpenUrl(html_url)`) + dismiss (no persistence), `prewarm_pattern_cache` on a blocking task, `datasets::maybe_refresh` now + every 10 min via `iced::time::every` subscription, preserver `start(...)` with `manifest_preserve` default true (Python default ON per structs.py comment; `get_bool(key, true)`), premised on Task 12 handle stored in App and dropped on quit.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p neomidra lumacore_gate`
Expected: PASS (3 tests). Manual: with LumaCore DLLs temporarily renamed away, app shows the gate; Install restores them.

- [ ] **Step 5: Commit**

```bash
git add crates/app
git commit -m "feat(app): lumacore gate and startup jobs"
```

### Task 28: Packaging + acceptance checklist + README

**Files:**
- Create: `crates/app/build.rs`, `crates/app/packaging/installer.nsi`, `docs/ACCEPTANCE.md`, `README.md`
- Modify: `Cargo.toml` (release profile)

**Interfaces:**
- Consumes: everything. Produces: releasable artifact + maintainer acceptance list.

- [ ] **Step 1: Release profile + icon embedding**

Root `Cargo.toml` append:
```toml
[profile.release]
lto = true
codegen-units = 1
strip = true
```
`crates/app/build.rs`: `winresource` embed `assets/NeoMidra.ico` (Windows only via `#[cfg(windows)]`); add `winresource` as build-dependency in `crates/app/Cargo.toml`.

- [ ] **Step 2: Installer script**

Adapt `../NeoMidra/installer.nsi` into `crates/app/packaging/installer.nsi`: same install dir convention Python uses (`%LOCALAPPDATA%\NeoMidra`, matching `sff_data_dir` exe-parent semantics), installs `neomidra.exe` + creates shortcuts/uninstaller, registers **no** `midra://` handler (excluded in v1). Assets `NeoMidra.ico/png` already in repo-root `assets/`; the `.nsi` references `..\..\..\assets\NeoMidra.ico` for the icon page — adjust relative path to the actual layout and keep it consistent.

- [ ] **Step 3: Acceptance checklist + README**

`docs/ACCEPTANCE.md`: numbered manual checklist copied from the spec's Success criteria (7 items), each with the Python-era steps adapted (real Steam install, each provider path incl. wrong/dead key recovery, LumaCore gate install, Library play/install/remove modes, Online Fix with Steam running, one zip fix apply auto + manual-file, settings persistence across a Python→Rust upgrade on the same `settings.bin`, side-by-side visual pass vs Python Simple UI, DPAPI credentials file present after key save, second-launch activation). `README.md`: what this is, `cargo build --release`, where settings live (exe dir), GPL note.

- [ ] **Step 4: Verify release build + installer**

Run: `cargo build --release`
Expected: PASS; `target/release/neomidra.exe` exists, shows NeoMidra icon in Explorer, launches.
Run (if makensis present): `makensis crates/app/packaging/installer.nsi`
Expected: installer `.exe` produced; if makensis is absent, record "installer build skipped — makensis not installed" in the commit body (not a failure of this task).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml crates/app README.md docs/ACCEPTANCE.md
git commit -m "build: release profile, icon, installer, acceptance checklist"
```
