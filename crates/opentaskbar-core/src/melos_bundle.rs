//! PE overlay reader and stream extractor for the bundled Melos runtime payload.
//!
//! Single-file releases append a compressed `OTMB` v1 payload and a 56-byte
//! `OTMELOS1` footer immediately after the Windows PE image of `OpenTaskBar.exe`.
//! On first launch, [`ensure_extracted_from_exe`] extracts and verifies every entry
//! into `%LOCALAPPDATA%\OpenTaskbar\melos-runtime\<id16>` and reuses that cache
//! on subsequent startups.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::Crc;
use flate2::read::DeflateDecoder;

pub const TRAILER_MAGIC: [u8; 8] = *b"OTMELOS1";
pub const TRAILER_SIZE: u64 = 56;
pub const PAYLOAD_MAGIC: [u8; 4] = *b"OTMB";
pub const PAYLOAD_VERSION: u32 = 1;
pub const COMPRESSION_STORED: u8 = 0;
pub const COMPRESSION_DEFLATE: u8 = 1;

const PAYLOAD_HEADER_SIZE: u64 = 12;
const READY_MARKER_FILE: &str = ".bundle-ready";
const MAX_ENTRIES: u32 = 10_000;
const MAX_PATH_LEN: usize = 512;
const MAX_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;
const IO_CHUNK_BYTES: usize = 64 * 1024;
const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

const REQUIRED_FILES: &[&str] = &[
    "AFMediaBar.exe",
    "D3DCompiler_47_cor3.dll",
    "PenImc_cor3.dll",
    "PresentationNative_cor3.dll",
    "vcruntime140_cor3.dll",
    "WebView2Loader.dll",
    "wpfgfx_cor3.dll",
];

/// Parsed 56-byte footer located at exact EOF when a Melos runtime payload is appended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BundleTrailer {
    pub payload_offset: u64,
    pub payload_len: u64,
    pub fingerprint: [u8; 32],
}

impl BundleTrailer {
    /// Returns the full 64-character lowercase hex representation of [`Self::fingerprint`].
    #[must_use]
    pub fn fingerprint_hex(&self) -> String {
        let mut hex = String::with_capacity(64);
        for &byte in &self.fingerprint {
            hex.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            hex.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        hex
    }

    /// Returns the first 16 hex characters used as the runtime cache directory name.
    #[must_use]
    pub fn short_id(&self) -> String {
        let mut id = String::with_capacity(16);
        for &byte in &self.fingerprint[..8] {
            id.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
            id.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
        }
        id
    }
}

/// Reads and validates the trailing `OTMELOS1` footer of `exe_path`, returning
/// `Ok(None)` for ordinary executables without an appended Melos bundle.
pub fn read_trailer(exe_path: &Path) -> io::Result<Option<BundleTrailer>> {
    let mut file = File::open(exe_path)?;
    let file_len = file.metadata()?.len();
    if file_len < TRAILER_SIZE {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(file_len - TRAILER_SIZE))?;
    let mut footer = [0u8; 56];
    file.read_exact(&mut footer)?;
    if footer[48..56] != TRAILER_MAGIC {
        return Ok(None);
    }
    let payload_offset = u64::from_le_bytes([
        footer[0], footer[1], footer[2], footer[3], footer[4], footer[5], footer[6], footer[7],
    ]);
    let payload_len = u64::from_le_bytes([
        footer[8], footer[9], footer[10], footer[11], footer[12], footer[13], footer[14],
        footer[15],
    ]);
    if payload_offset == 0 || payload_len < PAYLOAD_HEADER_SIZE {
        return Ok(None);
    }
    let exact_end = payload_offset
        .checked_add(payload_len)
        .and_then(|end| end.checked_add(TRAILER_SIZE));
    if exact_end != Some(file_len) {
        return Ok(None);
    }
    let mut fingerprint = [0u8; 32];
    fingerprint.copy_from_slice(&footer[16..48]);
    Ok(Some(BundleTrailer {
        payload_offset,
        payload_len,
        fingerprint,
    }))
}

fn is_windows_reserved_stem(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
    {
        return true;
    }
    let bytes = stem.as_bytes();
    if bytes.len() == 4 {
        let is_com_or_lpt = (bytes[0].eq_ignore_ascii_case(&b'C')
            && bytes[1].eq_ignore_ascii_case(&b'O')
            && bytes[2].eq_ignore_ascii_case(&b'M'))
            || (bytes[0].eq_ignore_ascii_case(&b'L')
                && bytes[1].eq_ignore_ascii_case(&b'P')
                && bytes[2].eq_ignore_ascii_case(&b'T'));
        if is_com_or_lpt && (b'1'..=b'9').contains(&bytes[3]) {
            return true;
        }
    }
    false
}

fn validate_relative_path(raw: &str) -> Result<PathBuf, String> {
    if raw.is_empty() || raw.len() > MAX_PATH_LEN {
        return Err(format!("invalid bundle entry path length: {}", raw.len()));
    }
    if raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.contains('\0')
    {
        return Err(format!("unsafe bundle entry path: {raw}"));
    }
    let mut path = PathBuf::new();
    for segment in raw.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.ends_with('.')
            || segment.ends_with(' ')
            || is_windows_reserved_stem(segment)
        {
            return Err(format!("unsafe bundle path segment in: {raw}"));
        }
        path.push(segment);
    }
    Ok(path)
}

fn is_runtime_dir_ready(dir: &Path, expected_hex: &str) -> bool {
    let Ok(marker) = fs::read_to_string(dir.join(READY_MARKER_FILE)) else {
        return false;
    };
    if marker.trim() != expected_hex {
        return false;
    }
    for rel in REQUIRED_FILES {
        let Ok(meta) = fs::metadata(dir.join(rel)) else {
            return false;
        };
        if !meta.is_file() || meta.len() == 0 {
            return false;
        }
    }
    dir.join("Assets").join("Focus").is_dir()
}

fn stream_entry<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
    uncompressed_len: u64,
    crc: &mut Crc,
) -> Result<u64, String> {
    let mut written: u64 = 0;
    loop {
        let n = reader
            .read(buf)
            .map_err(|err| format!("read bundle entry stream: {err}"))?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        written = written
            .checked_add(n as u64)
            .ok_or_else(|| "bundle entry size overflow".to_owned())?;
        if written > uncompressed_len {
            return Err(format!(
                "bundle entry expanded past declared length {uncompressed_len}"
            ));
        }
        crc.update(chunk);
        writer
            .write_all(chunk)
            .map_err(|err| format!("write extracted entry: {err}"))?;
    }
    Ok(written)
}

fn extract_payload(
    file: &mut File,
    trailer: &BundleTrailer,
    dest_dir: &Path,
) -> Result<(), String> {
    file.seek(SeekFrom::Start(trailer.payload_offset))
        .map_err(|err| format!("seek to bundle payload: {err}"))?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header)
        .map_err(|err| format!("read bundle header: {err}"))?;
    if header[0..4] != PAYLOAD_MAGIC {
        return Err("invalid Melos bundle magic".to_owned());
    }
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if version != PAYLOAD_VERSION {
        return Err(format!("unsupported Melos bundle version: {version}"));
    }
    let entry_count = u32::from_le_bytes([header[8], header[9], header[10], header[11]]);
    if entry_count == 0 || entry_count > MAX_ENTRIES {
        return Err(format!("invalid Melos bundle entry count: {entry_count}"));
    }

    let payload_end = trailer
        .payload_offset
        .checked_add(trailer.payload_len)
        .ok_or_else(|| "bundle payload end overflow".to_owned())?;
    let mut total_written: u64 = 0;
    let mut buf = vec![0u8; IO_CHUNK_BYTES];

    for _ in 0..entry_count {
        let mut path_len_bytes = [0u8; 2];
        file.read_exact(&mut path_len_bytes)
            .map_err(|err| format!("read bundle path length: {err}"))?;
        let path_len = usize::from(u16::from_le_bytes(path_len_bytes));
        if path_len == 0 || path_len > MAX_PATH_LEN {
            return Err(format!("invalid bundle entry path length: {path_len}"));
        }
        let mut path_bytes = vec![0u8; path_len];
        file.read_exact(&mut path_bytes)
            .map_err(|err| format!("read bundle path bytes: {err}"))?;
        let path_str = std::str::from_utf8(&path_bytes)
            .map_err(|err| format!("bundle entry path is not valid UTF-8: {err}"))?;
        let rel_path = validate_relative_path(path_str)?;

        let mut meta = [0u8; 24];
        file.read_exact(&mut meta)
            .map_err(|err| format!("read bundle entry metadata for '{path_str}': {err}"))?;
        let compression = meta[0];
        if meta[1..4] != [0, 0, 0] {
            return Err(format!("non-zero reserved bytes for '{path_str}'"));
        }
        let uncompressed_len = u64::from_le_bytes([
            meta[4], meta[5], meta[6], meta[7], meta[8], meta[9], meta[10], meta[11],
        ]);
        let compressed_len = u64::from_le_bytes([
            meta[12], meta[13], meta[14], meta[15], meta[16], meta[17], meta[18], meta[19],
        ]);
        let expected_crc = u32::from_le_bytes([meta[20], meta[21], meta[22], meta[23]]);

        if uncompressed_len > MAX_ENTRY_BYTES {
            return Err(format!(
                "bundle entry '{path_str}' exceeds max size ({uncompressed_len} bytes)"
            ));
        }
        total_written = total_written
            .checked_add(uncompressed_len)
            .ok_or_else(|| "bundle total extracted size overflow".to_owned())?;
        if total_written > MAX_TOTAL_BYTES {
            return Err("bundle total extracted size exceeds limit".to_owned());
        }

        let entry_data_start = file
            .stream_position()
            .map_err(|err| format!("read bundle offset for '{path_str}': {err}"))?;
        let entry_data_end = entry_data_start
            .checked_add(compressed_len)
            .ok_or_else(|| format!("bundle data end overflow for '{path_str}'"))?;
        if entry_data_end > payload_end {
            return Err(format!(
                "bundle entry '{path_str}' extends past payload end"
            ));
        }

        let dest_path = dest_dir.join(&rel_path);
        if let Some(parent) = dest_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("create directory for '{path_str}': {err}"))?;
        }
        let out_file = File::create(&dest_path)
            .map_err(|err| format!("create extracted file '{path_str}': {err}"))?;
        let mut writer = BufWriter::new(out_file);
        let mut crc = Crc::new();

        let written = match compression {
            COMPRESSION_STORED => {
                if compressed_len != uncompressed_len {
                    return Err(format!(
                        "stored entry '{path_str}' length mismatch: {compressed_len} != {uncompressed_len}"
                    ));
                }
                let mut reader = (&mut *file).take(compressed_len);
                stream_entry(
                    &mut reader,
                    &mut writer,
                    &mut buf,
                    uncompressed_len,
                    &mut crc,
                )?
            }
            COMPRESSION_DEFLATE => {
                let limited = BufReader::new((&mut *file).take(compressed_len));
                let mut decoder = DeflateDecoder::new(limited);
                stream_entry(
                    &mut decoder,
                    &mut writer,
                    &mut buf,
                    uncompressed_len,
                    &mut crc,
                )?
            }
            other => {
                return Err(format!(
                    "unsupported compression mode {other} for '{path_str}'"
                ));
            }
        };

        writer
            .flush()
            .map_err(|err| format!("flush extracted file '{path_str}': {err}"))?;
        if written != uncompressed_len {
            return Err(format!(
                "size mismatch for '{path_str}': wrote {written}, expected {uncompressed_len}"
            ));
        }
        let actual_crc = crc.sum();
        if actual_crc != expected_crc {
            return Err(format!(
                "CRC-32 mismatch for '{path_str}': got 0x{actual_crc:08x}, expected 0x{expected_crc:08x}"
            ));
        }

        // Reset cursor explicitly because `BufReader` may read ahead inside `take`.
        file.seek(SeekFrom::Start(entry_data_end))
            .map_err(|err| format!("seek past bundle entry '{path_str}': {err}"))?;
    }

    let final_pos = file
        .stream_position()
        .map_err(|err| format!("read final bundle offset: {err}"))?;
    if final_pos != payload_end {
        return Err(format!(
            "bundle payload trailing byte mismatch: ended at {final_pos}, expected {payload_end}"
        ));
    }
    Ok(())
}

fn remove_dir_best_effort(path: &Path) {
    if let Err(err) = fs::remove_dir_all(path)
        && err.kind() != io::ErrorKind::NotFound
    {
        crate::log::warn(format!(
            "Could not remove Melos runtime directory {}: {err}",
            path.display()
        ));
    }
}

fn prune_stale_runtimes(runtime_root: &Path, keep_id: &str) {
    let Ok(entries) = fs::read_dir(runtime_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == keep_id || name_str.starts_with(".staging-") {
            continue;
        }
        remove_dir_best_effort(&path);
    }
}

/// Ensures the Melos payload appended to `exe_path` is extracted and validated
/// under `runtime_root/<id16>`. Returns `Ok(None)` when `exe_path` has no bundle.
pub fn ensure_extracted_from_exe(
    exe_path: &Path,
    runtime_root: &Path,
) -> Result<Option<PathBuf>, String> {
    let Some(trailer) =
        read_trailer(exe_path).map_err(|err| format!("read Melos bundle trailer: {err}"))?
    else {
        return Ok(None);
    };

    let full_hex = trailer.fingerprint_hex();
    let short_id = trailer.short_id();
    let ready_dir = runtime_root.join(&short_id);
    if is_runtime_dir_ready(&ready_dir, &full_hex) {
        return Ok(Some(ready_dir.join("AFMediaBar.exe")));
    }

    fs::create_dir_all(runtime_root).map_err(|err| {
        format!(
            "create Melos runtime root {}: {err}",
            runtime_root.display()
        )
    })?;
    let staging_dir = runtime_root.join(format!(".staging-{short_id}-{}", std::process::id()));
    if staging_dir.exists() {
        remove_dir_best_effort(&staging_dir);
    }
    fs::create_dir(&staging_dir)
        .map_err(|err| format!("create staging dir {}: {err}", staging_dir.display()))?;

    let mut file = File::open(exe_path).map_err(|err| format!("open bundled executable: {err}"))?;
    if let Err(err) = extract_payload(&mut file, &trailer, &staging_dir) {
        remove_dir_best_effort(&staging_dir);
        return Err(err);
    }

    if let Err(err) = fs::write(staging_dir.join(READY_MARKER_FILE), &full_hex) {
        remove_dir_best_effort(&staging_dir);
        return Err(format!("write Melos bundle ready marker: {err}"));
    }
    if !is_runtime_dir_ready(&staging_dir, &full_hex) {
        remove_dir_best_effort(&staging_dir);
        return Err("extracted Melos runtime is missing required files".to_owned());
    }

    if ready_dir.exists() && !is_runtime_dir_ready(&ready_dir, &full_hex) {
        remove_dir_best_effort(&ready_dir);
    }
    match fs::rename(&staging_dir, &ready_dir) {
        Ok(()) => {
            prune_stale_runtimes(runtime_root, &short_id);
            Ok(Some(ready_dir.join("AFMediaBar.exe")))
        }
        Err(err) => {
            remove_dir_best_effort(&staging_dir);
            if is_runtime_dir_ready(&ready_dir, &full_hex) {
                Ok(Some(ready_dir.join("AFMediaBar.exe")))
            } else {
                Err(format!(
                    "finalize Melos runtime dir {}: {err}",
                    ready_dir.display()
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "opentaskbar-melos-bundle-{label}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = Crc::new();
        crc.update(data);
        crc.sum()
    }

    fn required_payload_entries() -> Vec<(&'static str, Vec<u8>, u8)> {
        vec![
            (
                "AFMediaBar.exe",
                b"MZ-fake-melos-exe".repeat(8),
                COMPRESSION_DEFLATE,
            ),
            (
                "D3DCompiler_47_cor3.dll",
                b"d3d".to_vec(),
                COMPRESSION_STORED,
            ),
            ("PenImc_cor3.dll", b"pen".to_vec(), COMPRESSION_STORED),
            (
                "PresentationNative_cor3.dll",
                b"pres".to_vec(),
                COMPRESSION_STORED,
            ),
            ("vcruntime140_cor3.dll", b"vcr".to_vec(), COMPRESSION_STORED),
            ("WebView2Loader.dll", b"wv2".to_vec(), COMPRESSION_STORED),
            ("wpfgfx_cor3.dll", b"wpf".to_vec(), COMPRESSION_STORED),
            (
                "Assets/Focus/stage-catalog.js",
                b"export const stages = [];".repeat(4),
                COMPRESSION_DEFLATE,
            ),
        ]
    }

    fn pack_test_exe(
        exe_path: &Path,
        entries: &[(&str, Vec<u8>, u8)],
        fingerprint: [u8; 32],
        corrupt_first_crc: bool,
    ) {
        let base = b"MZ-fake-opentaskbar-base-image";
        let mut payload = Vec::new();
        payload.extend_from_slice(&PAYLOAD_MAGIC);
        payload.extend_from_slice(&PAYLOAD_VERSION.to_le_bytes());
        payload.extend_from_slice(&(entries.len() as u32).to_le_bytes());

        for (idx, (path, raw, mode)) in entries.iter().enumerate() {
            let encoded = match *mode {
                COMPRESSION_STORED => raw.clone(),
                COMPRESSION_DEFLATE => {
                    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
                    encoder.write_all(raw).expect("deflate entry");
                    encoder.finish().expect("finish deflate")
                }
                other => panic!("unexpected mode {other}"),
            };
            let mut sum = crc32(raw);
            if corrupt_first_crc && idx == 0 {
                sum ^= 0x00ff_00ff;
            }
            payload.extend_from_slice(&(path.len() as u16).to_le_bytes());
            payload.extend_from_slice(path.as_bytes());
            payload.push(*mode);
            payload.extend_from_slice(&[0, 0, 0]);
            payload.extend_from_slice(&(raw.len() as u64).to_le_bytes());
            payload.extend_from_slice(&(encoded.len() as u64).to_le_bytes());
            payload.extend_from_slice(&sum.to_le_bytes());
            payload.extend_from_slice(&encoded);
        }

        let mut file_bytes = Vec::with_capacity(base.len() + payload.len() + TRAILER_SIZE as usize);
        file_bytes.extend_from_slice(base);
        file_bytes.extend_from_slice(&payload);
        file_bytes.extend_from_slice(&(base.len() as u64).to_le_bytes());
        file_bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        file_bytes.extend_from_slice(&fingerprint);
        file_bytes.extend_from_slice(&TRAILER_MAGIC);
        fs::write(exe_path, file_bytes).expect("write test exe");
    }

    #[test]
    fn no_trailer_returns_none() {
        let dir = TempDir::new("none");
        let exe = dir.0.join("plain.exe");
        fs::write(&exe, b"MZ-plain-binary-without-overlay").expect("write plain exe");
        assert_eq!(read_trailer(&exe).expect("read trailer"), None);
        assert_eq!(
            ensure_extracted_from_exe(&exe, &dir.0.join("runtime")).expect("ensure extracted"),
            None
        );
    }

    #[test]
    fn round_trip_extracts_stored_and_deflated_entries_reuses_cache_and_prunes_stale() {
        let dir = TempDir::new("roundtrip");
        let exe = dir.0.join("bundle.exe");
        let runtime_root = dir.0.join("runtime");
        let stale_dir = runtime_root.join("0000000000000000");
        fs::create_dir_all(&stale_dir).expect("create stale dir");
        fs::write(stale_dir.join("old.txt"), b"stale").expect("write stale file");

        let fp = [0xab; 32];
        let entries = required_payload_entries();
        pack_test_exe(&exe, &entries, fp, false);

        let extracted = ensure_extracted_from_exe(&exe, &runtime_root)
            .expect("extract bundle")
            .expect("bundled exe path");
        assert!(extracted.is_file());
        assert_eq!(
            fs::read(&extracted).expect("read AFMediaBar.exe"),
            entries[0].1
        );
        let ready_dir = extracted.parent().expect("parent dir");
        assert_eq!(
            fs::read(ready_dir.join("Assets/Focus/stage-catalog.js")).expect("read asset"),
            entries[7].1
        );
        assert!(!stale_dir.exists(), "stale runtime dir should be pruned");

        // Second call reuses the ready cache even if the exe is gone.
        let marker = ready_dir.join(READY_MARKER_FILE);
        let marker_mtime = fs::metadata(&marker)
            .expect("marker metadata")
            .modified()
            .expect("marker mtime");
        let second = ensure_extracted_from_exe(&exe, &runtime_root)
            .expect("reuse cache")
            .expect("cached exe path");
        assert_eq!(second, extracted);
        let marker_mtime_after = fs::metadata(&marker)
            .expect("marker metadata after")
            .modified()
            .expect("marker mtime after");
        assert_eq!(marker_mtime, marker_mtime_after);
    }

    #[test]
    fn corrupted_crc_fails_and_cleans_staging() {
        let dir = TempDir::new("crc");
        let exe = dir.0.join("bad.exe");
        let runtime_root = dir.0.join("runtime");
        pack_test_exe(&exe, &required_payload_entries(), [0xcd; 32], true);

        let err = ensure_extracted_from_exe(&exe, &runtime_root).expect_err("CRC must fail");
        assert!(err.contains("CRC-32 mismatch"), "unexpected error: {err}");
        let entries: Vec<_> = fs::read_dir(&runtime_root)
            .expect("read runtime root")
            .collect();
        assert!(entries.is_empty(), "staging directory must be cleaned up");
    }

    #[test]
    fn corrupt_ready_dir_missing_dll_triggers_reextraction() {
        let dir = TempDir::new("repair");
        let exe = dir.0.join("bundle.exe");
        let runtime_root = dir.0.join("runtime");
        pack_test_exe(&exe, &required_payload_entries(), [0xef; 32], false);

        let extracted = ensure_extracted_from_exe(&exe, &runtime_root)
            .expect("initial extract")
            .expect("exe path");
        let missing_dll = extracted.parent().expect("parent").join("wpfgfx_cor3.dll");
        fs::remove_file(&missing_dll).expect("remove dll");
        assert!(!missing_dll.exists());

        let repaired = ensure_extracted_from_exe(&exe, &runtime_root)
            .expect("re-extract")
            .expect("exe path");
        assert_eq!(repaired, extracted);
        assert!(missing_dll.is_file());
    }

    #[test]
    fn rejects_path_traversal_and_reserved_names() {
        for bad in [
            "",
            "/leading.txt",
            "trailing/",
            "../escape.dll",
            "Assets/../../evil.exe",
            "Assets\\backslash.dll",
            "C:/abs.dll",
            "CON",
            "dir/nul.txt",
            "COM1.log",
            "lpt9",
            "dir/trailing-dot.",
            "dir/trailing-space ",
            "dir/./file",
            "bad\0name",
        ] {
            assert!(
                validate_relative_path(bad).is_err(),
                "expected path '{bad}' to be rejected"
            );
        }
        assert!(validate_relative_path("Assets/Focus/stage-catalog.js").is_ok());
        assert!(validate_relative_path("Licenses/OFL-Inter.txt").is_ok());
        assert!(validate_relative_path("CONSOLE.dll").is_ok());
    }
}
