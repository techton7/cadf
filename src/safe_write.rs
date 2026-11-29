//! Crash-safe atomic file writer for `.cadf` snapshots (`std` feature).
//!
//! Durability guarantees:
//! - Writes to a sibling temporary file created with `create_new(true)` in the target's directory,
//!   preserving file permissions when the target already exists.
//! - Writes in 1 MiB chunks while polling a cooperative cancellation flag (`CancelToken` /
//!   `&AtomicBool`); cancelled saves unlink the temporary file and leave the target untouched.
//! - Flushes data and metadata via [`std::fs::File::sync_all`]. On macOS, Rust's standard library
//!   `File::sync_all()` issues `fcntl(fd, F_FULLFSYNC)` and automatically falls back to `fsync(fd)`
//!   when `F_FULLFSYNC` returns `ENOTSUP`/`ENOTTY`/`EINVAL` (such as on Apple SMB shares), keeping
//!   this crate strictly `#![forbid(unsafe_code)]`.
//! - Optionally creates a `<target>.bak` backup via hard-link with automatic copy fallback.
//! - Atomically renames the temporary file onto `target` using an exponential backoff retry
//!   schedule (`10ms..2s`) on transient `PermissionDenied` / sharing violations (e.g., Windows AV
//!   or cloud sync scanners).

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::error::{Error, Result};

/// Chunk size used for cooperative cancellation checks during disk writes (1 MiB).
pub const SAFE_WRITE_CHUNK_BYTES: usize = 1024 * 1024;

/// Backoff retry delays (in milliseconds) for transient rename `PermissionDenied` errors.
const RENAME_BACKOFF_MS: &[u64] = &[10, 20, 40, 80, 160, 320, 640, 1000, 2000];

/// Process-local monotonic counter to disambiguate concurrent sibling temporary filenames.
static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Cooperative cancellation flag passed into [`SafeWriteOptions`].
#[derive(Debug, Default)]
pub struct CancelToken {
    cancelled: AtomicBool,
}

impl CancelToken {
    /// Creates a new non-cancelled [`CancelToken`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
        }
    }

    /// Signals cooperative cancellation.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Returns `true` if cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Borrows the underlying [`AtomicBool`] for [`SafeWriteOptions`].
    #[must_use]
    pub const fn as_atomic(&self) -> &AtomicBool {
        &self.cancelled
    }
}

/// Deterministic crash-injection points for testing atomic save durability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashPoint {
    /// Abort immediately after the temporary file is written and synced, before `.bak` or rename.
    TempWritten,
    /// Abort immediately after the optional `.bak` backup is created, before atomic rename.
    BackupWritten,
}

/// Options governing [`safe_write`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SafeWriteOptions<'a> {
    /// Optional cooperative cancellation flag polled before each 1 MiB write chunk and retry.
    pub cancel: Option<&'a AtomicBool>,
    /// When `true` and `target` already exists, creates a `<target>.bak` backup (hard-link with
    /// copy fallback) before renaming the temporary file over `target`.
    pub create_backup: bool,
    /// Optional deterministic crash-injection hook for durability testing.
    pub crash_at: Option<CrashPoint>,
}

/// Atomically writes `data` to `target` using a sibling temporary file, 1 MiB chunked writes,
/// durability sync, optional `.bak` backup, and backoff rename retries.
pub fn safe_write(
    target: impl AsRef<Path>,
    data: &[u8],
    options: &SafeWriteOptions<'_>,
) -> Result<()> {
    safe_write_inner(target.as_ref(), data, options, None)
}

fn safe_write_inner(
    target: &Path,
    data: &[u8],
    options: &SafeWriteOptions<'_>,
    mut on_after_chunk: Option<&mut dyn FnMut(usize)>,
) -> Result<()> {
    if is_cancelled(options.cancel) {
        return Err(Error::Cancelled);
    }

    let parent = match target.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let existing_perms = match fs::metadata(target) {
        Ok(meta) => Some(meta.permissions()),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(Error::Io(err)),
    };

    let (temp_path, mut temp_file) = create_sibling_temp_file(parent, target)?;

    // Preserve target permissions on the sibling temporary file when target already exists.
    if let Some(perms) = existing_perms {
        if let Err(err) = temp_file.set_permissions(perms) {
            drop(temp_file);
            let _ = fs::remove_file(&temp_path);
            return Err(Error::Io(err));
        }
    }

    // Write in 1 MiB chunks, checking cooperative cancellation before every chunk.
    for (chunk_idx, chunk) in data.chunks(SAFE_WRITE_CHUNK_BYTES).enumerate() {
        if is_cancelled(options.cancel) {
            drop(temp_file);
            let _ = fs::remove_file(&temp_path);
            return Err(Error::Cancelled);
        }
        if let Err(err) = temp_file.write_all(chunk) {
            drop(temp_file);
            let _ = fs::remove_file(&temp_path);
            return Err(Error::Io(err));
        }
        if let Some(cb) = on_after_chunk.as_deref_mut() {
            cb(chunk_idx);
        }
    }

    if is_cancelled(options.cancel) {
        drop(temp_file);
        let _ = fs::remove_file(&temp_path);
        return Err(Error::Cancelled);
    }

    // Flush and sync to persistent storage (on macOS std::fs::File::sync_all calls F_FULLFSYNC
    // with automatic fallback to fsync on SMB/ENOTSUP).
    if let Err(err) = sync_file_durable(&temp_file) {
        drop(temp_file);
        let _ = fs::remove_file(&temp_path);
        return Err(Error::Io(err));
    }
    drop(temp_file);

    if options.crash_at == Some(CrashPoint::TempWritten) {
        return Err(Error::Io(std::io::Error::other(
            "simulated crash at CrashPoint::TempWritten",
        )));
    }

    // Optional `.bak` hard-link (with copy fallback) when target exists.
    if options.create_backup && target.exists() {
        let bak_path = backup_path_for(target);
        if let Err(err) = create_backup_file(target, &bak_path) {
            let _ = fs::remove_file(&temp_path);
            return Err(Error::Io(err));
        }
    }

    if options.crash_at == Some(CrashPoint::BackupWritten) {
        return Err(Error::Io(std::io::Error::other(
            "simulated crash at CrashPoint::BackupWritten",
        )));
    }

    if is_cancelled(options.cancel) {
        let _ = fs::remove_file(&temp_path);
        return Err(Error::Cancelled);
    }

    if let Err(err) = rename_with_backoff(&temp_path, target, options.cancel) {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }

    // Best-effort parent directory sync on Unix to persist the updated directory entry.
    #[cfg(unix)]
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }

    Ok(())
}

/// Computes the `<target>.bak` backup path for `target`.
#[must_use]
pub fn backup_path_for(target: &Path) -> PathBuf {
    let mut os = OsString::from(target.as_os_str());
    os.push(".bak");
    PathBuf::from(os)
}

#[inline]
fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Acquire))
}

fn create_sibling_temp_file(parent: &Path, target: &Path) -> Result<(PathBuf, File)> {
    let file_stem = target
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("snapshot"));
    let pid = std::process::id();

    for _ in 0..64 {
        let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut name = OsString::from(".");
        name.push(file_stem);
        name.push(format!(".{pid}.{seq}.cadf.tmp"));
        let candidate = parent.join(name);

        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(Error::Io(err)),
        }
    }

    Err(Error::Io(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "failed to allocate unique sibling temporary file",
    )))
}

pub(crate) fn sync_file_durable(file: &File) -> std::io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::Unsupported => file.sync_data(),
        Err(err) => Err(err),
    }
}

fn create_backup_file(target: &Path, bak_path: &Path) -> std::io::Result<()> {
    match fs::remove_file(bak_path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    if fs::hard_link(target, bak_path).is_ok() {
        return Ok(());
    }

    fs::copy(target, bak_path)?;
    Ok(())
}

fn rename_with_backoff(temp_path: &Path, target: &Path, cancel: Option<&AtomicBool>) -> Result<()> {
    let mut attempt = 0usize;
    loop {
        match fs::rename(temp_path, target) {
            Ok(()) => return Ok(()),
            Err(err) if is_retryable_rename_error(&err) => {
                if let Some(&delay_ms) = RENAME_BACKOFF_MS.get(attempt) {
                    if is_cancelled(cancel) {
                        return Err(Error::Cancelled);
                    }
                    thread::sleep(Duration::from_millis(delay_ms));
                    attempt += 1;
                } else {
                    return Err(Error::Io(err));
                }
            }
            Err(err) => return Err(Error::Io(err)),
        }
    }
}

fn is_retryable_rename_error(err: &std::io::Error) -> bool {
    if err.kind() == ErrorKind::PermissionDenied {
        return true;
    }
    // Windows ERROR_SHARING_VIOLATION (32) and ERROR_LOCK_VIOLATION (33)
    #[cfg(windows)]
    if matches!(err.raw_os_error(), Some(32 | 33)) {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    use crate::container::{ChunkFlags, ChunkKind, CodecId, ContainerReader, FileSource};
    use crate::limits::Limits;
    use crate::writer::{ChunkInput, SnapshotWriter};

    static TEST_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_test_dir(label: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "cadf_safe_write_{label}_{}_{}",
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&dir).expect("create test temp dir");
        dir
    }

    fn build_snapshot_bytes(payload: &[u8]) -> Vec<u8> {
        let mut writer = SnapshotWriter::new();
        writer.add_chunk(ChunkInput::New {
            chunk_id: 1,
            kind: ChunkKind::Metadata,
            flags: ChunkFlags::NONE,
            codec_id: CodecId::Raw,
            split_width: 1,
            data: payload,
            dependencies: vec![],
        });
        writer.write_to_vec().expect("build snapshot").0
    }

    #[test]
    fn crash_at_temp_written_and_backup_written_preserves_prior_file() {
        let dir = make_test_dir("crash_points");
        let target = dir.join("drawing.cadf");

        let v1 = build_snapshot_bytes(b"version-1-intact");
        let v2 = build_snapshot_bytes(b"version-2-uncommitted");

        safe_write(&target, &v1, &SafeWriteOptions::default()).expect("write v1");

        // Crash at TempWritten: prior v1 file MUST remain intact and readable.
        let err_temp = safe_write(
            &target,
            &v2,
            &SafeWriteOptions {
                cancel: None,
                create_backup: true,
                crash_at: Some(CrashPoint::TempWritten),
            },
        )
        .expect_err("TempWritten crash must fail");
        assert!(matches!(err_temp, Error::Io(_)));

        let mut reader = ContainerReader::open(
            FileSource::open(&target).expect("open v1 after TempWritten crash"),
            Limits::default(),
            &[],
        )
        .expect("v1 container valid");
        assert_eq!(
            reader.read_decoded_chunk(1).expect("read v1 chunk"),
            b"version-1-intact"
        );

        // Crash at BackupWritten: prior v1 file AND .bak MUST remain intact and readable.
        let err_bak = safe_write(
            &target,
            &v2,
            &SafeWriteOptions {
                cancel: None,
                create_backup: true,
                crash_at: Some(CrashPoint::BackupWritten),
            },
        )
        .expect_err("BackupWritten crash must fail");
        assert!(matches!(err_bak, Error::Io(_)));

        let mut reader_target = ContainerReader::open(
            FileSource::open(&target).expect("open v1 after BackupWritten crash"),
            Limits::default(),
            &[],
        )
        .expect("v1 target still valid");
        assert_eq!(
            reader_target.read_decoded_chunk(1).expect("read v1"),
            b"version-1-intact"
        );

        let bak_path = backup_path_for(&target);
        let mut reader_bak = ContainerReader::open(
            FileSource::open(&bak_path).expect("open .bak after BackupWritten crash"),
            Limits::default(),
            &[],
        )
        .expect(".bak container valid");
        assert_eq!(
            reader_bak.read_decoded_chunk(1).expect("read .bak"),
            b"version-1-intact"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cooperative_cancellation_removes_temp_file_and_leaves_target_untouched() {
        let dir = make_test_dir("cancel");
        let target = dir.join("cancel.cadf");

        let v1 = build_snapshot_bytes(b"original-content");
        safe_write(&target, &v1, &SafeWriteOptions::default()).expect("write v1");

        let token = CancelToken::new();
        token.cancel();

        let v2 = vec![0x55u8; SAFE_WRITE_CHUNK_BYTES * 2];
        let err = safe_write(
            &target,
            &v2,
            &SafeWriteOptions {
                cancel: Some(token.as_atomic()),
                create_backup: false,
                crash_at: None,
            },
        )
        .expect_err("cancelled write must return Error::Cancelled");
        assert!(matches!(err, Error::Cancelled));

        // Verify target still holds v1 and no leftover `.cadf.tmp` files exist in dir.
        let on_disk = fs::read(&target).expect("read target");
        assert_eq!(on_disk, v1);

        let tmp_count = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".cadf.tmp"))
            .count();
        assert_eq!(tmp_count, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_write_overwrites_atomically_and_creates_backup() {
        let dir = make_test_dir("atomic_overwrite");
        let target = dir.join("doc.cadf");

        let v1 = build_snapshot_bytes(b"first-save");
        let v2 = build_snapshot_bytes(b"second-save");

        safe_write(&target, &v1, &SafeWriteOptions::default()).expect("write v1");
        safe_write(
            &target,
            &v2,
            &SafeWriteOptions {
                cancel: None,
                create_backup: true,
                crash_at: None,
            },
        )
        .expect("write v2 with backup");

        let mut reader_v2 = ContainerReader::open(
            FileSource::open(&target).expect("open v2"),
            Limits::default(),
            &[],
        )
        .expect("open v2 container");
        assert_eq!(
            reader_v2.read_decoded_chunk(1).expect("read v2"),
            b"second-save"
        );

        let mut reader_bak = ContainerReader::open(
            FileSource::open(backup_path_for(&target)).expect("open .bak"),
            Limits::default(),
            &[],
        )
        .expect("open .bak container");
        assert_eq!(
            reader_bak.read_decoded_chunk(1).expect("read .bak"),
            b"first-save"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mid_write_cancellation_after_first_chunk_cleans_temp_and_preserves_target() {
        let dir = make_test_dir("mid_write_cancel");
        let target = dir.join("large.cadf");

        let v1 = build_snapshot_bytes(b"intact-before-mid-cancel");
        safe_write(&target, &v1, &SafeWriteOptions::default()).expect("write v1");

        let token = CancelToken::new();
        let mut chunks_written = 0usize;
        let v2 = vec![0x77u8; SAFE_WRITE_CHUNK_BYTES * 2 + 4096];

        let mut on_chunk = |idx: usize| {
            chunks_written += 1;
            if idx == 0 {
                token.cancel();
            }
        };

        let err = safe_write_inner(
            &target,
            &v2,
            &SafeWriteOptions {
                cancel: Some(token.as_atomic()),
                create_backup: false,
                crash_at: None,
            },
            Some(&mut on_chunk),
        )
        .expect_err("mid-write cancellation must return Error::Cancelled");

        assert!(matches!(err, Error::Cancelled));
        assert_eq!(chunks_written, 1, "should stop immediately after chunk 0");
        assert_eq!(fs::read(&target).expect("read target"), v1);

        let tmp_count = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(std::result::Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".cadf.tmp"))
            .count();
        assert_eq!(tmp_count, 0, "sibling temp file must be unlinked");

        let _ = fs::remove_dir_all(&dir);
    }
}
