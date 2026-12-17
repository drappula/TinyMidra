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

//! Manifest preserver watcher.
//!
//! Steam wipes `<steam>/depotcache/<depot>_<gid>.manifest` when the user
//! uninstalls a game from the Steam UI. NeoMidra has its own canonical
//! copy of every manifest it ever downloaded, sitting in the writable
//! staging directory next to NeoMidra (`<data_dir>/manifests/`), because
//! every download path writes to that folder before staging into
//! depotcache.
//!
//! Strategy (mirrors `sff/manifest_watcher/preserver.py`): do NOT make a
//! separate backup. The staging dir IS the backup. A lightweight watcher
//! checks the two Steam-side caches and, when a manifest disappears,
//! copies it back from the staging dir if a copy exists there. Cheap, no
//! extra disk usage, no startup walk.
//!
//! Deviations from Python, all deliberate:
//! * [`staging_dir`] is a pure path computation. Python's
//!   `manifests_staging_dir()` also creates the directory; here the
//!   writers that need it ([`backup_manifests`], the download/publish
//!   paths) create it themselves.
//! * [`backup_manifests`] copies depotcache manifests into staging.
//!   Python's `backup_manifest` is a no-op shim because its download
//!   paths populate staging before depotcache; this function covers
//!   manifests that reached depotcache without staging (e.g. Steam's
//!   own downloads). It never overwrites an existing staged copy — the
//!   staged copy is canonical and depotcache copies may be stale.
//! * One `notify` watcher thread serves every watched directory
//!   (Python spawns a thread per directory). A low-frequency polling
//!   safety net complements `notify`: it re-arms watches on depotcache
//!   folders created/recreated after startup and restores manifests
//!   removed while a watch was stale or missing (Python's polling
//!   fallback covers analogous cases).
//!
//! Failures (missing depotcache, broken disk) log and continue without
//! raising, mirroring Python.

use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::fs::FileTimes;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

/// How long the watcher thread waits for more events before flushing a
/// restore batch. Coalesces bursts (e.g. an uninstall wiping many
/// manifests at once) and lets rename-over sequences settle before the
/// still-missing check in `restore_manifest`.
const DEBOUNCE: Duration = Duration::from_millis(50);
/// Poll interval for the stop flag while idle.
const STOP_POLL: Duration = Duration::from_millis(100);
/// Polling safety-net interval: re-arm watches for created/recreated
/// depotcache dirs and restore manifests removed without an event.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Owns the watcher and its background thread. Dropping the handle
/// signals the thread to stop and joins it (dropping the `notify`
/// watcher with it).
pub struct PreserverHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for PreserverHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("preserver: watcher thread panicked while stopping");
        }
    }
}

/// The canonical staging directory for downloaded `.manifest` files:
/// the writable user-data root + `"manifests/"`, mirroring
/// `manifests_staging_dir()` in `sff/core/utils.py` (see module docs for
/// the creation side-effect deviation).
pub fn staging_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("manifests")
}

/// Start watching every Steam root's depotcache folders for manifest
/// removals and restore them from `staging_dir`.
///
/// Watches, per Steam path, `<path>/depotcache` and
/// `<path>/config/depotcache` — the two cache locations Steam clears
/// on game uninstall. Per-library `steamapps/depotcache` is
/// intentionally NOT watched (Python rationale: Steam's uninstall path
/// does not target it the same way, and watching it would churn
/// restores against Steam's own writes during a fresh install).
///
/// `enabled` is the caller's `manifest_preserve` setting (default ON
/// at the call site); this module does not read settings itself.
/// Returns `None` when disabled, when no depotcache folder exists, or
/// when no folder could be watched.
pub fn start(
    steam_paths: Vec<PathBuf>,
    staging_dir: PathBuf,
    enabled: bool,
) -> Option<PreserverHandle> {
    if !enabled {
        tracing::debug!("preserver: manifest_preserve off, skipping watcher");
        return None;
    }

    let candidates = depotcache_candidates(&steam_paths);
    if candidates.is_empty() {
        tracing::info!("preserver: no depotcache folders found under Steam paths");
        return None;
    }
    for dir in &candidates {
        if !dir.is_dir() {
            tracing::debug!(
                "preserver: {} missing at start; polling will arm it when created",
                dir.display()
            );
        }
    }

    let (tx, rx) = mpsc::channel::<Result<Event, notify::Error>>();
    let mut watcher = match notify::recommended_watcher(move |result| {
        let _ = tx.send(result);
    }) {
        Ok(watcher) => watcher,
        Err(err) => {
            tracing::warn!("preserver: could not create watcher: {err}");
            return None;
        }
    };

    let mut armed: HashSet<PathBuf> = HashSet::new();
    for dir in candidates.iter().filter(|dir| dir.is_dir()) {
        match watcher.watch(dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                tracing::info!("preserver: watching {}", dir.display());
                armed.insert(dir.clone());
            }
            Err(err) => {
                tracing::warn!("preserver: could not watch {}: {err}", dir.display());
            }
        }
    }
    if armed.is_empty() {
        tracing::debug!("preserver: no depotcache folders armed at startup; polling only");
    }

    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread = match thread::Builder::new()
        .name("neomidra-manifest-preserver".to_string())
        .spawn(move || watch_loop(rx, watcher, candidates, armed, staging_dir, thread_stop))
    {
        Ok(thread) => thread,
        Err(err) => {
            tracing::warn!("preserver: could not spawn watcher thread: {err}");
            return None;
        }
    };

    Some(PreserverHandle {
        stop,
        thread: Some(thread),
    })
}

/// Copy depotcache manifests into the staging dir (see module docs for
/// how this differs from Python's no-op `backup_manifest` shim).
///
/// Only `*.manifest` files are copied, and only when no staged copy
/// exists yet — an existing staged copy is canonical and is never
/// overwritten by a possibly-stale depotcache copy. The staging dir
/// is created if needed. Per-file failures log and continue.
pub fn backup_manifests(steam_paths: &[PathBuf], staging_dir: &Path) {
    if let Err(err) = std::fs::create_dir_all(staging_dir) {
        tracing::warn!(
            "preserver: could not create staging dir {}: {err}",
            staging_dir.display()
        );
        return;
    }
    for dir in depotcache_candidates(steam_paths) {
        if !dir.is_dir() {
            tracing::debug!(
                "preserver: depotcache {} missing; backup skipped",
                dir.display()
            );
            continue;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!("preserver: could not list {}: {err}", dir.display());
                continue;
            }
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            if !path.is_file() || !is_manifest_path(&path) {
                continue;
            }
            let Some(file_name) = path.file_name() else {
                continue;
            };
            let dest = staging_dir.join(file_name);
            if dest.is_file() {
                tracing::debug!(
                    "preserver: staged copy already exists for {}; keeping it",
                    path.display()
                );
                continue;
            }
            match std::fs::read(&path) {
                Ok(bytes) => match crate::fs_atomic::write_atomic(&dest, &bytes) {
                    Ok(()) => {
                        tracing::debug!("preserver: backed up {} into staging dir", path.display());
                    }
                    Err(err) => {
                        tracing::debug!("preserver: backup of {} failed: {err}", path.display());
                    }
                },
                Err(err) => {
                    tracing::debug!("preserver: backup of {} failed: {err}", path.display());
                }
            }
        }
    }
}

/// The depotcache folders under each Steam path, de-duplicated by
/// canonical path (same folder may be named by several spellings).
fn depotcache_candidates(steam_paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut candidates = Vec::new();
    for steam_path in steam_paths {
        for dir in [
            steam_path.join("depotcache"),
            steam_path.join("config").join("depotcache"),
        ] {
            let key = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
            if seen.insert(key) {
                candidates.push(dir);
            }
        }
    }
    candidates
}

fn is_manifest_path(path: &Path) -> bool {
    path.file_name()
        .map(|name| name.to_string_lossy().to_lowercase().ends_with(".manifest"))
        .unwrap_or(false)
}

/// Restore a missing manifest from the staging dir if a copy lives
/// there. Mirrors Python's `restore_manifest`: returns `false` when
/// the destination is back on disk, the staging dir or copy is
/// missing, or the copy fails.
fn restore_manifest(deleted_path: &Path, staging: &Path) -> bool {
    match restore_inner(deleted_path, staging) {
        Ok(restored) => restored,
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            // Steam holds depotcache exclusively while it's running.
            // Spamming WARN per event floods the log; the condition is
            // normal, so log at debug and move on.
            tracing::debug!(
                "restore_manifest: {} held by Steam ({err})",
                deleted_path.display()
            );
            false
        }
        Err(err) => {
            tracing::warn!(
                "restore_manifest failed for {}: {err}",
                deleted_path.display()
            );
            false
        }
    }
}

fn restore_inner(deleted_path: &Path, staging: &Path) -> std::io::Result<bool> {
    if deleted_path.is_file() {
        // Some watcher events fire on rename / temporary deletes that
        // complete before we reach this line. If the file is back,
        // leave it.
        tracing::debug!(
            "restore_manifest: {} is back on disk; nothing to restore",
            deleted_path.display()
        );
        return Ok(false);
    }
    if !staging.is_dir() {
        tracing::debug!(
            "restore_manifest: staging dir missing {}",
            staging.display()
        );
        return Ok(false);
    }
    let Some(file_name) = deleted_path.file_name() else {
        tracing::debug!(
            "restore_manifest: {} has no file name; skipping",
            deleted_path.display()
        );
        return Ok(false);
    };
    let source = staging.join(file_name);
    if !source.is_file() {
        tracing::debug!(
            "restore_manifest: no staged copy for {} (looked at {})",
            deleted_path.display(),
            source.display()
        );
        return Ok(false);
    }
    let bytes = std::fs::read(&source)?;
    crate::fs_atomic::write_atomic(deleted_path, &bytes)?;
    bump_times(deleted_path);
    tracing::info!(
        "restore_manifest: restored {} from staging dir",
        deleted_path.display()
    );
    Ok(true)
}

/// Bump atime/mtime to now so subsequent watcher events on the same
/// path read a fresh timestamp (Python `os.utime(dest, (now, now))`).
/// Best-effort: failures are ignored, like Python's `except OSError`.
fn bump_times(path: &Path) {
    let now = SystemTime::now();
    match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(file) => {
            let times = FileTimes::new().set_accessed(now).set_modified(now);
            if let Err(err) = file.set_times(times) {
                tracing::debug!(
                    "preserver: could not bump timestamps on {}: {err}",
                    path.display()
                );
            }
        }
        Err(err) => {
            tracing::debug!(
                "preserver: could not open {} to bump timestamps: {err}",
                path.display()
            );
        }
    }
}

/// Event loop. The watcher is owned here so the watches stay alive
/// for the thread's whole lifetime; dropping it (thread exit) tears
/// the watches down.
fn watch_loop(
    rx: mpsc::Receiver<Result<Event, notify::Error>>,
    mut watcher: RecommendedWatcher,
    candidates: Vec<PathBuf>,
    mut armed: HashSet<PathBuf>,
    staging_dir: PathBuf,
    stop: Arc<AtomicBool>,
) {
    let mut seen: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let mut last_poll = Instant::now();
    let mut pending: Vec<PathBuf> = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        if last_poll.elapsed() >= POLL_INTERVAL {
            poll_safety_net(
                &mut watcher,
                &candidates,
                &mut armed,
                &mut seen,
                &staging_dir,
            );
            last_poll = Instant::now();
        }
        match rx.recv_timeout(STOP_POLL) {
            Ok(Ok(event)) => {
                collect_manifest_paths(&event, &mut pending);
                // Debounce: drain events arriving within DEBOUNCE of
                // each other, then flush one restore pass. The stop
                // flag is checked every iteration: under continuous
                // event churn this drain would otherwise never time
                // out, and dropping the handle (which joins this
                // thread) would hang.
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match rx.recv_timeout(DEBOUNCE) {
                        Ok(Ok(event)) => collect_manifest_paths(&event, &mut pending),
                        Ok(Err(err)) => {
                            tracing::debug!("preserver: watcher error: {err}");
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                for path in pending.drain(..) {
                    restore_manifest(&path, &staging_dir);
                }
            }
            Ok(Err(err)) => {
                tracing::debug!("preserver: watcher error: {err}");
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn collect_manifest_paths(event: &Event, pending: &mut Vec<PathBuf>) {
    for path in &event.paths {
        if is_manifest_path(path) && !pending.contains(path) {
            pending.push(path.clone());
        }
    }
}

fn list_manifests(dir: &Path) -> Option<HashSet<String>> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut names = HashSet::new();
    for entry in entries.flatten() {
        if entry.path().is_file()
            && let Some(name) = entry.file_name().to_str()
            && is_manifest_path(Path::new(name))
        {
            names.insert(name.to_string());
        }
    }
    Some(names)
}

fn poll_safety_net(
    watcher: &mut RecommendedWatcher,
    candidates: &[PathBuf],
    armed: &mut HashSet<PathBuf>,
    seen: &mut HashMap<PathBuf, HashSet<String>>,
    staging_dir: &Path,
) {
    for dir in candidates {
        let present = dir.is_dir();
        if present && !armed.contains(dir) {
            match watcher.watch(dir, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    armed.insert(dir.clone());
                    tracing::info!("preserver: watching {}", dir.display());
                }
                Err(err) => {
                    tracing::debug!("preserver: re-arm failed for {}: {err}", dir.display());
                }
            }
        } else if !present && armed.remove(dir) {
            tracing::debug!(
                "preserver: {} disappeared; watch dropped until it returns",
                dir.display()
            );
            let _ = watcher.unwatch(dir);
        }

        let Some(current) = list_manifests(dir) else {
            // Missing/inaccessible dir: keep the previous snapshot,
            // mirroring Python's polling loop (`except OSError: continue`).
            continue;
        };
        let previous = seen.entry(dir.clone()).or_default();
        let mut snapshot = current;
        let gone: Vec<String> = previous.difference(&snapshot).cloned().collect();
        for filename in gone {
            if restore_manifest(&dir.join(&filename), staging_dir) {
                // Keep the restored name in the snapshot even if the
                // file is deleted again before the next poll (avoid a
                // re-list race swallowing the deletion).
                snapshot.insert(filename);
            }
        }
        *seen.entry(dir.clone()).or_default() = snapshot;
    }
}

#[cfg(test)]
mod tests {
    use super::{backup_manifests, staging_dir, start};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn wait_restored(path: &std::path::Path, expected: &[u8]) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if std::fs::read(path).is_ok_and(|bytes| bytes == expected) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn deleted_manifest_is_restored_from_staging() {
        let steam = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let depotcache = steam.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        let staging = staging_dir(data.path());
        std::fs::create_dir_all(&staging).unwrap();
        let bytes = b"manifest-bytes-400";
        std::fs::write(depotcache.join("400.manifest"), bytes).unwrap();
        std::fs::write(staging.join("400.manifest"), bytes).unwrap();

        let handle = start(vec![steam.path().to_path_buf()], staging.clone(), true)
            .expect("enabled preserver with a depotcache should start");
        // Give the OS watch a moment to arm before deleting.
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_file(depotcache.join("400.manifest")).unwrap();

        assert!(
            wait_restored(&depotcache.join("400.manifest"), bytes),
            "deleted manifest should be restored from staging with identical bytes"
        );
        drop(handle);
    }

    #[test]
    fn deleted_config_depotcache_manifest_is_restored() {
        let steam = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let depotcache = steam.path().join("config").join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        let staging = staging_dir(data.path());
        std::fs::create_dir_all(&staging).unwrap();
        let bytes = b"manifest-bytes-401";
        std::fs::write(depotcache.join("401.manifest"), bytes).unwrap();
        std::fs::write(staging.join("401.manifest"), bytes).unwrap();

        let handle = start(vec![steam.path().to_path_buf()], staging.clone(), true)
            .expect("enabled preserver should start");
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_file(depotcache.join("401.manifest")).unwrap();

        assert!(
            wait_restored(&depotcache.join("401.manifest"), bytes),
            "deleted config/depotcache manifest should be restored from staging"
        );
        drop(handle);
    }

    #[test]
    fn missing_depotcache_created_later_restores_deleted_manifest() {
        let steam = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let depotcache = steam.path().join("depotcache");
        let staging = staging_dir(data.path());
        std::fs::create_dir_all(&staging).unwrap();
        let bytes = b"manifest-bytes-402";
        std::fs::write(staging.join("402.manifest"), bytes).unwrap();

        let handle = start(vec![steam.path().to_path_buf()], staging.clone(), true)
            .expect("preserver should start even when depotcache is initially missing");
        std::thread::sleep(Duration::from_millis(200));
        std::fs::create_dir_all(&depotcache).unwrap();
        std::fs::write(depotcache.join("402.manifest"), bytes).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        std::fs::remove_file(depotcache.join("402.manifest")).unwrap();

        assert!(
            wait_restored(&depotcache.join("402.manifest"), bytes),
            "manifest in a depotcache created after start should be restored"
        );
        drop(handle);
    }

    #[test]
    fn recreated_depotcache_dir_still_restores_deleted_manifest() {
        let steam = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let depotcache = steam.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        let staging = staging_dir(data.path());
        std::fs::create_dir_all(&staging).unwrap();
        let bytes = b"manifest-bytes-403";
        std::fs::write(depotcache.join("403.manifest"), bytes).unwrap();
        std::fs::write(staging.join("403.manifest"), bytes).unwrap();

        let handle = start(vec![steam.path().to_path_buf()], staging.clone(), true)
            .expect("enabled preserver should start");
        std::thread::sleep(Duration::from_millis(300));
        std::fs::remove_dir_all(&depotcache).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::create_dir_all(&depotcache).unwrap();
        assert!(
            wait_restored(&depotcache.join("403.manifest"), bytes),
            "manifest should be restored after depotcache directory recreate"
        );
        std::fs::remove_file(depotcache.join("403.manifest")).unwrap();

        assert!(
            wait_restored(&depotcache.join("403.manifest"), bytes),
            "manifest deleted after depotcache directory was recreated should be restored"
        );
        drop(handle);
    }

    #[test]
    fn disabled_preserver_does_not_restore() {
        let steam = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let depotcache = steam.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        let staging = staging_dir(data.path());
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(depotcache.join("400.manifest"), b"gone").unwrap();
        std::fs::write(staging.join("400.manifest"), b"gone").unwrap();

        let handle = start(vec![steam.path().to_path_buf()], staging, false);
        assert!(handle.is_none(), "disabled preserver must return None");

        std::fs::remove_file(depotcache.join("400.manifest")).unwrap();
        std::thread::sleep(Duration::from_millis(700));
        assert!(
            !depotcache.join("400.manifest").exists(),
            "disabled preserver must not restore the deleted manifest"
        );
    }

    #[test]
    fn staging_dir_is_data_dir_manifests() {
        let data_dir = PathBuf::from("some-data-dir");
        assert_eq!(staging_dir(&data_dir), data_dir.join("manifests"));
    }

    #[test]
    fn backup_manifests_copies_missing_manifests_to_staging() {
        let steam = tempfile::tempdir().unwrap();
        let depotcache = steam.path().join("depotcache");
        std::fs::create_dir_all(&depotcache).unwrap();
        let staging = tempfile::tempdir().unwrap();
        let staging_dir_path = staging.path().join("manifests");
        std::fs::create_dir_all(&staging_dir_path).unwrap();

        std::fs::write(depotcache.join("400.manifest"), b"from-depotcache").unwrap();
        std::fs::write(depotcache.join("notes.txt"), b"not a manifest").unwrap();
        // Already-staged copy is canonical and must not be overwritten by a
        // (possibly stale) depotcache copy.
        std::fs::write(depotcache.join("401.manifest"), b"stale").unwrap();
        std::fs::write(staging_dir_path.join("401.manifest"), b"canonical").unwrap();

        backup_manifests(&[steam.path().to_path_buf()], &staging_dir_path);

        assert_eq!(
            std::fs::read(staging_dir_path.join("400.manifest")).unwrap(),
            b"from-depotcache"
        );
        assert_eq!(
            std::fs::read(staging_dir_path.join("401.manifest")).unwrap(),
            b"canonical"
        );
        assert!(!staging_dir_path.join("notes.txt").exists());
    }
}
