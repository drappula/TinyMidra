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

//! Single-instance guard, mirroring `sff/single_instance.py`.
//!
//! Python uses a `QLocalServer` named `NeoMidra-v1` and forwards a SHOW
//! (or `FILE:<path>`) message to the running instance. The Rust v1
//! excludes file forwarding, so activation is all a second launch does:
//! a named mutex detects the running instance, and the second launch
//! finds the existing window by title ("NeoMidra"), restores/foregrounds
//! it, and exits 0.

/// Mutex name; matches Python's `_SERVER_NAME` so the identity is stable.
const MUTEX_NAME: &str = "NeoMidra-v1";
/// The main window title second instances look up.
const WINDOW_TITLE: &str = "NeoMidra";

/// Holds the named mutex for the primary instance's lifetime. Dropping
/// it (process exit) releases the mutex.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: `handle` is an owned mutex handle from
            // `CreateMutexW` (or the null default, guarded above).
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(self.handle) };
        }
    }
}

/// Try to become the single running instance.
///
/// Returns `Some(guard)` for the primary instance (keep the guard alive
/// for the whole process). When an instance is already running, its
/// window is brought to the foreground and `None` is returned — the
/// caller exits 0. Mutex-creation failures degrade to `Some` with no
/// handle held (best effort, like Python proceeding when its server
/// socket cannot be created).
#[allow(unsafe_code)]
pub fn try_acquire() -> Option<SingleInstanceGuard> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, HANDLE};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::PCWSTR;

        let name_wide: Vec<u16> = MUTEX_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `name_wide` is a NUL-terminated UTF-16 buffer owned by
        // this frame for the whole call; attributes are null.
        match unsafe { CreateMutexW(None, false, PCWSTR(name_wide.as_ptr())) } {
            Ok(handle) => {
                // `GetLastError` immediately after creation tells whether
                // the mutex already existed (second instance).
                let last_error = unsafe { windows::Win32::Foundation::GetLastError() };
                if last_error == ERROR_ALREADY_EXISTS {
                    let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
                    if activate_existing_window() {
                        tracing::info!("existing NeoMidra instance found — activated its window");
                    } else {
                        tracing::warn!(
                            "existing NeoMidra instance found, but its window could not \
                             be brought to the foreground (SetForegroundWindow failed)"
                        );
                    }
                    None
                } else {
                    Some(SingleInstanceGuard { handle })
                }
            }
            Err(err) => {
                tracing::warn!("single-instance mutex creation failed ({err}); continuing");
                Some(SingleInstanceGuard {
                    handle: HANDLE::default(),
                })
            }
        }
    }
    #[cfg(not(windows))]
    {
        // Windows-only v1 (registry Steam lookup is Windows-only too);
        // elsewhere every launch is its own instance.
        Some(SingleInstanceGuard {})
    }
}

/// Find the running instance's main window by title and bring it to the
/// foreground (Python: showNormal + activateWindow + raise). Returns
/// whether `SetForegroundWindow` actually succeeded — Windows refuses
/// foreground steals from background processes, so callers must not log
/// activation success unconditionally.
#[cfg(windows)]
#[allow(unsafe_code)]
fn activate_existing_window() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SW_RESTORE, SetForegroundWindow, ShowWindow,
    };
    use windows::core::PCWSTR;

    let title_wide: Vec<u16> = WINDOW_TITLE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `title_wide` outlives the call (owned by this frame); a
    // null class pointer is valid for `FindWindowW`.
    let Ok(hwnd) = (unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title_wide.as_ptr())) }) else {
        tracing::debug!("single-instance: no existing NeoMidra window found to activate");
        return false;
    };
    unsafe {
        // SAFETY: `hwnd` came from `FindWindowW` above; both calls only
        // consume the handle value and do not extend its lifetime.
        let shown = ShowWindow(hwnd, SW_RESTORE);
        let focused = SetForegroundWindow(hwnd);
        tracing::debug!(
            "single-instance: existing window restored={} foregrounded={}",
            shown.as_bool(),
            focused.as_bool()
        );
        focused.as_bool()
    }
}
