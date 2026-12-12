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

//! Shared atomic file write: a uniquely named temp sibling is
//! written, fsynced, and renamed over the destination (temp removed
//! on failure), mirroring Python's `provider_credentials.atomic_write`
//! (`{name}.{uuid}.tmp` sibling + fsync + `os.replace`).
//!
//! The destination's final contents are exactly `data`; only the
//! temp name (pid/nanos/counter) and the fsync differ from a plain
//! write, so concurrent writers cannot collide on a deterministic
//! `.tmp` sibling.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary sibling path for atomic writes, unique per call
/// (`{name}.{pid}.{nanos}.{counter}.tmp`).
pub(crate) fn temp_path_for(path: &Path) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    path.with_file_name(format!(
        "{name}.{}.{}.{}.tmp",
        std::process::id(),
        nanos,
        counter
    ))
}

/// Write `data` to `path` atomically: create parent directories,
/// write a unique temp sibling, fsync it, then rename it over the
/// destination. The temp file is removed on any failure.
///
/// The temp sibling is created exclusively (`create_new`, mirroring
/// Python's `mkstemp` O_EXCL): a collision with a leftover temp from
/// a crashed writer retries with a fresh unique suffix instead of
/// truncating that file, and only temps created here are ever removed.
pub(crate) fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    for _ in 0..16 {
        let temporary = temp_path_for(path);
        let mut file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        };
        let result = {
            let written = file
                .write_all(data)
                .and_then(|()| file.flush())
                .and_then(|()| file.sync_all());
            drop(file);
            written.and_then(|()| std::fs::rename(&temporary, path))
        };
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        return result;
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique temp file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_creates_parents_overwrites_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nested/dir/file.lua");

        write_atomic(&target, b"first").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"first");

        write_atomic(&target, b"second-longer").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"second-longer");

        let leftovers: Vec<_> = std::fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
    }
}
