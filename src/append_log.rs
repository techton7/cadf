//! Two-phase in-place append-log writer and automatic compaction for `.cadf` containers (`std`).
//!
//! Designed for large local CAD files (64 MiB+ by default) where rewriting the entire container on
//! every incremental edit is unnecessary:
//! - **Phase 1**: Seeks to EOF, appends only dirty/new chunks (untouched chunks retain their exact
//!   on-disk `ChunkEntry` with zero bytes read, copied, or re-compressed), appends the new 8-byte
//!   aligned Tail TOC and 48-byte [`CommitFooter`], and flushes durably via `sync_file_durable`.
//! - **Phase 2**: Writes the new 4 KiB [`SuperblockSlot`] (`SuperblockFlags::APPEND_LOG`,
//!   `generation + 1`, `prev_toc_offset = active.toc_offset`) into the **inactive** 4 KiB slot
//!   (`0x1000` if Slot A is active, `0x0000` if Slot B is active) and flushes durably.
//! - **Auto-Compaction**: Automatically runs full verbatim-chunk [`SnapshotWriter`] + [`safe_write`]
//!   (`COMPACT_CANONICAL`) when `clean_save == true`, when the file is smaller than
//!   `min_append_file_bytes`, or when projected dead bytes exceed `max_dead_ratio_percent` (default
//!   `25%`) of the payload.
//! - **Sharing Violation Fallback**: Transparently falls back to verbatim-chunk atomic [`safe_write`]
//!   on `PermissionDenied` or Windows `ERROR_SHARING_VIOLATION` (`32`) / `ERROR_LOCK_VIOLATION` (`33`).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::codec::encode_chunk_payload;
use crate::container::{
    ChunkEntry, CodecId, CommitFooter, ContainerReader, FileSource, SliceSource, SuperblockFlags,
    SuperblockSlot, Toc, COMMIT_FOOTER_LEN, SUPERBLOCK_SLOT_LEN, SUPERBLOCK_TOTAL_LEN,
};
use crate::document::{
    compute_dead_bytes, BuiltChunk, BuiltDocumentChunks, ChunkProvenance, Document,
};
use crate::error::{Error, Result};
use crate::extensions::ReconcileOptions;
use crate::hash::xxh3_64;
use crate::limits::{checked_add_u64, try_vec_with_capacity, Limits};
use crate::safe_write::{safe_write, sync_file_durable, SafeWriteOptions};
use crate::spatial::PartitionConfig;
use crate::writer::{ChunkInput, SnapshotWriteOptions, SnapshotWriter};

/// Default maximum dead-byte percentage of container payload before triggering auto-compaction.
pub const DEFAULT_MAX_DEAD_RATIO_PERCENT: u8 = 25;

/// Default minimum existing file size in bytes required for in-place append mode (64 MiB).
pub const DEFAULT_MIN_APPEND_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Deterministic crash-injection points for testing two-phase append-log durability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendCrashPoint {
    /// Abort mid-way through appending dirty chunk payload bytes (truncated/torn chunk write).
    TornChunkAppend,
    /// Abort mid-way through appending the new Tail TOC and commit footer (truncated/torn TOC).
    TornTocAppend,
    /// Abort after Phase 1 (dirty chunks, TOC, and [`CommitFooter`] synced) before flipping the
    /// inactive 4 KiB superblock slot.
    AfterAppendBeforeSlotFlip,
    /// Abort during Phase 2 after writing a corrupted/torn 4 KiB inactive superblock slot.
    DuringSlotFlipTornSlot,
}

/// Commit strategy executed by [`AppendLogWriter`] / [`Document::save_append_or_compact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendCommitMode {
    /// Two-phase in-place append (dirty chunks + new TOC + [`CommitFooter`], then alternating slot flip).
    AppendedInPlace,
    /// Full canonical compact snapshot via atomic sibling temp-file rename (`COMPACT_CANONICAL`).
    CompactedAtomic,
    /// Transparent fallback to atomic canonical snapshot after an in-place sharing/lock violation.
    FallbackSharingViolation,
}

/// Configuration options for [`AppendLogWriter`] and [`Document::save_append_or_compact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendWriteOptions {
    /// Maximum dead-byte percentage of container payload before triggering auto-compaction (default: `25`).
    pub max_dead_ratio_percent: u8,
    /// Minimum existing file size in bytes required for in-place append mode (default: `64 MiB`).
    ///
    /// Files smaller than this threshold are saved via atomic canonical compaction instead.
    /// Set to `0` to allow in-place appends on arbitrarily small files.
    pub min_append_file_bytes: u64,
    /// When `true`, forces full canonical compaction (`COMPACT_CANONICAL`) regardless of dead ratio or size.
    pub clean_save: bool,
    /// DoS safety limits applied when opening the existing target container.
    pub limits: Limits,
    /// Snapshot writer options (such as `max_disposable_bytes`) used on compaction and initial writes.
    pub snapshot_options: SnapshotWriteOptions,
    /// When `true`, creates a `<target>.bak` backup on atomic compaction or fallback writes.
    pub create_backup: bool,
    /// Deterministic test hook simulating Windows `ERROR_SHARING_VIOLATION` on in-place open.
    pub simulate_sharing_violation: bool,
    /// Optional deterministic crash-injection point for append-log durability tests.
    pub crash_point: Option<AppendCrashPoint>,
}

impl Default for AppendWriteOptions {
    fn default() -> Self {
        Self {
            max_dead_ratio_percent: DEFAULT_MAX_DEAD_RATIO_PERCENT,
            min_append_file_bytes: DEFAULT_MIN_APPEND_FILE_BYTES,
            clean_save: false,
            limits: Limits::default(),
            snapshot_options: SnapshotWriteOptions::default(),
            create_backup: false,
            simulate_sharing_violation: false,
            crash_point: None,
        }
    }
}

/// Telemetry counters produced by [`AppendLogWriter`] and [`Document::save_append_or_compact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppendWriteStats {
    /// Commit mode executed for this save.
    pub mode: AppendCommitMode,
    /// Active superblock generation after the save completed.
    pub generation: u64,
    /// `true` if Slot B (`0x1000..0x2000`) is the newly active superblock slot; `false` for Slot A.
    pub active_slot_is_b: bool,
    /// Number of dirty/new chunks appended in-place.
    pub chunks_appended: usize,
    /// Number of untouched chunks reused in-place on disk with zero bytes read, encoded, or copied.
    pub chunks_reused_on_disk: usize,
    /// Number of untouched chunks copied verbatim during atomic compaction or sharing-violation fallback.
    pub chunks_reused_verbatim: usize,
    /// Number of chunks encoded/compressed during this save.
    pub chunks_encoded: usize,
    /// Dead (unreferenced) bytes remaining in the container after the commit.
    pub dead_bytes: u64,
    /// Total file byte length after the commit.
    pub file_len: u64,
}

/// Two-phase in-place append-log writer with automatic dead-byte compaction and
/// transparent sharing-violation fallback.
#[derive(Debug, Clone, Copy, Default)]
pub struct AppendLogWriter {
    options: AppendWriteOptions,
}

impl AppendLogWriter {
    /// Creates a new [`AppendLogWriter`] with explicit [`AppendWriteOptions`].
    #[must_use]
    pub const fn new(options: AppendWriteOptions) -> Self {
        Self { options }
    }

    /// Returns the active [`AppendWriteOptions`].
    #[must_use]
    pub const fn options(&self) -> &AppendWriteOptions {
        &self.options
    }

    /// Saves `doc` to `path` using default [`PartitionConfig`] and [`ReconcileOptions`],
    /// choosing between two-phase in-place append, automatic verbatim compaction, or
    /// transparent sharing-violation fallback.
    ///
    /// On success, updates `doc.source_provenance` to reflect the newly committed container.
    pub fn save_document(
        &self,
        doc: &mut Document,
        path: impl AsRef<Path>,
        codec: CodecId,
    ) -> Result<AppendWriteStats> {
        self.save_document_with_config(
            doc,
            path,
            codec,
            &PartitionConfig::default(),
            ReconcileOptions::default(),
        )
    }

    /// Saves `doc` to `path` with explicit spatial partitioning and extension reconciliation
    /// configuration.
    ///
    /// On success, updates `doc.source_provenance` to reflect the newly committed container.
    pub fn save_document_with_config(
        &self,
        doc: &mut Document,
        path: impl AsRef<Path>,
        codec: CodecId,
        partition_config: &PartitionConfig,
        reconcile_options: ReconcileOptions,
    ) -> Result<AppendWriteStats> {
        save_document_impl(
            doc,
            path.as_ref(),
            codec,
            &self.options,
            partition_config,
            reconcile_options,
        )
    }
}

pub(crate) fn save_document_impl(
    doc: &mut Document,
    target: &Path,
    codec: CodecId,
    options: &AppendWriteOptions,
    partition_config: &PartitionConfig,
    reconcile_options: ReconcileOptions,
) -> Result<AppendWriteStats> {
    let built = doc.build_canonical_chunks(partition_config, reconcile_options)?;
    let chunk_hashes = compute_chunk_hashes(&built.chunks)?;

    let mut ext_names: BTreeSet<String> = BTreeSet::new();
    for ext in &built.extensions_used {
        ext_names.insert(ext.name.clone());
    }
    for ext in &doc.extensions.extensions_used {
        ext_names.insert(ext.name.clone());
    }
    let supported_ext_owned: Vec<String> = ext_names.into_iter().collect();
    let supported_extensions: Vec<&str> = supported_ext_owned.iter().map(String::as_str).collect();

    // Check whether the target file already exists.
    match fs::metadata(target) {
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return write_initial_compact(doc, target, codec, options, &built, &chunk_hashes);
        }
        Err(err) => return Err(Error::Io(err)),
        Ok(_) => {}
    }

    if options.simulate_sharing_violation {
        return compact_existing_file(
            doc,
            target,
            codec,
            options,
            &built,
            &chunk_hashes,
            &supported_extensions,
            AppendCommitMode::FallbackSharingViolation,
        );
    }

    let mut file = match OpenOptions::new().read(true).write(true).open(target) {
        Ok(f) => f,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return write_initial_compact(doc, target, codec, options, &built, &chunk_hashes);
        }
        Err(err) if is_sharing_violation(&err) => {
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        Err(err) => return Err(Error::Io(err)),
    };

    let file_len = match file.metadata() {
        Ok(m) => m.len(),
        Err(err) if is_sharing_violation(&err) => {
            drop(file);
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        Err(err) => return Err(Error::Io(err)),
    };

    // Fast compaction gate before encoding chunks: explicit clean_save or below size threshold.
    if options.clean_save || file_len < options.min_append_file_bytes {
        drop(file);
        return compact_existing_file(
            doc,
            target,
            codec,
            options,
            &built,
            &chunk_hashes,
            &supported_extensions,
            AppendCommitMode::CompactedAtomic,
        );
    }

    if file_len < SUPERBLOCK_TOTAL_LEN as u64 {
        return Err(Error::UnexpectedEof {
            expected: SUPERBLOCK_TOTAL_LEN as u64,
            actual: file_len,
        });
    }

    let mut header_buf = [0u8; SUPERBLOCK_TOTAL_LEN];
    if let Err(err) = file
        .seek(SeekFrom::Start(0))
        .and_then(|_| file.read_exact(&mut header_buf))
    {
        if is_sharing_violation(&err) {
            drop(file);
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        return Err(Error::Io(err));
    }

    let (active_sb, active_is_b) = select_active_slot_with_side(&header_buf)?;
    let cloned_for_reader = match file.try_clone() {
        Ok(cloned) => cloned,
        Err(err) if is_sharing_violation(&err) => {
            drop(file);
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        Err(err) => return Err(Error::Io(err)),
    };
    let prev_reader = match ContainerReader::open(
        FileSource::from_file(cloned_for_reader),
        options.limits,
        &supported_extensions,
    ) {
        Ok(reader) => reader,
        Err(Error::Io(err)) if is_sharing_violation(&err) => {
            drop(file);
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        Err(err) => return Err(err),
    };

    // Sort built chunks canonically by chunk_id ascending.
    let mut order = try_vec_with_capacity::<usize>(built.chunks.len())?;
    for idx in 0..built.chunks.len() {
        order.push(idx);
    }
    order.sort_unstable_by_key(|&idx| built.chunks.get(idx).map_or(u64::MAX, |c| c.chunk_id));

    struct DirtyEncodedChunk {
        compressed: Vec<u8>,
        offset: u64,
    }

    let mut toc_chunks = try_vec_with_capacity::<ChunkEntry>(order.len())?;
    let mut dirty_chunks = Vec::<DirtyEncodedChunk>::new();
    let mut chunks_reused_on_disk = 0usize;
    let mut disposable_bytes_used = 0u64;
    let mut append_cursor = file_len;

    for idx in order {
        let chunk = built
            .chunks
            .get(idx)
            .ok_or(Error::InvalidData("chunk index out of bounds"))?;
        let chunk_hash = *chunk_hashes
            .get(&chunk.chunk_id)
            .ok_or(Error::InvalidData("missing chunk hash"))?;

        let can_reuse = can_reuse_chunk(chunk, chunk_hash, codec, &prev_reader, doc);
        if can_reuse {
            if let Some(prev_entry) = prev_reader.chunk_entry(chunk.chunk_id) {
                if prev_entry.flags.is_disposable() {
                    if let Some(max_disp) = options.snapshot_options.max_disposable_bytes {
                        if disposable_bytes_used.saturating_add(prev_entry.compressed_len)
                            > max_disp
                        {
                            continue;
                        }
                        disposable_bytes_used =
                            disposable_bytes_used.saturating_add(prev_entry.compressed_len);
                    }
                }
                toc_chunks.push(prev_entry.clone());
                chunks_reused_on_disk += 1;
                continue;
            }
        }

        let compressed = encode_chunk_payload(codec, &chunk.data, 1)?;
        let compressed_len = compressed.len() as u64;

        if chunk.flags.is_disposable() {
            if let Some(max_disp) = options.snapshot_options.max_disposable_bytes {
                if disposable_bytes_used.saturating_add(compressed_len) > max_disp {
                    continue;
                }
                disposable_bytes_used = disposable_bytes_used.saturating_add(compressed_len);
            }
        }

        let checksum = xxh3_64(&compressed);
        append_cursor = align_up_8(append_cursor)?;
        let offset = append_cursor;
        append_cursor = checked_add_u64(append_cursor, compressed_len)?;

        toc_chunks.push(ChunkEntry {
            chunk_id: chunk.chunk_id,
            kind: chunk.kind,
            flags: chunk.flags,
            codec_id: codec,
            offset,
            compressed_len,
            uncompressed_len: chunk.data.len() as u64,
            checksum,
            dependencies: chunk.dependencies.clone(),
        });

        dirty_chunks.push(DirtyEncodedChunk { compressed, offset });
    }

    // Drop prev_reader before checking compaction or mutating the file.
    drop(prev_reader);

    toc_chunks.sort_unstable_by_key(|c| c.chunk_id);
    let mut extensions_used = built.extensions_used.clone();
    extensions_used.sort_by_key(|e| e.id);
    let mut extensions_required = built.extensions_required.clone();
    extensions_required.sort_unstable();

    let new_toc = Toc {
        extensions_used,
        extensions_required,
        chunks: toc_chunks,
    };
    let toc_bytes = new_toc.encode()?;
    let toc_offset = align_up_8(append_cursor)?;
    let toc_len = toc_bytes.len() as u64;
    let toc_checksum = xxh3_64(&toc_bytes);
    let footer_offset = checked_add_u64(toc_offset, toc_len)?;
    let projected_file_len = checked_add_u64(footer_offset, COMMIT_FOOTER_LEN as u64)?;

    let projected_dead_bytes = compute_dead_bytes(
        projected_file_len,
        &new_toc.chunks,
        toc_offset,
        toc_len,
        true,
    )?;
    let payload_len = projected_file_len.saturating_sub(SUPERBLOCK_TOTAL_LEN as u64);

    // Dead-byte ratio auto-compaction gate.
    if payload_len > 0
        && projected_dead_bytes.saturating_mul(100)
            > payload_len.saturating_mul(u64::from(options.max_dead_ratio_percent))
    {
        drop(file);
        return compact_existing_file(
            doc,
            target,
            codec,
            options,
            &built,
            &chunk_hashes,
            &supported_extensions,
            AppendCommitMode::CompactedAtomic,
        );
    }

    let next_generation = active_sb
        .generation
        .checked_add(1)
        .ok_or(Error::CorruptSuperblock("superblock generation overflow"))?;
    let footer = CommitFooter::new(next_generation, active_sb.toc_offset, toc_offset, toc_len);
    let footer_bytes = footer.to_bytes();

    // =========================================================================
    // Phase 1: Seek to EOF, append dirty chunks + aligned TOC + CommitFooter, sync
    // =========================================================================
    let phase1_res: std::io::Result<()> = (|| {
        file.seek(SeekFrom::Start(file_len))?;
        let mut write_pos = file_len;

        if options.crash_point == Some(AppendCrashPoint::TornChunkAppend) {
            if let Some(first) = dirty_chunks.first() {
                let pad_len = first.offset.saturating_sub(write_pos) as usize;
                if pad_len > 0 {
                    file.write_all(&[0u8; 8][..pad_len])?;
                }
                let partial_len = (first.compressed.len() / 2)
                    .max(1)
                    .min(first.compressed.len());
                if partial_len > 0 {
                    file.write_all(&first.compressed[..partial_len])?;
                } else {
                    file.write_all(b"TORN")?;
                }
            } else {
                file.write_all(b"TORN_CHUNK")?;
            }
            file.flush()?;
            return Err(std::io::Error::other(
                "simulated crash at AppendCrashPoint::TornChunkAppend",
            ));
        }

        for dirty in &dirty_chunks {
            let pad_len = dirty.offset.saturating_sub(write_pos) as usize;
            if pad_len > 0 {
                file.write_all(&[0u8; 8][..pad_len])?;
                write_pos = dirty.offset;
            }
            file.write_all(&dirty.compressed)?;
            write_pos = write_pos.saturating_add(dirty.compressed.len() as u64);
        }

        let toc_pad_len = toc_offset.saturating_sub(write_pos) as usize;
        if toc_pad_len > 0 {
            file.write_all(&[0u8; 8][..toc_pad_len])?;
        }

        if options.crash_point == Some(AppendCrashPoint::TornTocAppend) {
            let partial_len = (toc_bytes.len() / 2).max(1).min(toc_bytes.len());
            file.write_all(&toc_bytes[..partial_len])?;
            file.flush()?;
            return Err(std::io::Error::other(
                "simulated crash at AppendCrashPoint::TornTocAppend",
            ));
        }

        file.write_all(&toc_bytes)?;
        file.write_all(&footer_bytes)?;
        sync_file_durable(&file)?;
        Ok(())
    })();

    if let Err(err) = phase1_res {
        if is_sharing_violation(&err) {
            let _ = file.set_len(file_len);
            drop(file);
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        return Err(Error::Io(err));
    }

    if options.crash_point == Some(AppendCrashPoint::AfterAppendBeforeSlotFlip) {
        return Err(Error::Io(std::io::Error::other(
            "simulated crash at AppendCrashPoint::AfterAppendBeforeSlotFlip",
        )));
    }

    // =========================================================================
    // Phase 2: Write new 4 KiB SuperblockSlot into the INACTIVE slot, sync
    // =========================================================================
    let new_active_is_b = !active_is_b;
    let inactive_slot_offset = if new_active_is_b {
        SUPERBLOCK_SLOT_LEN as u64
    } else {
        0u64
    };
    let new_slot = SuperblockSlot::new(
        next_generation,
        toc_offset,
        toc_len,
        toc_checksum,
        SuperblockFlags::APPEND_LOG,
        active_sb.toc_offset,
    );
    let mut slot_bytes = new_slot.to_bytes();

    if options.crash_point == Some(AppendCrashPoint::DuringSlotFlipTornSlot) {
        // Corrupt the inactive 4 KiB slot payload and checksum to simulate a torn sector write.
        slot_bytes[16] ^= 0xFF;
        slot_bytes[SUPERBLOCK_SLOT_LEN - 1] ^= 0xFF;
        file.seek(SeekFrom::Start(inactive_slot_offset))?;
        file.write_all(&slot_bytes)?;
        let _ = sync_file_durable(&file);
        return Err(Error::Io(std::io::Error::other(
            "simulated crash at AppendCrashPoint::DuringSlotFlipTornSlot",
        )));
    }

    let phase2_res: std::io::Result<()> = (|| {
        file.seek(SeekFrom::Start(inactive_slot_offset))?;
        file.write_all(&slot_bytes)?;
        sync_file_durable(&file)?;
        Ok(())
    })();

    if let Err(err) = phase2_res {
        if is_sharing_violation(&err) {
            drop(file);
            return compact_existing_file(
                doc,
                target,
                codec,
                options,
                &built,
                &chunk_hashes,
                &supported_extensions,
                AppendCommitMode::FallbackSharingViolation,
            );
        }
        return Err(Error::Io(err));
    }

    // Update provenance on successful commit.
    update_provenance_from_toc(doc, &new_toc, &chunk_hashes);

    let chunks_appended = dirty_chunks.len();
    Ok(AppendWriteStats {
        mode: AppendCommitMode::AppendedInPlace,
        generation: next_generation,
        active_slot_is_b: new_active_is_b,
        chunks_appended,
        chunks_reused_on_disk,
        chunks_reused_verbatim: 0,
        chunks_encoded: chunks_appended,
        dead_bytes: projected_dead_bytes,
        file_len: projected_file_len,
    })
}

fn write_initial_compact(
    doc: &mut Document,
    target: &Path,
    codec: CodecId,
    options: &AppendWriteOptions,
    built: &BuiltDocumentChunks,
    chunk_hashes: &BTreeMap<u64, u64>,
) -> Result<AppendWriteStats> {
    let generation = options.snapshot_options.generation.max(1);
    let snap_opts = SnapshotWriteOptions {
        generation,
        max_disposable_bytes: options.snapshot_options.max_disposable_bytes,
    };
    let mut writer = SnapshotWriter::with_options(snap_opts);
    writer.set_extensions(
        built.extensions_used.clone(),
        built.extensions_required.clone(),
    );
    for chunk in &built.chunks {
        writer.add_chunk(ChunkInput::New {
            chunk_id: chunk.chunk_id,
            kind: chunk.kind,
            flags: chunk.flags,
            codec_id: codec,
            split_width: 1,
            data: &chunk.data,
            dependencies: chunk.dependencies.clone(),
        });
    }
    let (bytes, write_stats) = writer.write_to_vec()?;
    safe_write(
        target,
        &bytes,
        &SafeWriteOptions {
            cancel: None,
            create_backup: options.create_backup,
            crash_at: None,
        },
    )?;

    update_provenance_from_bytes(doc, &bytes, options.limits, built, chunk_hashes)?;

    Ok(AppendWriteStats {
        mode: AppendCommitMode::CompactedAtomic,
        generation,
        active_slot_is_b: false,
        chunks_appended: 0,
        chunks_reused_on_disk: 0,
        chunks_reused_verbatim: write_stats.chunks_reused_verbatim,
        chunks_encoded: write_stats.chunks_encoded,
        dead_bytes: 0,
        file_len: write_stats.bytes_written,
    })
}

#[allow(clippy::too_many_arguments)]
fn compact_existing_file(
    doc: &mut Document,
    target: &Path,
    codec: CodecId,
    options: &AppendWriteOptions,
    built: &BuiltDocumentChunks,
    chunk_hashes: &BTreeMap<u64, u64>,
    supported_extensions: &[&str],
    mode: AppendCommitMode,
) -> Result<AppendWriteStats> {
    let prev_reader = match FileSource::open(target) {
        Ok(source) => match ContainerReader::open(source, options.limits, supported_extensions) {
            Ok(reader) => Some(reader),
            Err(Error::Io(err)) if is_sharing_violation(&err) => None,
            Err(err) => return Err(err),
        },
        Err(Error::Io(err)) if err.kind() == ErrorKind::NotFound || is_sharing_violation(&err) => {
            None
        }
        Err(err) => return Err(err),
    };

    let next_generation = match &prev_reader {
        Some(reader) => reader
            .superblock()
            .generation
            .checked_add(1)
            .ok_or(Error::CorruptSuperblock("superblock generation overflow"))?,
        None => options.snapshot_options.generation.max(1),
    };

    let snap_opts = SnapshotWriteOptions {
        generation: next_generation,
        max_disposable_bytes: options.snapshot_options.max_disposable_bytes,
    };
    let mut writer = SnapshotWriter::with_options(snap_opts);
    writer.set_extensions(
        built.extensions_used.clone(),
        built.extensions_required.clone(),
    );

    for chunk in &built.chunks {
        let chunk_hash = *chunk_hashes
            .get(&chunk.chunk_id)
            .ok_or(Error::InvalidData("missing chunk hash"))?;

        if let Some(prev) = &prev_reader {
            if can_reuse_chunk(chunk, chunk_hash, codec, prev, doc) {
                if let Some(prev_entry) = prev.chunk_entry(chunk.chunk_id) {
                    writer.add_chunk(ChunkInput::ReuseFromSource {
                        source: prev.source(),
                        entry: prev_entry.clone(),
                    });
                    continue;
                }
            }
        }

        writer.add_chunk(ChunkInput::New {
            chunk_id: chunk.chunk_id,
            kind: chunk.kind,
            flags: chunk.flags,
            codec_id: codec,
            split_width: 1,
            data: &chunk.data,
            dependencies: chunk.dependencies.clone(),
        });
    }

    let (bytes, write_stats) = writer.write_to_vec()?;
    // Close our read handle before atomic rename onto `target` (critical on Windows).
    drop(prev_reader);

    safe_write(
        target,
        &bytes,
        &SafeWriteOptions {
            cancel: None,
            create_backup: options.create_backup,
            crash_at: None,
        },
    )?;

    update_provenance_from_bytes(doc, &bytes, options.limits, built, chunk_hashes)?;

    Ok(AppendWriteStats {
        mode,
        generation: next_generation,
        active_slot_is_b: false,
        chunks_appended: 0,
        chunks_reused_on_disk: 0,
        chunks_reused_verbatim: write_stats.chunks_reused_verbatim,
        chunks_encoded: write_stats.chunks_encoded,
        dead_bytes: 0,
        file_len: write_stats.bytes_written,
    })
}

fn can_reuse_chunk(
    chunk: &BuiltChunk,
    chunk_hash: u64,
    codec: CodecId,
    prev: &ContainerReader<FileSource>,
    doc: &Document,
) -> bool {
    if let (Some(prev_entry), Some(prov)) = (
        prev.chunk_entry(chunk.chunk_id),
        doc.source_provenance.get(&chunk.chunk_id),
    ) {
        prev_entry.kind == chunk.kind
            && prev_entry.flags == chunk.flags
            && prev_entry.codec_id == codec
            && prev_entry.uncompressed_len == chunk.data.len() as u64
            && prev_entry.dependencies == chunk.dependencies
            && prov.entry.checksum == prev_entry.checksum
            && prov.entry.compressed_len == prev_entry.compressed_len
            && prov.uncompressed_hash == chunk_hash
    } else {
        false
    }
}

fn compute_chunk_hashes(chunks: &[BuiltChunk]) -> Result<BTreeMap<u64, u64>> {
    let mut map = BTreeMap::new();
    for chunk in chunks {
        map.insert(chunk.chunk_id, xxh3_64(&chunk.data));
    }
    Ok(map)
}

fn update_provenance_from_toc(doc: &mut Document, toc: &Toc, chunk_hashes: &BTreeMap<u64, u64>) {
    let mut next_prov = BTreeMap::new();
    for entry in &toc.chunks {
        if let Some(&uncompressed_hash) = chunk_hashes.get(&entry.chunk_id) {
            next_prov.insert(
                entry.chunk_id,
                ChunkProvenance {
                    entry: entry.clone(),
                    uncompressed_hash,
                },
            );
        }
    }
    doc.source_provenance = next_prov;
}

fn update_provenance_from_bytes(
    doc: &mut Document,
    bytes: &[u8],
    limits: Limits,
    built: &BuiltDocumentChunks,
    chunk_hashes: &BTreeMap<u64, u64>,
) -> Result<()> {
    let supported: Vec<&str> = built
        .extensions_used
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    let reader = ContainerReader::open(SliceSource::new(bytes), limits, &supported)?;
    update_provenance_from_toc(doc, reader.toc(), chunk_hashes);
    Ok(())
}

fn select_active_slot_with_side(
    header: &[u8; SUPERBLOCK_TOTAL_LEN],
) -> Result<(SuperblockSlot, bool)> {
    let slot_a_bytes: &[u8; SUPERBLOCK_SLOT_LEN] = header[0..SUPERBLOCK_SLOT_LEN]
        .try_into()
        .map_err(|_| Error::CorruptSuperblock("slot A slice length mismatch"))?;
    let slot_b_bytes: &[u8; SUPERBLOCK_SLOT_LEN] = header
        [SUPERBLOCK_SLOT_LEN..SUPERBLOCK_TOTAL_LEN]
        .try_into()
        .map_err(|_| Error::CorruptSuperblock("slot B slice length mismatch"))?;

    let slot_a = SuperblockSlot::from_bytes(slot_a_bytes);
    let slot_b = SuperblockSlot::from_bytes(slot_b_bytes);

    match (slot_a, slot_b) {
        (Ok(a), Ok(b)) => {
            if b.generation > a.generation {
                Ok((b, true))
            } else {
                Ok((a, false))
            }
        }
        (Ok(a), Err(_)) => Ok((a, false)),
        (Err(_), Ok(b)) => Ok((b, true)),
        (Err(Error::UnsupportedVersion(v)), Err(_))
        | (Err(_), Err(Error::UnsupportedVersion(v))) => Err(Error::UnsupportedVersion(v)),
        (Err(_), Err(_)) => Err(Error::CorruptSuperblock(
            "both superblock slots failed validation",
        )),
    }
}

fn align_up_8(offset: u64) -> Result<u64> {
    let rem = offset % 8;
    if rem == 0 {
        Ok(offset)
    } else {
        checked_add_u64(offset, 8 - rem)
    }
}

fn is_sharing_violation(err: &std::io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(32 | 33))
}
