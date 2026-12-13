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
//! (or `FILE:<path>`) message to the running instance. The Rust port
//! excludes file forwarding, so activation is all a second launch does:
//!
//! * a named mutex detects the running instance;
//! * the second launch writes one fixed byte to the named pipe
//!   `\\.\pipe\NeoMidra-v1` (retrying briefly while the primary
//!   starts);
//! * the primary's pipe server thread forwards each received byte
//!   into the iced app through a channel the app polls on a
//!   subscription tick, which shows/focuses the window exactly like
//!   the tray Show command — this works while the window is hidden
//!   to the tray, where a cross-process `FindWindow` +
//!   `SetForegroundWindow` from the dying second launch cannot
//!   reliably raise it;
//! * if the pipe connect fails, the second launch falls back to
//!   finding the window by title ("NeoMidra") and restoring/
//!   foregrounding it directly.
//!
//! The pipe server thread waits on overlapped I/O in short slices
//! against a stop flag, so dropping the guard (app quit) cancels the
//! pending operation, closes the listener, and joins the thread
//! promptly instead of hanging on a blocking connect.
//!
//! Security note: the pipe is created with default (null) security
//! attributes, so any process running as the same user on this
//! machine can connect and write. Writes carry no payload beyond
//! the single fixed activation byte — there is no path/message
//! parsing — so the worst case from a stray local writer is a
//! spurious window activation. No elevation or cross-session
//! access is granted.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;

/// Mutex name; matches Python's `_SERVER_NAME` so the identity is stable.
const MUTEX_NAME: &str = "NeoMidra-v1";
/// The main window title second instances look up (fallback path).
const WINDOW_TITLE: &str = "NeoMidra";
/// Named pipe the primary listens on; second launches write
/// [`ACTIVATION_BYTE`] to it.
const PIPE_NAME: &str = r"\\.\pipe\NeoMidra-v1";
/// The single fixed byte a second launch writes to wake the primary.
const ACTIVATION_BYTE: u8 = 1;

/// Activation signals from the pipe server thread, drained by the
/// app's poll subscription. Set once by the primary instance in
/// [`try_acquire`]; unset in every other process shape (tests,
/// second launches), where polling is a no-op.
static ACTIVATION_RX: OnceLock<Mutex<mpsc::Receiver<()>>> = OnceLock::new();

/// Drain pending activation signals; `true` when at least one
/// second launch asked the primary to show its window.
pub(crate) fn poll_activation() -> bool {
    let Some(receiver) = ACTIVATION_RX.get() else {
        return false;
    };
    let receiver = receiver
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut activated = false;
    while receiver.try_recv().is_ok() {
        activated = true;
    }
    activated
}

/// Holds the named mutex for the primary instance's lifetime, plus
/// the activation pipe server thread. Dropping it (process exit)
/// stops and joins the pipe thread, then releases the mutex.
pub struct SingleInstanceGuard {
    #[cfg(windows)]
    handle: windows::Win32::Foundation::HANDLE,
    #[cfg(windows)]
    pipe_stop: Option<Arc<AtomicBool>>,
    #[cfg(windows)]
    pipe_thread: Option<JoinHandle<()>>,
}

#[cfg(windows)]
#[allow(unsafe_code)]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if let Some(stop) = &self.pipe_stop {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(thread) = self.pipe_thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("single-instance: activation pipe thread panicked while stopping");
        }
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
/// window is activated — via the named pipe first, `FindWindow` as
/// fallback — and `None` is returned; the caller exits 0.
/// Mutex-creation failures degrade to `Some` with no handle held
/// (best effort, like Python proceeding when its server socket
/// cannot be created).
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
                    if signal_primary_via_pipe(PIPE_NAME) {
                        tracing::info!(
                            "existing NeoMidra instance found — activation sent via named pipe"
                        );
                    } else if activate_existing_window() {
                        tracing::info!("existing NeoMidra instance found — activated its window");
                    } else {
                        tracing::warn!(
                            "existing NeoMidra instance found, but it could not be \
                             activated (pipe connect failed; SetForegroundWindow failed)"
                        );
                    }
                    None
                } else {
                    // Primary: start the activation pipe server and
                    // expose its channel to the app's poll tick.
                    let (tx, rx) = mpsc::channel::<()>();
                    if ACTIVATION_RX.set(Mutex::new(rx)).is_err() {
                        tracing::debug!("single-instance: activation receiver already installed");
                    }
                    let stop = Arc::new(AtomicBool::new(false));
                    let thread = start_pipe_server(PIPE_NAME, tx, Arc::clone(&stop));
                    Some(SingleInstanceGuard {
                        handle,
                        pipe_stop: Some(stop),
                        pipe_thread: thread,
                    })
                }
            }
            Err(err) => {
                tracing::warn!("single-instance mutex creation failed ({err}); continuing");
                Some(SingleInstanceGuard {
                    handle: HANDLE::default(),
                    pipe_stop: None,
                    pipe_thread: None,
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

/// Spawn the activation pipe server thread for `pipe_name`; each
/// accepted client write forwards one `()` into `tx`. Returns
/// `None` (warn-logged) when the thread itself cannot spawn — the
/// app then relies on the `FindWindow` fallback for second launches.
#[cfg(windows)]
fn start_pipe_server(
    pipe_name: &str,
    tx: mpsc::Sender<()>,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let pipe_name = pipe_name.to_string();
    match std::thread::Builder::new()
        .name("neomidra-activation-pipe".to_string())
        .spawn(move || pipe_server_loop(&pipe_name, tx, stop))
    {
        Ok(thread) => Some(thread),
        Err(err) => {
            tracing::warn!("single-instance: could not spawn activation pipe thread: {err}");
            None
        }
    }
}

/// Outcome of waiting on one overlapped pipe operation.
#[cfg(windows)]
enum AwaitOutcome {
    /// Completed; carries the transferred byte count.
    Done(u32),
    /// The stop flag fired; the operation was cancelled and drained.
    Stopped,
    /// Failed for a non-retryable reason.
    Failed,
}

/// Wait (in short slices, polling `stop`) for an overlapped pipe
/// operation started on `handle` to complete. Cancellation drains
/// the operation with a blocking `GetOverlappedResult` so the
/// handle can be closed safely.
#[cfg(windows)]
#[allow(unsafe_code)]
fn await_overlapped(
    handle: windows::Win32::Foundation::HANDLE,
    overlapped: &windows::Win32::System::IO::OVERLAPPED,
    event: windows::Win32::Foundation::HANDLE,
    stop: &AtomicBool,
) -> AwaitOutcome {
    use windows::Win32::Foundation::{ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, GetLastError};
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult};
    use windows::Win32::System::Threading::WaitForSingleObject;

    loop {
        let mut transferred: u32 = 0;
        // SAFETY: `overlapped` is owned by the caller frame and the
        // operation was started on `handle` with this same struct;
        // `transferred` outlives the call.
        match unsafe {
            GetOverlappedResult(handle, overlapped, &mut transferred, false)
        } {
            Ok(()) => return AwaitOutcome::Done(transferred),
            Err(_) => {
                // SAFETY: read immediately after the failing call.
                // A still-pending operation reports
                // ERROR_IO_INCOMPLETE (996) from
                // GetOverlappedResult(false), and ERROR_IO_PENDING
                // (997) in the wakes between calls — both mean
                // "wait on the event", not failure.
                let last = unsafe { GetLastError() };
                if last != ERROR_IO_INCOMPLETE && last != ERROR_IO_PENDING {
                    return AwaitOutcome::Failed;
                }
                if stop.load(Ordering::Relaxed) {
                    // SAFETY: cancelling our own pending operation on
                    // `handle`, then draining it to completion before
                    // the caller closes anything.
                    let _ = unsafe { CancelIoEx(handle, Some(overlapped)) };
                    let mut drained: u32 = 0;
                    let _ = unsafe { GetOverlappedResult(handle, overlapped, &mut drained, true) };
                    return AwaitOutcome::Stopped;
                }
                // SAFETY: `event` is the manual-reset event installed
                // in `overlapped.hEvent` by the server loop; a timeout
                // just loops back to re-check the stop flag.
                let _ = unsafe { WaitForSingleObject(event, 100) };
            }
        }
    }
}

/// Pipe server loop: create the pipe instance, then repeatedly
/// accept one client, read its activation byte, forward a signal,
/// and disconnect — until `stop` is set (guard drop on quit).
#[cfg(windows)]
#[allow(unsafe_code)]
fn pipe_server_loop(pipe_name: &str, tx: mpsc::Sender<()>, stop: Arc<AtomicBool>) {
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED};
    use windows::Win32::Storage::FileSystem::{FILE_FLAGS_AND_ATTRIBUTES, ReadFile};
    use windows::Win32::System::IO::OVERLAPPED;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, NAMED_PIPE_MODE,
        PIPE_UNLIMITED_INSTANCES,
    };
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent};
    use windows::core::PCWSTR;

    let name_wide: Vec<u16> = pipe_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `name_wide` outlives the creation call. Open mode is
    // PIPE_ACCESS_DUPLEX (0x3) | FILE_FLAG_OVERLAPPED (0x4000_0000);
    // pipe mode 0 is PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT.
    // Null security attributes give the default local ACL (see the
    // module security note).
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(name_wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0x4000_0003),
            NAMED_PIPE_MODE(0),
            PIPE_UNLIMITED_INSTANCES,
            0,
            0,
            0,
            None,
        )
    };
    if pipe.is_invalid() {
        tracing::warn!("single-instance: could not create activation pipe {pipe_name}");
        return;
    }
    // SAFETY: a manual-reset, initially unsignaled event for overlapped waits.
    let event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
        Ok(event) => event,
        Err(err) => {
            tracing::warn!("single-instance: could not create pipe wait event: {err}");
            let _ = unsafe { CloseHandle(pipe) };
            return;
        }
    };
    let mut overlapped = OVERLAPPED::default();
    overlapped.hEvent = event;

    'accept: loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // SAFETY: `event` is a live event handle owned by this frame.
        let _ = unsafe { ResetEvent(event) };
        // Accept one client (overlapped, so stop stays responsive).
        match unsafe { ConnectNamedPipe(pipe, Some(&mut overlapped)) } {
            Ok(()) => match await_overlapped(pipe, &overlapped, event, &stop) {
                AwaitOutcome::Done(_) => {}
                AwaitOutcome::Stopped => break,
                AwaitOutcome::Failed => {
                    let _ = unsafe { DisconnectNamedPipe(pipe) };
                    continue 'accept;
                }
            },
            Err(_) => {
                // SAFETY: read immediately after the failing call.
                let err = unsafe { GetLastError() };
                if err == ERROR_PIPE_CONNECTED {
                    // A client was already waiting; connected now.
                } else if err == ERROR_IO_PENDING {
                    match await_overlapped(pipe, &overlapped, event, &stop) {
                        AwaitOutcome::Done(_) => {}
                        AwaitOutcome::Stopped => break,
                        AwaitOutcome::Failed => {
                            let _ = unsafe { DisconnectNamedPipe(pipe) };
                            continue 'accept;
                        }
                    }
                } else {
                    tracing::debug!(
                        "single-instance: activation pipe accept failed ({err:?}); retrying"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(100));
                    continue 'accept;
                }
            }
        }

        // Read the client's activation byte (overlapped likewise).
        let _ = unsafe { ResetEvent(event) };
        let mut buffer = [0u8; 8];
        // SAFETY: the pipe is connected; `buffer` outlives the read
        // and is only inspected after completion via
        // `await_overlapped`.
        let read_started = unsafe { ReadFile(pipe, Some(&mut buffer), None, Some(&mut overlapped)) };
        let readable = match &read_started {
            Ok(()) => true,
            Err(_) => {
                // SAFETY: read immediately after the failing call.
                (unsafe { GetLastError() }) == ERROR_IO_PENDING
            }
        };
        if readable {
            match await_overlapped(pipe, &overlapped, event, &stop) {
                AwaitOutcome::Done(transferred) if transferred > 0 => {
                    if tx.send(()).is_err() {
                        tracing::debug!(
                            "single-instance: activation receiver dropped; pipe server stopping"
                        );
                        let _ = unsafe { DisconnectNamedPipe(pipe) };
                        break;
                    }
                }
                AwaitOutcome::Done(_) => {}
                AwaitOutcome::Stopped => break,
                AwaitOutcome::Failed => {}
            }
        } else {
            tracing::debug!("single-instance: activation pipe read failed; disconnecting client");
        }
        // SAFETY: the client finished (or failed); drop its instance
        // before accepting the next one.
        let _ = unsafe { DisconnectNamedPipe(pipe) };
    }

    let _ = unsafe { CloseHandle(pipe) };
    let _ = unsafe { CloseHandle(event) };
    tracing::debug!("single-instance: activation pipe server stopped");
}

/// Wake the primary instance through its named pipe: connect and
/// write the activation byte. Retries briefly (the primary may
/// still be starting its server thread). `false` when no server
/// answers — the caller falls back to `FindWindow`.
#[cfg(windows)]
#[allow(unsafe_code)]
fn signal_primary_via_pipe(pipe_name: &str) -> bool {
    signal_pipe_with_attempts(pipe_name, 10)
}

/// [`signal_primary_via_pipe`] with an explicit attempt budget
/// (the retry seam the headless tests use).
#[cfg(windows)]
#[allow(unsafe_code)]
fn signal_pipe_with_attempts(pipe_name: &str, attempts: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_GENERIC_WRITE, FILE_SHARE_MODE, OPEN_EXISTING,
        WriteFile,
    };
    use windows::core::PCWSTR;

    let name_wide: Vec<u16> = pipe_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    for attempt in 0..attempts {
        // SAFETY: `name_wide` outlives the call; no sharing mode and
        // no overlapped flag — a plain blocking open/write/close on
        // our own handle.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name_wide.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match opened {
            Ok(handle) => {
                let mut written: u32 = 0;
                // SAFETY: `handle` is the just-opened pipe handle;
                // the one-byte slice outlives the call.
                let wrote = unsafe {
                    WriteFile(handle, Some(&[ACTIVATION_BYTE]), Some(&mut written), None)
                }
                .is_ok()
                    && written >= 1;
                let _ = unsafe { CloseHandle(handle) };
                if wrote {
                    return true;
                }
                // Open succeeded but the write raced the server's
                // accept (no connected instance yet): fall through
                // to the retry pause instead of giving up.
            }
            Err(_) => {}
        }
        if attempt + 1 < attempts {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
    false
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;
    use std::time::Duration;

    static PIPE_TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A pipe name no other test (or a running app) collides with.
    fn unique_pipe_name(tag: &str) -> String {
        let n = PIPE_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\NeoMidra-{tag}-{}-{n}", std::process::id())
    }

    #[cfg(windows)]
    #[test]
    fn pipe_round_trip_delivers_activation_and_stops_cleanly() {
        // Headless server/client pair over a real named pipe: the
        // client write must reach the server channel, and setting
        // stop must join the server thread promptly (guard-drop
        // semantics on quit).
        let (tx, rx) = mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let name = unique_pipe_name("test-roundtrip");
        let thread = start_pipe_server(&name, tx, Arc::clone(&stop))
            .expect("pipe server thread spawns");
        std::thread::sleep(Duration::from_millis(150));

        assert!(
            signal_pipe_with_attempts(&name, 20),
            "client connects and writes while the server listens"
        );
        rx.recv_timeout(Duration::from_secs(2))
            .expect("activation byte forwarded to the channel");

        stop.store(true, Ordering::Relaxed);
        thread
            .join()
            .expect("pipe server thread joins cleanly on stop");
    }

    #[cfg(windows)]
    #[test]
    fn pipe_client_without_server_fails() {
        // Degraded path: with no server listening the client gives
        // up (bounded attempts) and reports failure, which is what
        // sends `try_acquire` to the FindWindow fallback.
        let name = unique_pipe_name("test-absent");
        assert!(!signal_pipe_with_attempts(&name, 3));
    }

    #[test]
    fn poll_activation_without_primary_is_false() {
        // No primary ever installed a receiver in this process.
        assert!(!poll_activation());
    }
}
