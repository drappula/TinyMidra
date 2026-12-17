# NeoMidra (Rust port)

NeoMidra is a Windows tool for setting up Steam games: searching the
Steam store, adding games through community providers, managing the
games it added, applying community fixes, and keeping the LumaCore
Steam setup in place — all from one window.

This repository is the native Rust port of the original Python app
(PyQt6 shell + web UI). It covers the Python app's **Simple UI**
feature for feature on Windows 11 and ships as a single executable:
no Python, no PyQt, and no WebView runtime required.

## What it does

- **Search** the Steam store with live results, cover art, and DRM
  badges.
- **Add games** through the provider cascade — Free, then Hubcap,
  then Ryuu — including the provider chooser, wrong/dead-key recovery,
  and DRM warnings. Games
  it adds appear in Steam ready to download.
- **LumaCore gate**: on a fresh Steam install with no LumaCore, the
  app offers to install it before search is available; with LumaCore
  present, search works immediately.
- **Library**: previously added games with their status, Play and
  Install shortcuts, an Online Fix toggle, and the full / manifests /
  files remove modes.
- **Fixes**: apply a community fix end-to-end (manifests, download,
  extraction) either automatically or from a file you supply, with
  clean cancellation.
- **Settings**: app toggles plus Hubcap/Ryuu API keys with guided key
  setup, verification, and removal.
- Background helpers: the manifest preserver, store metadata (packed
  embedded packs plus the local writable cache loaded once at startup),
  and a check-and-notify update notice for new NeoMidra releases (it
  never replaces the running binary itself).

## Building

Prerequisites:

- Windows 11
- [Rust](https://www.rust-lang.org/tools/install) — the exact
  toolchain is pinned in `rust-toolchain.toml`, so `rustup` installs
  it automatically on first build.
- Optional: [`just`](https://github.com/casey/just) for the shortcut
  recipes in the `justfile`; NSIS (`makensis`) only if you want to
  build the installer yourself.

```powershell
# Release binary (target\release\neomidra.exe)
cargo build --release --locked -p neomidra

# Run directly from the workspace
cargo run -p neomidra

# Tests and the full check gate (fmt + clippy + license headers + tests)
cargo test --workspace --locked
just check
```

`just run` and `just build-release` wrap the two cargo commands
above.

## Where settings live

NeoMidra keeps its data **beside the executable** — the folder that
contains `neomidra.exe` is its data directory. That is where you'll
find:

- `settings.bin` — the Python-compatible settings file (toggles,
  Steam path, dead-key flags). Upgrading from the Python app keeps
  your existing settings and keys.
- `.sff_encryption_key` — the fallback key for encrypted settings
  entries when the OS keyring is unavailable.
- `debug.log` — the append-forever application log.

Provider credentials for LumaCore are published into the Steam
folder itself (`lumacore\provider_credentials.dat`, referenced from
`lumacore.toml`), DPAPI-protected on Windows.

The NSIS installer (`crates\app\packaging\installer.nsi`) installs
to `%LOCALAPPDATA%\NeoMidra` by default — the same dedicated-folder
convention as the Python installer — so an installed copy keeps its
`settings.bin` next to `neomidra.exe` there. To build the installer:

```powershell
cargo build --release --locked -p neomidra
makensis crates\app\packaging\installer.nsi
# produces crates\app\packaging\NeoMidra-<VERSION>-Setup.exe
# (override with /DVERSION=x.y.z or /DNEOMIDRA_EXE=<path>)
```

The installer creates Desktop/Start Menu shortcuts and an
uninstaller, and registers no `midra://` protocol handler (out of
scope for v1). The Rust binary needs no .NET, VC++ runtime, Python,
or WebView2 prerequisites.

## v1 limits

- Simple UI only, Windows only. The Python app's Advanced UI, CLI,
  and Linux support are not part of this port.
- Archives are **zip-only**: `.rar`/`.7z` fixes report as
  unsupported, and zip members compressed with exotic codecs
  (bzip2/LZMA) may be skipped or fail loudly instead of extracting.
- The binary is unsigned; expect the same occasional antivirus
  false positives as any unsigned release.

## Manual acceptance

`docs\ACCEPTANCE.md` is the maintainer checklist for verifying a
build against a real Steam install: the spec's success criteria
plus the deferred manual-verification items collected during the
port (live LumaCore install, tray behavior, real-key probes, DPAPI
sync, folder-picker boot, self-update, installer end-to-end, …).

## License

NeoMidra is free software, licensed under the GNU General Public
License version 3 or (at your option) any later version
(GPL-3.0-or-later). See [`LICENSE`](LICENSE) for the full text.

Copyright © 2025-2026 drappula (https://github.com/drappula)
