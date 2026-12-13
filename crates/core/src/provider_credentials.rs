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

//! LumaCore provider-configuration sync: merge managed settings into
//! `lumacore.toml` and publish DPAPI-protected provider credentials.
//!
//! Transliterates `sff/network/provider_credentials.py`
//! (`sync_runtime_configuration`, `export_credentials`,
//! `sync_onlinefix_settings`). Where Python rewrites whole TOML sections
//! by line surgery, the Rust port merges through `toml_edit`, which
//! preserves comments and unrelated keys at least as faithfully; the
//! managed keys, validation, write order (credentials exported before
//! `lumacore.toml` is written), and the plaintext payload bytes are
//! identical.

use crate::settings::{Settings, keys};
use rmpv::Value;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use toml_edit::{Array, DocumentMut, Item, Table, Value as TomlValue};

/// Errors returned by the credential/presence sync functions. Python's
/// `sync_runtime_configuration` / `sync_onlinefix_settings` report failure
/// by returning `False` (and logging a warning); the Rust port surfaces
/// those cases as errors for the caller to tolerate and log.
#[derive(Debug)]
pub enum SyncError {
    Io(std::io::Error),
    /// `steam.exe` / `steamclient64.dll` missing (Python: "skipped for
    /// invalid Steam installation", returns `False`).
    InvalidSteamInstall,
    /// `lumacore.toml` exceeds the 1 MiB size limit (Python `ValueError`).
    ConfigTooLarge,
    /// TOML parse failure, or a managed key written into a non-table.
    Parse(String),
    /// Credential failed `_keys()` validation ("Invalid credential format
    /// for {name}").
    InvalidCredential(String),
    /// Manifest sources failed validation.
    InvalidSources(String),
    /// DPAPI protect/unprotect (or the private-file ACL build) failed.
    Dpapi(String),
    /// No DPAPI outside Windows (Python returns `False` off win32).
    UnsupportedPlatform,
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "provider config I/O error: {err}"),
            Self::InvalidSteamInstall => {
                write!(
                    f,
                    "invalid Steam installation (steam.exe/steamclient64.dll missing)"
                )
            }
            Self::ConfigTooLarge => write!(f, "LumaCore config exceeds size limit"),
            Self::Parse(msg) => write!(f, "{msg}"),
            Self::InvalidCredential(name) => {
                write!(f, "Invalid credential format for {name}")
            }
            Self::InvalidSources(msg) => write!(f, "{msg}"),
            Self::Dpapi(msg) => write!(f, "DPAPI error: {msg}"),
            Self::UnsupportedPlatform => {
                write!(f, "provider credential sync is Windows-only")
            }
        }
    }
}

impl std::error::Error for SyncError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for SyncError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Mirrors the 1 MiB limit in Python's `_read_config`.
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

/// Manifest source names accepted by `sync_runtime_configuration`
/// (the keys of Python's `CAPABILITIES` dict, in declaration order).
const CAPABILITY_NAMES: [&str; 8] = [
    "free",
    "luatools",
    "manifestdex",
    "steamrun",
    "wudrm",
    "hubcap",
    "ryuu",
    "depotbox",
];

const LEGACY_ARCHIVE_URL: &str = "https://manifest.luastools.xyz/m/{depotid}/{gid}";

/// Python guards both sync entry points with a module-level `RLock` so a
/// settings change cannot interleave two `lumacore.toml` writes.
fn sync_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Mirror of Python's `_read_config`: a missing file reads as empty text
/// and an empty document; oversized files are rejected; decoding is
/// UTF-8 with BOM tolerance (`utf-8-sig`).
fn read_config(path: &Path) -> Result<(String, DocumentMut), SyncError> {
    if !path.exists() {
        return Ok((String::new(), DocumentMut::new()));
    }
    if std::fs::metadata(path)?.len() > MAX_CONFIG_BYTES {
        return Err(SyncError::ConfigTooLarge);
    }
    let bytes = std::fs::read(path)?;
    let text = String::from_utf8(bytes)
        .map_err(|err| SyncError::Parse(format!("LumaCore config is not valid UTF-8: {err}")))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
    let document = text
        .parse::<DocumentMut>()
        .map_err(|err| SyncError::Parse(format!("LumaCore config does not parse: {err}")))?;
    Ok((text, document))
}

/// Mirror of Python's `atomic_write` (non-private path): write a temp
/// file in the same directory, fsync, then replace the destination.
/// The shared implementation lives in [`crate::fs_atomic`]; IO errors
/// map to [`SyncError`] via the existing `From<io::Error>` impl.
fn atomic_write(path: &Path, data: &[u8]) -> Result<(), SyncError> {
    crate::fs_atomic::write_atomic(path, data)?;
    Ok(())
}

/// Mirror of Python's `atomic_write(..., private=True)`: the temp file is
/// created with a DACL granting `FILE_ALL_ACCESS` to the current user and
/// SYSTEM only (`SE_DACL_PROTECTED`), written, flushed, and replaced over
/// the destination, so the credential payload is never readable by other
/// users at any point. Off Windows this degrades to the plain atomic
/// write (Python's non-win32 `mkstemp` branch).
fn atomic_write_private(path: &Path, data: &[u8]) -> Result<(), SyncError> {
    #[cfg(windows)]
    {
        atomic_write_private_windows(path, data)
    }
    #[cfg(not(windows))]
    {
        atomic_write(path, data)
    }
}

#[cfg(windows)]
fn atomic_write_private_windows(path: &Path, data: &[u8]) -> Result<(), SyncError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Foundation::GENERIC_WRITE;
    use windows::Win32::Security::{
        ACL_REVISION, AddAccessAllowedAce, CreateWellKnownSid, GetTokenInformation, InitializeAcl,
        InitializeSecurityDescriptor, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SetSecurityDescriptorControl,
        SetSecurityDescriptorDacl, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalSystemSid,
    };
    use windows::Win32::Storage::FileSystem::{
        CREATE_NEW, CreateFileW, FILE_ALL_ACCESS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_MODE,
        FlushFileBuffers, WriteFile,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PCWSTR;

    fn dpapi_err(what: &str) -> SyncError {
        SyncError::Dpapi(format!(
            "{what} failed: {}",
            std::io::Error::last_os_error()
        ))
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    // SAFETY: every raw call below is checked; buffers outlive their uses
    // and raw pointers are only dereferenced within this function.
    unsafe {
        let mut token = windows::Win32::Foundation::HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)
            .map_err(|_| dpapi_err("OpenProcessToken"))?;

        // TokenUser two-call lookup for the current user's SID.
        let mut needed: u32 = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut needed);
        let mut token_buf = vec![0u8; needed.max(64) as usize];
        GetTokenInformation(
            token,
            TokenUser,
            Some(token_buf.as_mut_ptr() as *mut std::ffi::c_void),
            token_buf.len() as u32,
            &mut needed,
        )
        .map_err(|_| dpapi_err("GetTokenInformation"))?;
        let _ = CloseHandle(token);
        let user_sid = (*(token_buf.as_ptr() as *const TOKEN_USER)).User.Sid;

        let mut system_sid_buf = vec![0u8; 256];
        let mut system_sid_len = system_sid_buf.len() as u32;
        CreateWellKnownSid(
            WinLocalSystemSid,
            None,
            Some(PSID(system_sid_buf.as_mut_ptr() as *mut std::ffi::c_void)),
            &mut system_sid_len,
        )
        .map_err(|_| dpapi_err("CreateWellKnownSid"))?;
        let system_sid = PSID(system_sid_buf.as_ptr() as *mut std::ffi::c_void);

        // ACL with FILE_ALL_ACCESS for the user and SYSTEM, then a
        // protected DACL on a fresh security descriptor.
        let mut acl_buf = vec![0u64; 512]; // 4 KiB, far above two ACEs
        let acl = acl_buf.as_mut_ptr() as *mut windows::Win32::Security::ACL;
        InitializeAcl(acl, (acl_buf.len() * 8) as u32, ACL_REVISION)
            .map_err(|_| dpapi_err("InitializeAcl"))?;
        AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS.0, user_sid)
            .map_err(|_| dpapi_err("AddAccessAllowedAce(user)"))?;
        AddAccessAllowedAce(acl, ACL_REVISION, FILE_ALL_ACCESS.0, system_sid)
            .map_err(|_| dpapi_err("AddAccessAllowedAce(SYSTEM)"))?;

        let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let p_descriptor = PSECURITY_DESCRIPTOR(&mut descriptor as *mut _ as *mut std::ffi::c_void);
        InitializeSecurityDescriptor(p_descriptor, 1)
            .map_err(|_| dpapi_err("InitializeSecurityDescriptor"))?;
        SetSecurityDescriptorDacl(p_descriptor, true, Some(acl), false)
            .map_err(|_| dpapi_err("SetSecurityDescriptorDacl"))?;
        SetSecurityDescriptorControl(p_descriptor, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
            .map_err(|_| dpapi_err("SetSecurityDescriptorControl"))?;

        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: &descriptor as *const _ as *mut std::ffi::c_void,
            bInheritHandle: false.into(),
        };

        let temporary = crate::fs_atomic::temp_path_for(path);
        let mut wide: Vec<u16> = temporary.as_os_str().encode_wide().collect();
        wide.push(0);
        let handle = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            Some(&attributes),
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .map_err(|_| dpapi_err("CreateFileW(private temp)"))?;

        let write_result = (|| -> Result<(), SyncError> {
            let mut written: u32 = 0;
            WriteFile(handle, Some(data), Some(&mut written), None)
                .map_err(|_| dpapi_err("WriteFile"))?;
            if written as usize != data.len() {
                let _ = FlushFileBuffers(handle);
                return Err(SyncError::Dpapi(format!(
                    "short write to private temp file: {written}/{} bytes",
                    data.len()
                )));
            }
            FlushFileBuffers(handle).map_err(|_| dpapi_err("FlushFileBuffers"))
        })();
        let _ = CloseHandle(handle);
        if let Err(err) = write_result {
            let _ = std::fs::remove_file(&temporary);
            return Err(err);
        }
        if let Err(err) = std::fs::rename(&temporary, path) {
            let _ = std::fs::remove_file(&temporary);
            return Err(err.into());
        }
        Ok(())
    }
}

/// Vendor-side mirror of Python's `_toml_value` for strings: JSON string
/// escaping (`json.dumps(value, ensure_ascii=False)`), which for the
/// validated ASCII credential alphabet is byte-identical to what Python
/// emits into both the TOML file and the DPAPI payload.
fn toml_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string always serializes")
}

enum Change {
    Bool(bool),
    Str(String),
    StrArray(Vec<String>),
}

fn change_item(change: &Change) -> Item {
    match change {
        Change::Bool(value) => Item::Value(TomlValue::from(*value)),
        Change::Str(value) => Item::Value(TomlValue::from(value.as_str())),
        Change::StrArray(values) => {
            let mut array = Array::new();
            for value in values {
                array.push(TomlValue::from(value.as_str()));
            }
            Item::Value(TomlValue::Array(array))
        }
    }
}

fn apply_changes(table: &mut Table, changes: &[(String, Change)]) {
    for (key, change) in changes {
        table.insert(key, change_item(change));
    }
}

/// Set `changes` inside `[table]` in `document`, mirroring Python's
/// `_merge_table_section` outcome: existing keys keep their place, new
/// keys append in `changes` order, and a managed table that exists only
/// as an inline/dotted value is rejected ("Use a [table] table ...").
/// The merged output is re-parsed, like Python's `tomllib.loads` check.
///
/// `reject_implicit` mirrors Python's two callers: `_merge_table_section`
/// (manifest_update) errors when the table has no `[table]` heading,
/// while `_set_table_key` (onlinefix) simply appends a new section,
/// which is valid TOML even when the table exists implicitly.
fn merge_table(
    mut document: DocumentMut,
    table_name: &str,
    changes: &[(String, Change)],
    reject_implicit: bool,
) -> Result<String, SyncError> {
    match document.get_mut(table_name) {
        None => {
            let mut table = Table::new();
            apply_changes(&mut table, changes);
            document[table_name] = Item::Table(table);
        }
        Some(Item::Table(table)) => {
            if reject_implicit && table.is_implicit() {
                return Err(SyncError::Parse(format!(
                    "Use a [{table_name}] table for managed configuration"
                )));
            }
            apply_changes(table, changes);
        }
        Some(_) => {
            return Err(SyncError::Parse(format!(
                "Use a [{table_name}] table for managed configuration"
            )));
        }
    }
    let output = document.to_string();
    output
        .parse::<DocumentMut>()
        .map_err(|err| SyncError::Parse(format!("merged LumaCore config does not parse: {err}")))?;
    Ok(output)
}

/// Mirror of Python's `_keys`: read the three provider credentials from
/// settings (Ryuu falling back to the legacy slot), validating format.
fn credential_values(settings: &Settings) -> Result<Vec<(String, String)>, SyncError> {
    fn validated(name: &str, value: String) -> Result<String, SyncError> {
        let valid =
            value.chars().count() <= 4096 && value.chars().all(|c| (32..127).contains(&(c as u32)));
        if !valid {
            return Err(SyncError::InvalidCredential(name.to_string()));
        }
        Ok(value)
    }

    let hubcap = validated(
        "hubcap_api_key",
        settings.get_secret(keys::MORRENUS_KEY).unwrap_or_default(),
    )?;
    let mut ryuu_premium = settings.get_secret(keys::RYUU_API_KEY).unwrap_or_default();
    if ryuu_premium.is_empty() {
        // Pre-consolidation keys live in the legacy slot; export them as
        // the single premium key this schema now carries.
        ryuu_premium = settings.get_secret(keys::RYUU_KEY).unwrap_or_default();
    }
    let ryuu_premium = validated("ryuu_premium_key", ryuu_premium)?;
    let depotbox = validated(
        "depotbox_api_key",
        settings.get_secret(keys::DEPOTBOX_KEY).unwrap_or_default(),
    )?;
    Ok(vec![
        ("hubcap_api_key".to_string(), hubcap),
        ("ryuu_premium_key".to_string(), ryuu_premium),
        ("depotbox_api_key".to_string(), depotbox),
    ])
}

/// Serialize the plaintext credential payload byte-for-byte like Python's
/// `export_credentials`: a `schema_version = 1` header line followed by
/// `{name} = {json-string}` lines and a trailing newline.
fn build_plaintext(values: &[(String, String)]) -> Vec<u8> {
    let mut text = String::from("schema_version = 1\n");
    for (name, value) in values {
        text.push_str(&format!("{name} = {}\n", toml_string(value)));
    }
    text.into_bytes()
}

/// Prefix marking the `#[cfg(test)]` DPAPI substitute (identity with
/// prefix), so TOML tests run anywhere without touching real DPAPI.
#[cfg(test)]
const TEST_DPAPI_PREFIX: &[u8] = b"TEST-DPAPI\0";

/// DPAPI-protect `data`: `CryptProtectData(plaintext, "LumaCore provider
/// credentials v1", None, None, None, 1)` in Python (flags `1` =
/// `CRYPTPROTECT_UI_FORBIDDEN`). The test seam lives behind this function:
/// under `#[cfg(test)]` it is identity-with-prefix, while the real
/// `CryptProtectData` path is exercised only by manual acceptance (DPAPI
/// output is user-bound and must never enter fixtures).
fn protect(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    #[cfg(test)]
    {
        let mut out = TEST_DPAPI_PREFIX.to_vec();
        out.extend_from_slice(data);
        Ok(out)
    }
    #[cfg(all(not(test), windows))]
    {
        dpapi_protect(data)
    }
    #[cfg(all(not(test), not(windows)))]
    {
        let _ = data;
        Err(SyncError::UnsupportedPlatform)
    }
}

fn unprotect(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    #[cfg(test)]
    {
        data.strip_prefix(TEST_DPAPI_PREFIX)
            .map(|rest| rest.to_vec())
            .ok_or_else(|| SyncError::Dpapi("not a test-protected payload".to_string()))
    }
    #[cfg(all(not(test), windows))]
    {
        dpapi_unprotect(data)
    }
    #[cfg(all(not(test), not(windows)))]
    {
        let _ = data;
        Err(SyncError::UnsupportedPlatform)
    }
}

// Compiled under `cfg(test)` too (Windows only) so the ignored
// manual test below can exercise the real FFI; the `protect` wrapper
// above still substitutes the identity seam in test builds.
#[cfg(windows)]
fn dpapi_protect(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    };
    use windows::core::PCWSTR;

    let mut description: Vec<u16> = "LumaCore provider credentials v1".encode_utf16().collect();
    description.push(0);
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let result = unsafe {
        CryptProtectData(
            &input,
            PCWSTR(description.as_ptr()),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    result.map_err(|err| SyncError::Dpapi(format!("CryptProtectData failed: {err}")))?;
    let protected =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut std::ffi::c_void)));
    }
    Ok(protected)
}

#[cfg(windows)]
fn dpapi_unprotect(data: &[u8]) -> Result<Vec<u8>, SyncError> {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptUnprotectData,
    };

    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let result = unsafe {
        CryptUnprotectData(
            &input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    result.map_err(|err| SyncError::Dpapi(format!("CryptUnprotectData failed: {err}")))?;
    let plaintext =
        unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData as *mut std::ffi::c_void)));
    }
    Ok(plaintext)
}

/// Mirror of Python's `export_credentials`: publish the DPAPI payload to
/// `lumacore/provider_credentials.dat`, skipping the write entirely when
/// the existing payload already decrypts to the same plaintext.
fn export_credentials(root: &Path, settings: &Settings) -> Result<(), SyncError> {
    let values = credential_values(settings)?;
    let mut plaintext = build_plaintext(&values);
    let result = export_plaintext(root, &plaintext);
    // Python zeroes its plaintext bytearray in a `finally`; do the same
    // best-effort wipe before returning.
    for byte in plaintext.iter_mut() {
        *byte = 0;
    }
    result
}

fn export_plaintext(root: &Path, plaintext: &[u8]) -> Result<(), SyncError> {
    let target = root.join("lumacore/provider_credentials.dat");
    if let Ok(metadata) = std::fs::metadata(&target) {
        if metadata.is_file() && metadata.len() <= 65536 {
            match std::fs::read(&target)
                .ok()
                .and_then(|bytes| unprotect(&bytes).ok())
            {
                Some(previous) if previous == plaintext => return Ok(()),
                _ => {
                    tracing::debug!(
                        "Replacing stale or unreadable LumaCore credential export at {}",
                        target.display()
                    )
                }
            }
        }
    }
    let encrypted = protect(plaintext)?;
    atomic_write_private(&target, &encrypted)
}

/// Mirror of Python's `sync_runtime_configuration` (returns `Err` where
/// Python returns `False`). Publishes credentials first, then writes
/// `lumacore.toml` only when the merged output differs from the file.
pub fn sync_provider_credentials(steam_path: &Path, settings: &Settings) -> Result<(), SyncError> {
    if !steam_path.join("steam.exe").is_file() || !steam_path.join("steamclient64.dll").is_file() {
        tracing::debug!("LumaCore configuration skipped for invalid Steam installation");
        return Err(SyncError::InvalidSteamInstall);
    }
    let _guard = sync_lock();
    tracing::debug!("Synchronizing LumaCore provider configuration");

    let config_path = steam_path.join("lumacore.toml");
    let (text, document) = read_config(&config_path)?;

    let mut changes: Vec<(String, Change)> = vec![(
        "credentials_file".to_string(),
        Change::Str("lumacore/provider_credentials.dat".to_string()),
    )];

    match settings.raw_get(keys::MANIFEST_UPDATE_ENABLED) {
        Some(raw) => {
            // Python: `enabled is True` — strict bool identity, so a
            // stored string "true" does NOT enable it.
            changes.push((
                "enabled".to_string(),
                Change::Bool(matches!(raw, Value::Boolean(true))),
            ));
        }
        None => {
            if document.get("manifest_update").is_none() {
                // Legacy [manifest_fetch] migration (Python lines 226-233).
                let legacy = document.get("manifest_fetch").and_then(Item::as_table);
                let has_legacy_keys = legacy.is_some_and(|table| {
                    ["archive_enabled", "archive_url", "archive_dir"]
                        .iter()
                        .any(|key| table.get(*key).is_some())
                });
                let legacy_enabled = if has_legacy_keys {
                    legacy
                        .and_then(|table| table.get("archive_enabled"))
                        .and_then(Item::as_bool)
                        .unwrap_or(true)
                } else {
                    false
                };
                changes.push(("enabled".to_string(), Change::Bool(legacy_enabled)));
                if has_legacy_keys {
                    changes.push((
                        "sources".to_string(),
                        Change::StrArray(vec!["custom".to_string()]),
                    ));
                    let archive_url = legacy
                        .and_then(|table| table.get("archive_url"))
                        .and_then(Item::as_str)
                        .unwrap_or(LEGACY_ARCHIVE_URL);
                    changes.push((
                        "archive_url".to_string(),
                        Change::Str(archive_url.to_string()),
                    ));
                    if let Some(dir) = legacy
                        .and_then(|table| table.get("archive_dir"))
                        .and_then(Item::as_str)
                        .filter(|dir| !dir.is_empty())
                    {
                        changes.push((
                            "local_sources".to_string(),
                            Change::StrArray(vec![dir.to_string()]),
                        ));
                    }
                }
            }
        }
    }

    if let Some(raw) = settings.raw_get(keys::MANIFEST_UPDATE_SOURCES) {
        let Value::String(raw_sources) = raw else {
            return Err(SyncError::InvalidSources(
                "Manifest sources setting is not a string".to_string(),
            ));
        };
        let selected: Vec<String> = raw_sources
            .as_str()
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let unique: std::collections::HashSet<&String> = selected.iter().collect();
        if unique.len() != selected.len()
            || selected
                .iter()
                .any(|s| !CAPABILITY_NAMES.contains(&s.as_str()))
        {
            return Err(SyncError::InvalidSources(format!(
                "Manifest sources must be unique names from {}",
                CAPABILITY_NAMES.join(", ")
            )));
        }
        changes.push(("sources".to_string(), Change::StrArray(selected)));
    }

    changes.push((
        "ryuu_credential_type".to_string(),
        Change::Str("premium".to_string()),
    ));

    let output = merge_table(document, "manifest_update", &changes, true)?;
    export_credentials(steam_path, settings)?;
    if output != text {
        atomic_write(&config_path, output.as_bytes())?;
    }
    tracing::debug!(
        "LumaCore provider configuration synchronized (lumacore.toml rewritten={})",
        output != text
    );
    Ok(())
}

/// Mirror of Python's `sync_onlinefix_settings`: write only the
/// `show_presence` key of `[onlinefix]`, leaving the rest of the file
/// (comments, per-app lists) untouched. The caller resolves the setting;
/// `show` is the already-interpreted boolean.
pub fn sync_onlinefix_presence(steam_path: &Path, show: bool) -> Result<(), SyncError> {
    if !steam_path.join("steamclient64.dll").is_file() {
        tracing::debug!("Online-fix configuration skipped for invalid Steam installation");
        return Err(SyncError::InvalidSteamInstall);
    }
    let _guard = sync_lock();

    let config_path = steam_path.join("lumacore.toml");
    let (text, document) = read_config(&config_path)?;
    let output = merge_table(
        document,
        "onlinefix",
        &[("show_presence".to_string(), Change::Bool(show))],
        false,
    )?;
    if output != text {
        atomic_write(&config_path, output.as_bytes())?;
    }
    tracing::debug!("Synchronized LumaCore online-fix presence={show}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plaintext_payload_matches_python_format() {
        let values = vec![
            ("hubcap_api_key".to_string(), "hubcap-secret".to_string()),
            ("ryuu_premium_key".to_string(), "ryuu-secret".to_string()),
            (
                "depotbox_api_key".to_string(),
                "depotbox-secret".to_string(),
            ),
        ];
        let plaintext = build_plaintext(&values);
        assert_eq!(
            String::from_utf8(plaintext).unwrap(),
            "schema_version = 1\n\
             hubcap_api_key = \"hubcap-secret\"\n\
             ryuu_premium_key = \"ryuu-secret\"\n\
             depotbox_api_key = \"depotbox-secret\"\n"
        );
    }

    #[test]
    fn protect_test_seam_prefixes_and_roundtrips() {
        let protected = protect(b"payload").unwrap();
        let mut expected = TEST_DPAPI_PREFIX.to_vec();
        expected.extend_from_slice(b"payload");
        assert_eq!(protected, expected);
        assert_eq!(unprotect(&protected).unwrap(), b"payload");
    }

    #[test]
    fn plaintext_payload_quoting_matches_python_json_dumps() {
        // A secret containing `"` and `\` (both legal in the validated
        // 32..127 alphabet) must serialize byte-exactly like Python's
        // `json.dumps(value, ensure_ascii=False)`: `"` -> `\"` and
        // `\` -> `\\`. Expected bytes verified against CPython's
        // json.dumps for this exact input.
        let values = vec![
            ("hubcap_api_key".to_string(), "a\"b\\c".to_string()),
            ("ryuu_premium_key".to_string(), String::new()),
            ("depotbox_api_key".to_string(), String::new()),
        ];
        let plaintext = build_plaintext(&values);
        assert_eq!(
            String::from_utf8(plaintext).unwrap(),
            "schema_version = 1\n\
             hubcap_api_key = \"a\\\"b\\\\c\"\n\
             ryuu_premium_key = \"\"\n\
             depotbox_api_key = \"\"\n"
        );
    }

    /// Manual acceptance for the real DPAPI path: the unit suite uses
    /// the identity seam in `protect`/`unprotect`, so the actual
    /// `CryptProtectData`/`CryptUnprotectData` FFI (blob handling,
    /// `LocalFree`) is only compile-checked by `cargo test`. Run
    /// explicitly on a Windows dev box:
    /// `cargo test -p neomidra-core real_dpapi -- --ignored`
    #[cfg(windows)]
    #[test]
    #[ignore = "manual: real DPAPI on Windows"]
    fn real_dpapi_roundtrip_manual() {
        let plaintext = b"schema_version = 1\nhubcap_api_key = \"manual-check\"\n";
        let protected = dpapi_protect(plaintext).expect("CryptProtectData should succeed");
        assert_ne!(protected, plaintext, "protected output must be ciphertext");
        let recovered = dpapi_unprotect(&protected).expect("CryptUnprotectData should succeed");
        assert_eq!(recovered, plaintext);
    }
}
