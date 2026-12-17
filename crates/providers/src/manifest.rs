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

//! Steam manifest section parse and filename decryption,
//! transliteration of `sff/manifest/crypto.py` (section magics,
//! `<II` headers, payload/metadata protobufs, AES filename
//! scheme), with the zip-entry-0 unwrap of
//! `sff/zip.py:read_nth_file_from_zip_bytes` via
//! `_stream_from_manifest_bytes`.
//!
//! Deliberate deviations from `crypto.py`'s literal text, each
//! flagged here (and in the Task 18 report):
//! - Filename decryption is *strict and flag-gated*: it runs only
//!   when `metadata.filenames_encrypted` is set, and any failure
//!   (base64, padding, UTF-8) is an error. `crypto.py` decrypts
//!   unconditionally and swallows every per-file failure,
//!   returning the ciphertext name unchanged — with the wrong
//!   depot key it silently produces a still-encrypted manifest.
//!   The strict reading matches the other Python consumer,
//!   `sff/downloads/native_downloader.py::decode_manifest`,
//!   which probe-decrypts and raises on a wrong key, and the
//!   brief's wrong-key test. Flag-gating also keeps plaintext
//!   manifests (`filenames_encrypted == false`) from being fed
//!   to the cipher at all (both Python paths were verified to
//!   mangle-or-fail plaintext names when applied blindly).
//! - All four sections (payload, metadata, signature, bare end
//!   magic) are read and magic-checked, as in
//!   `native_downloader.decode_manifest`; `crypto.py`'s save path
//!   stops after metadata and drops the signature unchecked.
//! - There is no re-serializing decrypt-and-save path: the port
//!   only ever reads manifests (identity inspect + filename
//!   decrypt-validation), so no written `crc_clear` consistency
//!   question arises.

use aes::Aes256;
use base64::Engine;
use cipher::block_padding::Pkcs7;
use cipher::generic_array::GenericArray;
use cipher::generic_array::typenum::{U16, U32};
use cipher::{BlockDecryptMut, KeyInit, KeyIvInit};
use prost::Message;
use std::borrow::Cow;
use std::io::Read;

/// `PROTOBUF_PAYLOAD_MAGIC` in `sff/manifest/crypto.py`.
const PROTOBUF_PAYLOAD_MAGIC: u32 = 0x71F6_17D0;
/// `PROTOBUF_METADATA_MAGIC`.
const PROTOBUF_METADATA_MAGIC: u32 = 0x1F48_12BE;
/// `PROTOBUF_SIGNATURE_MAGIC`.
const PROTOBUF_SIGNATURE_MAGIC: u32 = 0x1B81_B817;
/// `PROTOBUF_ENDOFMANIFEST_MAGIC`.
const PROTOBUF_ENDOFMANIFEST_MAGIC: u32 = 0x32C4_15AB;
/// `MAX_MANIFEST` in `sff/manifest/identity.py`: expanded-size cap
/// for the zip-wrapped (CDN container) form.
const MAX_MANIFEST_BYTES: usize = 64 * 1024 * 1024;

/// True when the bytes start with the Steam manifest payload magic
/// (`crypto.py::has_manifest_magic`, bytes form). Catches CDN
/// error pages (HTML) saved as `.manifest` files.
pub fn has_manifest_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 4
        && u32::from_le_bytes(bytes[..4].try_into().expect("4-byte magic slice"))
            == PROTOBUF_PAYLOAD_MAGIC
}

/// Identity of a parsed manifest, from `ContentManifestMetadata`
/// fields 1 (`depot_id`), 2 (`gid_manifest`) and 5
/// (`cb_disk_original`) — the same triple `identity.py`'s
/// `inspect_manifest` plus the metadata printout surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestInfo {
    pub depot_id: String,
    pub manifest_gid: String,
    pub size_on_disk: u64,
}

/// Failure modes of manifest parse/decrypt, mirroring the Python
/// raise points (`ValueError` on section shape, protobuf decode
/// errors, AES padding/UTF-8 failures on filenames).
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    #[error("manifest section header is incomplete")]
    TruncatedHeader,
    #[error("bad manifest section magic: {got:#x} (expected {expected:#x})")]
    BadMagic { expected: u32, got: u32 },
    #[error("manifest {section} section is truncated")]
    TruncatedSection { section: &'static str },
    #[error("manifest protobuf invalid: {0}")]
    Protobuf(#[from] prost::DecodeError),
    #[error("manifest invalid: {0}")]
    Invalid(String),
    #[error("manifest filename cannot be decrypted with this depot key: {0}")]
    FilenameDecrypt(String),
    #[error("manifest zip container unreadable: {0}")]
    Zip(String),
    #[error("manifest missing identity: depot_id {depot_id}, gid_manifest {gid}")]
    MissingIdentity { depot_id: u32, gid: u64 },
}

/// `ContentManifestPayload` — only the fields `crypto.py` reads
/// or rewrites (field numbers from the `steam` package pb2).
#[derive(prost::Message)]
struct ContentManifestPayload {
    #[prost(message, repeated, tag = "1")]
    mappings: Vec<FileMapping>,
}

#[derive(prost::Message)]
struct FileMapping {
    #[prost(string, tag = "1")]
    filename: String,
    #[prost(uint64, tag = "2")]
    size: u64,
    #[prost(uint32, tag = "3")]
    flags: u32,
    #[prost(bytes = "vec", tag = "4")]
    sha_filename: Vec<u8>,
    #[prost(bytes = "vec", tag = "5")]
    sha_content: Vec<u8>,
    #[prost(message, repeated, tag = "6")]
    chunks: Vec<ChunkData>,
    #[prost(string, tag = "7")]
    linktarget: String,
}

#[derive(prost::Message)]
struct ChunkData {
    #[prost(bytes = "vec", tag = "1")]
    sha: Vec<u8>,
    #[prost(fixed32, tag = "2")]
    crc: u32,
    #[prost(uint64, tag = "3")]
    offset: u64,
    #[prost(uint32, tag = "4")]
    cb_original: u32,
    #[prost(uint32, tag = "5")]
    cb_compressed: u32,
}

/// `ContentManifestMetadata` — all nine pb2 fields, since the
/// decrypted-manifest write reserializes the whole message with
/// `crc_clear`/`filenames_encrypted` updated.
#[derive(prost::Message)]
struct ContentManifestMetadata {
    #[prost(uint32, tag = "1")]
    depot_id: u32,
    #[prost(uint64, tag = "2")]
    gid_manifest: u64,
    #[prost(uint32, tag = "3")]
    creation_time: u32,
    #[prost(bool, tag = "4")]
    filenames_encrypted: bool,
    #[prost(uint64, tag = "5")]
    cb_disk_original: u64,
    #[prost(uint64, tag = "6")]
    cb_disk_compressed: u64,
    #[prost(uint32, tag = "7")]
    unique_chunks: u32,
    #[prost(uint32, tag = "8")]
    crc_encrypted: u32,
    #[prost(uint32, tag = "9")]
    crc_clear: u32,
}

struct ParsedManifest {
    payload: ContentManifestPayload,
    metadata: ContentManifestMetadata,
}

/// Parse and decrypt-validate a manifest (raw or zip-wrapped),
/// returning its embedded identity. Filename decryption is
/// strict: with `filenames_encrypted` set, a wrong depot key is
/// an error, not a silent pass-through (see module docs).
pub fn decrypt_manifest(bytes: &[u8], depot_key: &[u8; 32]) -> Result<ManifestInfo, ManifestError> {
    let mut parsed = parse_manifest(bytes)?;
    decrypt_mappings(&mut parsed.payload, &parsed.metadata, depot_key)?;
    Ok(manifest_info(&parsed.metadata))
}

fn manifest_info(metadata: &ContentManifestMetadata) -> ManifestInfo {
    ManifestInfo {
        depot_id: metadata.depot_id.to_string(),
        manifest_gid: metadata.gid_manifest.to_string(),
        size_on_disk: metadata.cb_disk_original,
    }
}

/// Keyless identity inspect: parse the section headers and the
/// payload/metadata protobufs (raw or zip-wrapped) and return the
/// embedded identity, without any key or filename decryption —
/// the `inspect_manifest` gate in `sff/manifest/identity.py` that
/// `sff/zip.py` applies to every bundle manifest. Zero-valued
/// metadata identity (`depot_id`/`gid_manifest` absent or 0) is
/// rejected like Python's "Missing manifest identity" check;
/// unlike [`decrypt_manifest`], Ok here never carries a zero
/// identity.
pub fn inspect_manifest(bytes: &[u8]) -> Result<ManifestInfo, ManifestError> {
    let parsed = parse_manifest(bytes)?;
    if parsed.metadata.depot_id == 0 || parsed.metadata.gid_manifest == 0 {
        return Err(ManifestError::MissingIdentity {
            depot_id: parsed.metadata.depot_id,
            gid: parsed.metadata.gid_manifest,
        });
    }
    Ok(manifest_info(&parsed.metadata))
}

fn parse_manifest(bytes: &[u8]) -> Result<ParsedManifest, ManifestError> {
    let data = unwrap_zip_entry0(bytes)?;
    if !(28..=MAX_MANIFEST_BYTES).contains(&data.len()) {
        return Err(ManifestError::Invalid(
            "Manifest size out of bounds".to_string(),
        ));
    }
    let mut pos = 0usize;
    let mut field_count = 0usize;
    let mut payload_bytes: Option<&[u8]> = None;
    let mut metadata_bytes: Option<&[u8]> = None;
    let sections: [(u32, WireKind, &'static str); 3] = [
        (PROTOBUF_PAYLOAD_MAGIC, WireKind::Payload, "payload"),
        (PROTOBUF_METADATA_MAGIC, WireKind::Metadata, "metadata"),
        (PROTOBUF_SIGNATURE_MAGIC, WireKind::Signature, "signature"),
    ];
    for (index, (expected_magic, kind, section)) in sections.iter().enumerate() {
        if data.len() - pos < 8 {
            return Err(ManifestError::TruncatedSection { section });
        }
        let magic = u32::from_le_bytes(data[pos..pos + 4].try_into().expect("magic bytes"));
        let size =
            u32::from_le_bytes(data[pos + 4..pos + 8].try_into().expect("size bytes")) as usize;
        if magic != *expected_magic {
            return Err(ManifestError::BadMagic {
                expected: *expected_magic,
                got: magic,
            });
        }
        pos += 8;
        if size > data.len() - pos {
            return Err(ManifestError::TruncatedSection { section });
        }
        if index > 0 && size > 65_536 {
            return Err(ManifestError::Invalid(
                "Invalid manifest section".to_string(),
            ));
        }
        let body = &data[pos..pos + size];
        validate_wire(body, *kind, &mut field_count).map_err(ManifestError::Invalid)?;
        match index {
            0 => payload_bytes = Some(body),
            1 => metadata_bytes = Some(body),
            _ => {}
        }
        pos += size;
    }
    if data.len() - pos != 4 {
        return Err(ManifestError::Invalid(
            "Invalid manifest terminal".to_string(),
        ));
    }
    let end = u32::from_le_bytes(data[pos..pos + 4].try_into().expect("4-byte end magic"));
    if end != PROTOBUF_ENDOFMANIFEST_MAGIC {
        return Err(ManifestError::BadMagic {
            expected: PROTOBUF_ENDOFMANIFEST_MAGIC,
            got: end,
        });
    }
    Ok(ParsedManifest {
        payload: ContentManifestPayload::decode(payload_bytes.expect("payload section"))?,
        metadata: ContentManifestMetadata::decode(metadata_bytes.expect("metadata section"))?,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WireKind {
    Payload,
    Metadata,
    Signature,
    File,
    Chunk,
}

#[derive(Default)]
struct WireIdentity {
    depot: Option<u64>,
    gid: Option<u64>,
}

/// `_varint` in `sff/manifest/identity.py`: canonical 64-bit varint,
/// max 10 bytes, last byte <= 1, no overlong zero tails.
fn wire_varint(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut value: u64 = 0;
    for i in 0..10 {
        if *pos >= data.len() {
            return Err("Truncated manifest varint".to_string());
        }
        let byte = data[*pos];
        *pos += 1;
        if i == 9 && byte > 1 {
            return Err("Manifest varint overflow".to_string());
        }
        value |= ((byte & 127) as u64) << (i * 7);
        if byte & 128 == 0 {
            if i > 0 && byte == 0 {
                return Err("Overlong manifest varint".to_string());
            }
            return Ok(value);
        }
    }
    Err("Overlong manifest varint".to_string())
}

/// Bounded protobuf wire validation mirroring `_wire` in
/// `sff/manifest/identity.py` before prost ever sees the bytes:
/// per-kind field/wire-type rules, integer-overflow bounds, duplicate
/// metadata identity rejection, truncated-field checks, and the shared
/// 4,000,000-field cap.
fn validate_wire(data: &[u8], kind: WireKind, count: &mut usize) -> Result<WireIdentity, String> {
    let mut pos = 0usize;
    let mut ids = WireIdentity::default();
    while pos < data.len() {
        *count += 1;
        if *count > 4_000_000 {
            return Err("Manifest field limit".to_string());
        }
        let tag = wire_varint(data, &mut pos)?;
        let field = tag >> 3;
        let wire = (tag & 7) as u8;
        if field == 0 || field > 0x1fff_ffff {
            return Err("Invalid manifest field".to_string());
        }
        match kind {
            WireKind::Metadata if field <= 9 && wire != 0 => {
                return Err("Invalid metadata wire type".to_string());
            }
            WireKind::File if field <= 7 => {
                let expected = if field == 2 || field == 3 { 0 } else { 2 };
                if wire != expected {
                    return Err("Invalid file wire type".to_string());
                }
            }
            WireKind::Chunk if field <= 5 => {
                let expected = match field {
                    1 => 2,
                    2 => 5,
                    _ => 0,
                };
                if wire != expected {
                    return Err("Invalid chunk wire type".to_string());
                }
            }
            _ => {}
        }
        if ((kind == WireKind::Payload && field == 1)
            || (kind == WireKind::File && field == 6)
            || (kind == WireKind::Signature && field == 1))
            && wire != 2
        {
            return Err("Invalid manifest message wire type".to_string());
        }
        match wire {
            0 => {
                let value = wire_varint(data, &mut pos)?;
                if ((kind == WireKind::File && field == 3)
                    || (kind == WireKind::Chunk && (field == 4 || field == 5)))
                    && value > 0xffff_ffff
                {
                    return Err("Manifest field integer overflow".to_string());
                }
                if kind == WireKind::Metadata {
                    if ([1u64, 3, 7, 8, 9].contains(&field) && value > 0xffff_ffff)
                        || (field == 4 && value > 1)
                    {
                        return Err("Metadata integer overflow".to_string());
                    }
                    if field == 1 {
                        if ids.depot.is_some() {
                            return Err("Duplicate manifest identity".to_string());
                        }
                        ids.depot = Some(value);
                    } else if field == 2 {
                        if ids.gid.is_some() {
                            return Err("Duplicate manifest identity".to_string());
                        }
                        ids.gid = Some(value);
                    }
                }
            }
            1 => pos += 8,
            5 => pos += 4,
            2 => {
                let length = wire_varint(data, &mut pos)?;
                if length > (data.len() - pos) as u64 {
                    return Err("Truncated manifest field".to_string());
                }
                let length = length as usize;
                let child = &data[pos..pos + length];
                if kind == WireKind::Payload && field == 1 {
                    validate_wire(child, WireKind::File, count)?;
                } else if kind == WireKind::File && field == 6 {
                    validate_wire(child, WireKind::Chunk, count)?;
                }
                pos += length;
            }
            _ => return Err("Unsupported manifest wire type".to_string()),
        }
        if pos > data.len() {
            return Err("Truncated manifest field".to_string());
        }
    }
    Ok(ids)
}

/// `_stream_from_manifest_bytes` in `crypto.py`: entry 0 of the
/// zip when the input is a zip, else the bytes untouched. The
/// member read is bounded at `MAX_MANIFEST` (the cap
/// `identity.py` enforces on this content downstream).
fn unwrap_zip_entry0(bytes: &[u8]) -> Result<Cow<'_, [u8]>, ManifestError> {
    let mut archive = match zip::ZipArchive::new(std::io::Cursor::new(bytes)) {
        Ok(archive) => archive,
        Err(_) => return Ok(Cow::Borrowed(bytes)),
    };
    if archive.is_empty() {
        return Err(ManifestError::Zip("empty zip container".to_string()));
    }
    let mut entry = archive
        .by_index(0)
        .map_err(|err| ManifestError::Zip(err.to_string()))?;
    if entry.size() > MAX_MANIFEST_BYTES as u64 {
        return Err(ManifestError::Zip(format!(
            "zip entry too large: {} bytes (limit {MAX_MANIFEST_BYTES})",
            entry.size()
        )));
    }
    let mut data = Vec::new();
    entry
        .by_ref()
        .take(MAX_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|err| ManifestError::Zip(err.to_string()))?;
    if data.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::Zip(format!(
            "zip entry exceeds {MAX_MANIFEST_BYTES}-byte limit"
        )));
    }
    Ok(Cow::Owned(data))
}

/// Decrypt every mapping filename/linktarget in place when the
/// metadata says names are encrypted; plaintext manifests pass
/// through untouched. Strict (see module docs).
fn decrypt_mappings(
    payload: &mut ContentManifestPayload,
    metadata: &ContentManifestMetadata,
    depot_key: &[u8; 32],
) -> Result<(), ManifestError> {
    if !metadata.filenames_encrypted {
        return Ok(());
    }
    for mapping in &mut payload.mappings {
        if !mapping.filename.is_empty() {
            let encrypted = std::mem::take(&mut mapping.filename);
            mapping.filename = decrypt_filename(&encrypted, depot_key)?;
        }
        if !mapping.linktarget.is_empty() {
            let encrypted = std::mem::take(&mut mapping.linktarget);
            mapping.linktarget = decrypt_filename(&encrypted, depot_key)?;
        }
    }
    Ok(())
}

/// `crypto.py::decrypt_filename`, strict form: base64 blob is
/// `ECB(key, IV) || CBC(key, IV, PKCS7(name))`; strip trailing
/// NUL padding and UTF-8 decode.
fn decrypt_filename(encoded: &str, depot_key: &[u8; 32]) -> Result<String, ManifestError> {
    // `_decrypt_filename` in native_downloader.py strips
    // whitespace before decoding; Steam blobs carry none.
    let cleaned: Vec<u8> = encoded
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&cleaned)
        .map_err(|err| ManifestError::FilenameDecrypt(format!("base64 decode failed: {err}")))?;
    if decoded.len() < 32 || decoded.len() % 16 != 0 {
        return Err(ManifestError::FilenameDecrypt(format!(
            "ciphertext too short or not block-aligned: {} bytes",
            decoded.len()
        )));
    }
    let key = GenericArray::<u8, U32>::clone_from_slice(depot_key);
    let mut iv = GenericArray::<u8, U16>::clone_from_slice(&decoded[..16]);
    Aes256::new(&key).decrypt_block_mut(&mut iv);
    let plain = cbc::Decryptor::<Aes256>::new(&key, &iv)
        .decrypt_padded_vec_mut::<Pkcs7>(&decoded[16..])
        .map_err(|err| {
            ManifestError::FilenameDecrypt(format!("AES-CBC decrypt/unpad failed: {err}"))
        })?;
    let end = plain
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |i| i + 1);
    String::from_utf8(plain[..end].to_vec()).map_err(|err| {
        ManifestError::FilenameDecrypt(format!("decrypted filename is not UTF-8: {err}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::Aes256;
    use base64::Engine;
    use cipher::generic_array::GenericArray;
    use cipher::{BlockEncryptMut, KeyInit, KeyIvInit};
    use prost::Message;
    use std::io::Write;

    const KEY: [u8; 32] = [3u8; 32];
    const WRONG_KEY: [u8; 32] = [9u8; 32];
    const GID: u64 = 4_740_032_384_826_825_263;

    /// Encrypt a filename the way Steam/crypto.py does: the IV is
    /// ECB-encrypted and prefixed, the name is CBC+PKCS7 encrypted
    /// under that IV, and the blob is base64'd (`decrypt_filename`).
    fn encrypt_filename(plain: &str, key: &[u8; 32]) -> String {
        let iv = [0xA5u8; 16];
        let key_arr =
            GenericArray::<u8, cipher::generic_array::typenum::U32>::clone_from_slice(key);
        let iv_arr = GenericArray::<u8, cipher::generic_array::typenum::U16>::clone_from_slice(&iv);
        let ciphertext = cbc::Encryptor::<Aes256>::new(&key_arr, &iv_arr)
            .encrypt_padded_vec_mut::<cipher::block_padding::Pkcs7>(plain.as_bytes());
        let mut enc_iv = iv_arr;
        Aes256::new(&key_arr).encrypt_block_mut(&mut enc_iv);
        let mut blob = enc_iv.to_vec();
        blob.extend_from_slice(&ciphertext);
        base64::engine::general_purpose::STANDARD.encode(blob)
    }

    fn fixture_parts(key: &[u8; 32], filenames_encrypted: bool) -> (Vec<u8>, Vec<u8>) {
        let filename = if filenames_encrypted {
            encrypt_filename("folder/hello.txt", key)
        } else {
            "folder/hello.txt".to_string()
        };
        let payload = ContentManifestPayload {
            mappings: vec![FileMapping {
                filename,
                size: 4096,
                flags: 0,
                sha_filename: vec![0x11; 20],
                sha_content: vec![0x22; 20],
                chunks: vec![ChunkData {
                    sha: vec![0x33; 20],
                    crc: 0xDEAD_BEEF,
                    offset: 0,
                    cb_original: 4096,
                    cb_compressed: 3000,
                }],
                linktarget: String::new(),
            }],
        };
        let metadata = ContentManifestMetadata {
            depot_id: 400,
            gid_manifest: GID,
            creation_time: 1_700_000_000,
            filenames_encrypted,
            cb_disk_original: 123_456,
            cb_disk_compressed: 654_321,
            unique_chunks: 1,
            crc_encrypted: 0x1122_3344,
            crc_clear: 0x5566_7788,
        };
        (payload.encode_to_vec(), metadata.encode_to_vec())
    }

    fn section(magic: u32, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&magic.to_le_bytes());
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    fn signature_bytes() -> Vec<u8> {
        // ContentManifestSignature: field 1 (bytes), a 32-byte signature.
        let mut out = vec![0x0A, 0x20];
        out.extend_from_slice(&[0x99; 32]);
        out
    }

    /// Sections in the order `crypto.py` reads them: payload,
    /// metadata, signature, then the bare end-of-manifest magic.
    fn assemble(payload_bytes: &[u8], metadata_bytes: &[u8]) -> Vec<u8> {
        let mut out = section(0x71F6_17D0, payload_bytes);
        out.extend(section(0x1F48_12BE, metadata_bytes));
        out.extend(section(0x1B81_B817, &signature_bytes()));
        out.extend_from_slice(&0x32C4_15AB_u32.to_le_bytes());
        out
    }

    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7F) as u8;
            value >>= 7;
            if value != 0 {
                out.push(byte | 0x80);
            } else {
                out.push(byte);
                return out;
            }
        }
    }

    fn build_manifest(key: &[u8; 32], filenames_encrypted: bool) -> Vec<u8> {
        let (payload, metadata) = fixture_parts(key, filenames_encrypted);
        assemble(&payload, &metadata)
    }

    fn zip_wrap(name: &str, data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file(name, options).unwrap();
            writer.write_all(data).unwrap();
            writer.finish().unwrap();
        }
        buf
    }

    #[test]
    fn manifest_magic_detects_payload_and_html() {
        assert!(has_manifest_magic(&[0xD0, 0x17, 0xF6, 0x71, 0x00])); // little-endian 0x71F617D0 + slack
        assert!(!has_manifest_magic(b"<html>404</html>"));
        assert!(!has_manifest_magic(&[]));
    }

    #[test]
    fn decrypt_minimal_manifest_fixture() {
        let info =
            decrypt_manifest(&build_manifest(&KEY, true), &KEY).expect("fixture manifest decrypts");
        assert_eq!(info.depot_id, "400");
        assert_eq!(info.manifest_gid, GID.to_string());
        assert_eq!(info.size_on_disk, 123_456);
    }

    #[test]
    fn inspect_manifest_returns_identity_without_key() {
        // Keyless gate (identity.py::inspect_manifest): an
        // encrypted-filenames fixture inspects fine with no key —
        // metadata is plaintext — and a wrong key is irrelevant.
        let info = inspect_manifest(&build_manifest(&KEY, true)).expect("keyless inspect");
        assert_eq!(info.depot_id, "400");
        assert_eq!(info.manifest_gid, GID.to_string());
        assert_eq!(info.size_on_disk, 123_456);
        // Zip-wrapped form inspects the same way.
        let zipped = zip_wrap(&format!("400_{GID}.manifest"), &build_manifest(&KEY, true));
        assert_eq!(inspect_manifest(&zipped).unwrap(), info);
    }

    #[test]
    fn inspect_manifest_rejects_zero_identity_and_bad_magic() {
        // Zero-valued metadata identity rejects (identity.py:
        // "Missing manifest identity") — never an Ok with "0"/"0".
        let (payload, _) = fixture_parts(&KEY, true);
        let zero_meta = ContentManifestMetadata {
            depot_id: 0,
            gid_manifest: 0,
            creation_time: 1_700_000_000,
            filenames_encrypted: false,
            cb_disk_original: 1,
            cb_disk_compressed: 1,
            unique_chunks: 0,
            crc_encrypted: 0,
            crc_clear: 0,
        };
        let err = inspect_manifest(&assemble(&payload, &zero_meta.encode_to_vec()))
            .expect_err("zero identity must reject");
        assert!(
            matches!(
                err,
                ManifestError::MissingIdentity {
                    depot_id: 0,
                    gid: 0
                }
            ),
            "expected MissingIdentity zero, got {err:?}"
        );
        // Bad section magic / truncated input are ManifestErrors too.
        assert!(matches!(
            inspect_manifest(b"<html>404</html>"),
            Err(ManifestError::Invalid(_)
                | ManifestError::BadMagic { .. }
                | ManifestError::TruncatedHeader
                | ManifestError::TruncatedSection { .. })
        ));
        let valid = build_manifest(&KEY, true);
        assert!(inspect_manifest(&valid[..valid.len() - 2]).is_err());
    }

    #[test]
    fn decrypt_wrong_key_errors() {
        let err = decrypt_manifest(&build_manifest(&KEY, true), &WRONG_KEY)
            .expect_err("wrong depot key must fail filename decryption");
        assert!(
            matches!(err, ManifestError::FilenameDecrypt(_)),
            "expected FilenameDecrypt, got {err:?}"
        );
    }

    #[test]
    fn decrypt_zip_wrapped_fixture() {
        let zipped = zip_wrap(&format!("400_{GID}.manifest"), &build_manifest(&KEY, true));
        let info = decrypt_manifest(&zipped, &KEY).expect("zip-wrapped manifest decrypts");
        assert_eq!(info.depot_id, "400");
        assert_eq!(info.manifest_gid, GID.to_string());
    }

    #[test]
    fn decrypt_plaintext_manifest_ignores_key() {
        // `filenames_encrypted == false` (native_downloader semantics):
        // names are plaintext, the key is never applied.
        let info = decrypt_manifest(&build_manifest(&KEY, false), &WRONG_KEY)
            .expect("plaintext manifest needs no decryption");
        assert_eq!(info.depot_id, "400");
    }

    #[test]
    fn decrypt_bad_section_magic_errors() {
        let (payload, metadata) = fixture_parts(&KEY, true);
        let mut bytes = section(0x71F6_17D0, &payload);
        bytes.extend(section(0xDEAD_BEEF, &metadata));
        bytes.extend(section(0x1B81_B817, &signature_bytes()));
        bytes.extend_from_slice(&0x32C4_15AB_u32.to_le_bytes());
        let err = decrypt_manifest(&bytes, &KEY).expect_err("bad metadata magic must fail");
        assert!(
            matches!(err, ManifestError::BadMagic { .. }),
            "expected BadMagic, got {err:?}"
        );
    }

    #[test]
    fn inspect_manifest_rejects_oversize_and_short_raw() {
        let short = inspect_manifest(b"<html>404</html>").expect_err("short input must reject");
        assert!(short.to_string().contains("size out of bounds"), "{short}");
        let oversize = vec![0u8; MAX_MANIFEST_BYTES + 1];
        let err = inspect_manifest(&oversize).expect_err("oversize raw must reject");
        assert!(err.to_string().contains("size out of bounds"), "{err}");
    }

    #[test]
    fn inspect_manifest_rejects_oversize_metadata_section() {
        let (_, mut metadata) = fixture_parts(&KEY, true);
        // Append valid unknown fields (field 10, varint 0) until the
        // section crosses Python's 64 KiB secondary-section cap while
        // staying a decodable protobuf for prost.
        while metadata.len() <= 65536 {
            metadata.extend_from_slice(&[0x50, 0x00]);
        }
        let raw = assemble(&[], &metadata);
        let err = inspect_manifest(&raw).expect_err("metadata section over 64 KiB must reject");
        assert!(err.to_string().contains("section"), "{err}");
    }

    #[test]
    fn inspect_manifest_rejects_duplicate_identity() {
        let mut metadata = Vec::new();
        for _ in 0..2 {
            metadata.push(0x08); // field 1, wire 0 (depot_id)
            metadata.extend(varint(400));
        }
        metadata.push(0x10); // field 2, wire 0 (gid_manifest)
        metadata.extend(varint(GID));
        let raw = assemble(&[], &metadata);
        let err = inspect_manifest(&raw).expect_err("duplicate depot identity must reject");
        assert!(
            err.to_string().contains("Duplicate manifest identity"),
            "{err}"
        );
    }

    #[test]
    fn inspect_manifest_rejects_invalid_wire_types() {
        // Metadata field 1 must be varint; a length-delimited value is
        // a wire-type violation Python rejects before prost.
        let raw = assemble(&[], &[0x0A, 0x00, 0x10, 0x01]);
        let err = inspect_manifest(&raw).expect_err("wrong metadata wire type must reject");
        assert!(
            err.to_string().contains("Invalid metadata wire type"),
            "{err}"
        );
        // Payload field 1 is a nested file message and must be wire 2.
        let raw = assemble(&[0x08, 0x00], &fixture_parts(&KEY, true).1);
        let err = inspect_manifest(&raw).expect_err("wrong payload wire type must reject");
        assert!(
            err.to_string()
                .contains("Invalid manifest message wire type"),
            "{err}"
        );
    }

    #[test]
    fn inspect_manifest_rejects_malformed_varint_and_field_cap() {
        let metadata = fixture_parts(&KEY, true).1;
        // Overlong tag varint (continuation followed by zero).
        let raw = assemble(&[0x80, 0x00], &metadata);
        let err = inspect_manifest(&raw).expect_err("overlong varint must reject");
        assert!(
            err.to_string().contains("Overlong manifest varint"),
            "{err}"
        );

        // One past the 4,000,000-field cap across all sections, using
        // unknown varint fields (2 bytes each) so prost would accept.
        let mut payload = Vec::with_capacity(4_000_001 * 2);
        for _ in 0..4_000_001 {
            payload.extend_from_slice(&[0x50, 0x00]);
        }
        let raw = assemble(&payload, &metadata);
        let err = inspect_manifest(&raw).expect_err("field cap must reject");
        assert!(err.to_string().contains("Manifest field limit"), "{err}");
    }

    #[test]
    fn decrypt_truncated_manifest_errors() {
        let manifest = build_manifest(&KEY, true);
        let truncated = &manifest[..manifest.len() - 2];
        assert!(decrypt_manifest(truncated, &KEY).is_err());
    }

    #[test]
    fn fixture_encryption_matches_python_crypto() {
        // Cross-checked against PyCryptodome in the Python venv:
        // ECB-encrypt IV [0xA5;16] prefix + CBC/PKCS7 under key
        // [3;32], base64'd (crypto.py's decrypt_filename scheme).
        assert_eq!(
            encrypt_filename("folder/hello.txt", &KEY),
            "Xf80ytXuYAv3sOODd7ZkVHmn2p6ErkFAXGk/SAHqi+Wa9eZa+TIABGKejrc+FdLq"
        );
    }
}
