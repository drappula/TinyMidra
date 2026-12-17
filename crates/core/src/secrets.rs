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

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crypto_secretbox::{
    Key, Nonce, XSalsa20Poly1305,
    aead::{Aead, AeadCore, KeyInit, OsRng},
};
use std::path::Path;

// Mirrors `SERVICE` / `KEYNAME` in `sff/core/secret_store.py`.
const SERVICE: &str = "sff_tool";
const KEYNAME: &str = "master_key";
const KEY_FILE_NAME: &str = ".sff_encryption_key";
const KEY_SIZE: usize = 32;
const NONCE_SIZE: usize = 24;
const TAG_SIZE: usize = 16;

/// Machine-local secretbox used to encrypt settings secrets.
///
/// Wire-compatible with the Python implementation: XSalsa20-Poly1305 via
/// NaCl SecretBox, serialized as `nonce (24) || mac (16) || ciphertext`.
pub struct Secrets {
    key: [u8; KEY_SIZE],
}

impl Secrets {
    /// Load the master key, mirroring Python's `_load_or_create_secret_key`
    /// order: OS keyring first, then the `<data_dir>/.sff_encryption_key`
    /// file fallback, else generate a new key, write the file fallback,
    /// and store the key in the OS keyring. After obtaining a key from the
    /// keyring, the file fallback is kept in sync (best effort).
    pub fn load_or_create(data_dir: &Path) -> std::io::Result<Self> {
        let entry = keyring_entry();
        let keyring_read = match &entry {
            Some(entry) => entry.get_password(),
            None => Err(keyring::Error::NoEntry),
        };
        load_or_create_with_keyring(data_dir, entry.as_ref(), keyring_read)
    }

    /// Encrypt `plaintext`, returning `nonce (24) || mac (16) || ciphertext`
    /// exactly as PyNaCl's `SecretBox.encrypt` does.
    pub fn encrypt(&self, plaintext: &str) -> Vec<u8> {
        let cipher = XSalsa20Poly1305::new(Key::from_slice(&self.key));
        let nonce = XSalsa20Poly1305::generate_nonce(&mut OsRng);
        let mut out = Vec::with_capacity(NONCE_SIZE + TAG_SIZE + plaintext.len());
        out.extend_from_slice(&nonce);
        out.extend_from_slice(
            &cipher
                .encrypt(&nonce, plaintext.as_bytes())
                .expect("XSalsa20Poly1305 encryption of a valid nonce cannot fail"),
        );
        out
    }

    /// Decrypt ciphertext produced by [`Secrets::encrypt`] (or PyNaCl).
    /// Returns `None` on any failure, mirroring Python's `keyring_decrypt`.
    pub fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
        if ciphertext.len() < NONCE_SIZE + TAG_SIZE {
            return None;
        }
        let (nonce, bytes) = ciphertext.split_at(NONCE_SIZE);
        let cipher = XSalsa20Poly1305::new(Key::from_slice(&self.key));
        let plaintext = cipher.decrypt(Nonce::from_slice(nonce), bytes).ok()?;
        String::from_utf8(plaintext).ok()
    }
}

/// Resolve the master key from an already-attempted keyring read and the
/// file fallback. Ambiguous keyring failures never overwrite keyring state:
/// use a valid file fallback if present, otherwise fail rather than rotating
/// the key and orphaning existing secrets.
fn load_or_create_with_keyring(
    data_dir: &Path,
    entry: Option<&keyring::Entry>,
    keyring_read: Result<String, keyring::Error>,
) -> std::io::Result<Secrets> {
    let mut may_generate = true;
    match keyring_read {
        Ok(saved) => match decode_key(saved.as_bytes()) {
            Some(key) => {
                if let Err(err) = save_key_to_file(data_dir, &key) {
                    tracing::warn!(
                        "secrets: could not sync keyring key to file fallback in {}: {err}",
                        data_dir.display()
                    );
                }
                return Ok(Secrets { key });
            }
            None => {
                tracing::debug!("secrets: keyring key undecodable; trying file fallback");
                may_generate = false;
            }
        },
        Err(keyring::Error::NoEntry) => {
            tracing::debug!("secrets: OS keyring entry missing; trying file fallback");
        }
        Err(err) => {
            tracing::debug!("secrets: keyring lookup failed ({err}); trying file fallback");
            may_generate = false;
        }
    }

    let path = data_dir.join(KEY_FILE_NAME);
    match std::fs::read(&path) {
        Ok(raw) => {
            if let Some(key) = decode_key(&raw) {
                return Ok(Secrets { key });
            }
            tracing::debug!("secrets: key file {} undecodable", path.display());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // First run: no key file yet, generation below may create it.
        }
        Err(err) => {
            tracing::debug!("secrets: could not read key file {}: {err}", path.display());
            return Err(err);
        }
    }

    if !may_generate {
        return Err(std::io::Error::other(
            "secret store unavailable and no usable master-key fallback",
        ));
    }

    tracing::debug!("secrets: generating new master key");
    let generated = XSalsa20Poly1305::generate_key(&mut OsRng);
    let mut key = [0u8; KEY_SIZE];
    key.copy_from_slice(&generated);
    save_key_to_file(data_dir, &key)?;
    if let Some(entry) = entry
        && let Err(err) = entry.set_password(&STANDARD.encode(key))
    {
        tracing::debug!("secrets: could not store generated key in OS keyring: {err}");
    }
    Ok(Secrets { key })
}

/// Decode base64 key material into a 32-byte key. Invalid base64 or a wrong
/// length is treated as a miss, like Python's `_load_key_from_file` returning
/// `None` on any decode error.
fn decode_key(value: &[u8]) -> Option<[u8; KEY_SIZE]> {
    let decoded = STANDARD.decode(value.trim_ascii()).ok()?;
    decoded.try_into().ok()
}

fn save_key_to_file(data_dir: &Path, key: &[u8; KEY_SIZE]) -> std::io::Result<()> {
    let path = data_dir.join(KEY_FILE_NAME);
    crate::fs_atomic::write_atomic(&path, STANDARD.encode(key).as_bytes())?;
    apply_file_permissions(&path);
    Ok(())
}

fn keyring_entry() -> Option<keyring::Entry> {
    // Windows: python-keyring stores the credential under target == service,
    // while the Rust crate's default mapping is "{user}.{service}", which
    // Python would not find. Pinning the target keeps the two compatible.
    #[cfg(windows)]
    {
        keyring::Entry::new_with_target(SERVICE, SERVICE, KEYNAME).ok()
    }
    #[cfg(not(windows))]
    {
        keyring::Entry::new(SERVICE, KEYNAME).ok()
    }
}

#[cfg(windows)]
fn apply_file_permissions(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW},
        core::PCWSTR,
    };

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // FILE_ATTRIBUTE_HIDDEN; failures are logged and ignored, as in Python.
    if let Err(err) = unsafe { SetFileAttributesW(PCWSTR(wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN) } {
        tracing::debug!("secrets: could not hide key file {}: {err}", path.display());
    }
}

#[cfg(unix)]
fn apply_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    // Owner read/write only, as in Python; failures are logged and ignored.
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        tracing::debug!(
            "secrets: could not restrict key file {} permissions: {err}",
            path.display()
        );
    }
}

#[cfg(not(any(windows, unix)))]
fn apply_file_permissions(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::{Secrets, keyring_entry, load_or_create_with_keyring};
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use std::sync::Once;

    static MOCK_KEYRING: Once = Once::new();

    // Force the file fallback: replace the OS keyring with keyring's
    // in-memory mock store (empty, so every lookup misses) so tests never
    // touch the developer's real credential manager.
    fn force_mock_keyring() {
        MOCK_KEYRING.call_once(|| {
            keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        });
    }

    fn write_fixed_key_file(dir: &std::path::Path) {
        std::fs::write(dir.join(".sff_encryption_key"), STANDARD.encode([7u8; 32])).unwrap();
    }

    #[test]
    fn secrets_roundtrip_with_file_key() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        write_fixed_key_file(dir.path());
        let s = Secrets::load_or_create(dir.path()).unwrap();
        let ct = s.encrypt("hubcap-test-key");
        assert_eq!(ct.len(), 24 + 16 + b"hubcap-test-key".len());
        assert_eq!(s.decrypt(&ct).as_deref(), Some("hubcap-test-key"));
        assert_eq!(s.decrypt(&ct[..ct.len() - 1]), None);
    }

    #[test]
    fn secrets_missing_key_file_is_created() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        let s = Secrets::load_or_create(dir.path()).unwrap();
        assert!(dir.path().join(".sff_encryption_key").exists());
        assert_eq!(s.decrypt(&s.encrypt("x")).as_deref(), Some("x"));
    }

    #[test]
    fn keyring_read_error_does_not_overwrite_existing_keyring_entry() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        let entry = keyring_entry().unwrap();
        let old_key = STANDARD.encode([9u8; 32]);
        entry.set_password(&old_key).unwrap();

        let result = load_or_create_with_keyring(
            dir.path(),
            Some(&entry),
            Err(keyring::Error::PlatformFailure(Box::new(
                std::io::Error::other("credential store locked"),
            ))),
        );

        assert!(result.is_err(), "ambiguous keyring failure must not rotate");
        assert_eq!(
            entry.get_password().unwrap(),
            old_key,
            "existing keyring key must be preserved"
        );
        assert!(
            !dir.path().join(".sff_encryption_key").exists(),
            "no replacement file key should be generated"
        );
    }

    #[test]
    fn keyring_read_error_uses_valid_file_fallback() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        write_fixed_key_file(dir.path());
        let entry = keyring_entry().unwrap();

        let secrets = load_or_create_with_keyring(
            dir.path(),
            Some(&entry),
            Err(keyring::Error::NoStorageAccess(Box::new(
                std::io::Error::other("credential store unavailable"),
            ))),
        )
        .unwrap();

        assert_eq!(secrets.decrypt(&secrets.encrypt("x")).as_deref(), Some("x"));
    }

    #[test]
    fn secrets_decrypts_pynacl_fixture() {
        force_mock_keyring();
        let dir = tempfile::tempdir().unwrap();
        write_fixed_key_file(dir.path());
        let s = Secrets::load_or_create(dir.path()).unwrap();
        // Captured from Python with the same key (bytes([7] * 32)):
        //   base64.b64encode(SecretBox(k).encrypt(b'hubcap-test-key'))
        let ct = STANDARD
            .decode("2NqgmUM7UDV3hgGzFK5MTTe5vTxZXqiZECmlZRYjlDV3wQz9tUE/wkaW89ikSbLIGmxIqWszJA==")
            .unwrap();
        assert_eq!(s.decrypt(&ct).as_deref(), Some("hubcap-test-key"));
    }
}
