//! Canonical Compact Atomic Snapshot writer for `.cadf` v0.1 containers.
//!
//! Emits deterministic canonical containers with:
//! - `SuperblockFlags::COMPACT_CANONICAL`
//! - Slot A active (`generation >= 1`), Slot B zeroed
//! - Chunks sorted deterministically by `chunk_id` ascending
//! - 8-byte aligned chunk start offsets and Tail TOC start offset
//! - Verbatim raw-chunk reuse (zero re-decompression and zero re-compression for untouched chunks)
//! - Clean dropping of `CHUNK_FLAG_DISPOSABLE` chunks under `max_disposable_bytes` budget pressure

use alloc::collections::BTreeSet;
use alloc::vec::Vec;

use crate::codec::encode_chunk_payload;
use crate::container::{
    encode_dual_superblock, ChunkEntry, ChunkFlags, ChunkKind, ChunkSource, CodecId, ExtensionDecl,
    SuperblockFlags, SuperblockSlot, Toc, SUPERBLOCK_TOTAL_LEN,
};
use crate::error::{Error, Result};
use crate::hash::{verify_xxh3_64, xxh3_64};
use crate::limits::{try_alloc_zeroed_bytes, try_u64_to_usize, try_vec_with_capacity};

/// Input descriptor for a single chunk passed to [`SnapshotWriter`].
pub enum ChunkInput<'a> {
    /// Newly created or modified chunk payload that will be encoded with `codec_id`.
    New {
        /// Unique chunk identifier.
        chunk_id: u64,
        /// Semantic chunk kind.
        kind: ChunkKind,
        /// Chunk flags (e.g., [`ChunkFlags::DISPOSABLE`]).
        flags: ChunkFlags,
        /// Compression codec to apply.
        codec_id: CodecId,
        /// Byte-stream-split width (`1`, `2`, `4`, or `8`) for [`CodecId::ByteStreamSplitLz4`].
        split_width: usize,
        /// Uncompressed payload bytes.
        data: &'a [u8],
        /// Chunk IDs that this chunk depends on.
        dependencies: Vec<u64>,
    },
    /// Untouched chunk whose already-compressed bytes are copied verbatim without re-compression.
    ReuseRaw {
        /// Original TOC metadata entry for this chunk.
        entry: ChunkEntry,
        /// Exact on-disk compressed bytes matching `entry.compressed_len` and `entry.checksum`.
        raw_compressed_bytes: &'a [u8],
    },
    /// Untouched chunk read directly from an existing [`ChunkSource`] and copied verbatim
    /// without decompression or re-compression.
    ReuseFromSource {
        /// Existing container source holding the chunk at `entry.offset`.
        source: &'a dyn ChunkSource,
        /// Original TOC metadata entry for this chunk.
        entry: ChunkEntry,
    },
}

impl ChunkInput<'_> {
    /// Returns the chunk identifier of this input.
    #[must_use]
    pub const fn chunk_id(&self) -> u64 {
        match self {
            Self::New { chunk_id, .. } => *chunk_id,
            Self::ReuseRaw { entry, .. } | Self::ReuseFromSource { entry, .. } => entry.chunk_id,
        }
    }
}

/// Telemetry counters produced by [`SnapshotWriter`] on completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WriteStats {
    /// Number of newly encoded chunks written.
    pub chunks_written: usize,
    /// Number of chunks that ran through `encode_chunk_payload` (compression/encoding).
    pub chunks_encoded: usize,
    /// Number of untouched chunks copied verbatim with zero re-decompression or re-compression.
    pub chunks_reused_verbatim: usize,
    /// Total bytes emitted in the finalized `.cadf` container.
    pub bytes_written: u64,
    /// Number of disposable chunks dropped due to `max_disposable_bytes` budget pressure.
    pub disposable_dropped: usize,
}

/// Configuration options for [`SnapshotWriter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotWriteOptions {
    /// Superblock generation written into Slot A (default: `1`; must be `>= 1`).
    pub generation: u64,
    /// Optional byte budget cap for `CHUNK_FLAG_DISPOSABLE` chunks.
    ///
    /// When set, disposable chunks whose compressed length would push cumulative disposable
    /// bytes above this cap are omitted cleanly rather than failing the save.
    pub max_disposable_bytes: Option<u64>,
}

impl Default for SnapshotWriteOptions {
    fn default() -> Self {
        Self {
            generation: 1,
            max_disposable_bytes: None,
        }
    }
}

/// Canonical Compact Atomic Snapshot builder for `.cadf` v0.1 containers.
pub struct SnapshotWriter<'a> {
    extensions_used: Vec<ExtensionDecl>,
    extensions_required: Vec<u16>,
    chunks: Vec<ChunkInput<'a>>,
    options: SnapshotWriteOptions,
}

impl Default for SnapshotWriter<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> SnapshotWriter<'a> {
    /// Creates a new [`SnapshotWriter`] with default [`SnapshotWriteOptions`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            extensions_used: Vec::new(),
            extensions_required: Vec::new(),
            chunks: Vec::new(),
            options: SnapshotWriteOptions {
                generation: 1,
                max_disposable_bytes: None,
            },
        }
    }

    /// Creates a new [`SnapshotWriter`] with explicit [`SnapshotWriteOptions`].
    #[must_use]
    pub const fn with_options(options: SnapshotWriteOptions) -> Self {
        Self {
            extensions_used: Vec::new(),
            extensions_required: Vec::new(),
            chunks: Vec::new(),
            options,
        }
    }

    /// Declares an extension in the container TOC, optionally marking it as required.
    pub fn add_extension(&mut self, decl: ExtensionDecl, required: bool) -> &mut Self {
        if required {
            self.extensions_required.push(decl.id);
        }
        self.extensions_used.push(decl);
        self
    }

    /// Replaces the extension lists in the container TOC.
    pub fn set_extensions(&mut self, used: Vec<ExtensionDecl>, required: Vec<u16>) -> &mut Self {
        self.extensions_used = used;
        self.extensions_required = required;
        self
    }

    /// Appends a [`ChunkInput`] to be included in the snapshot.
    pub fn add_chunk(&mut self, input: ChunkInput<'a>) -> &mut Self {
        self.chunks.push(input);
        self
    }

    /// Emits the complete canonical `.cadf` container into a `Vec<u8>` (`no_std + alloc` compatible).
    pub fn write_to_vec(&self) -> Result<(Vec<u8>, WriteStats)> {
        if self.options.generation == 0 {
            return Err(Error::CorruptSuperblock(
                "snapshot generation must be at least 1",
            ));
        }

        // Validate chunk_id uniqueness and build canonical sort order (chunk_id ascending).
        let mut seen_ids = BTreeSet::new();
        let mut order = try_vec_with_capacity::<usize>(self.chunks.len())?;
        for (idx, chunk) in self.chunks.iter().enumerate() {
            if !seen_ids.insert(chunk.chunk_id()) {
                return Err(Error::CorruptToc("duplicate chunk_id in snapshot writer"));
            }
            order.push(idx);
        }
        order.sort_unstable_by_key(|&idx| {
            self.chunks.get(idx).map_or(u64::MAX, ChunkInput::chunk_id)
        });

        let mut prepared = try_vec_with_capacity::<PreparedChunk<'a>>(order.len())?;
        for idx in order {
            let input = self
                .chunks
                .get(idx)
                .ok_or(Error::InvalidData("chunk index out of bounds"))?;
            prepared.push(prepare_chunk(input)?);
        }

        let mut stats = WriteStats::default();
        let mut out = try_alloc_zeroed_bytes(SUPERBLOCK_TOTAL_LEN)?;
        let mut toc_chunks = try_vec_with_capacity::<ChunkEntry>(prepared.len())?;
        let mut disposable_bytes_used: u64 = 0;

        for item in prepared {
            let payload = item.payload();
            let compressed_len = payload.len() as u64;

            if item.flags.is_disposable() {
                if let Some(max_disposable) = self.options.max_disposable_bytes {
                    if disposable_bytes_used.saturating_add(compressed_len) > max_disposable {
                        stats.disposable_dropped += 1;
                        continue;
                    }
                    disposable_bytes_used = disposable_bytes_used.saturating_add(compressed_len);
                }
            }

            pad_to_8_bytes(&mut out)?;
            let offset = out.len() as u64;
            out.try_reserve(payload.len())
                .map_err(|_| Error::OutOfMemory {
                    requested: payload.len(),
                })?;
            out.extend_from_slice(payload);

            if item.reused_verbatim {
                stats.chunks_reused_verbatim += 1;
            } else {
                stats.chunks_written += 1;
                stats.chunks_encoded += 1;
            }

            toc_chunks.push(ChunkEntry {
                chunk_id: item.chunk_id,
                kind: item.kind,
                flags: item.flags,
                codec_id: item.codec_id,
                offset,
                compressed_len,
                uncompressed_len: item.uncompressed_len,
                checksum: item.checksum,
                dependencies: item.dependencies,
            });
        }

        // Canonical deterministic extension ordering.
        let mut extensions_used = self.extensions_used.clone();
        extensions_used.sort_by_key(|ext| ext.id);
        let mut extensions_required = self.extensions_required.clone();
        extensions_required.sort_unstable();

        let toc = Toc {
            extensions_used,
            extensions_required,
            chunks: toc_chunks,
        };
        let toc_bytes = toc.encode()?;

        pad_to_8_bytes(&mut out)?;
        let toc_offset = out.len() as u64;
        let toc_len = toc_bytes.len() as u64;
        let toc_checksum = xxh3_64(&toc_bytes);

        out.try_reserve(toc_bytes.len())
            .map_err(|_| Error::OutOfMemory {
                requested: toc_bytes.len(),
            })?;
        out.extend_from_slice(&toc_bytes);

        let slot_a = SuperblockSlot::new(
            self.options.generation,
            toc_offset,
            toc_len,
            toc_checksum,
            SuperblockFlags::COMPACT_CANONICAL,
            0,
        );
        let header = encode_dual_superblock(Some(&slot_a), None);
        if let Some(dst) = out.get_mut(0..SUPERBLOCK_TOTAL_LEN) {
            dst.copy_from_slice(&header);
        }

        stats.bytes_written = out.len() as u64;
        Ok((out, stats))
    }

    /// Emits the canonical snapshot and writes it atomically to `path` using [`crate::safe_write::safe_write`].
    #[cfg(feature = "std")]
    pub fn write_to_path(
        &self,
        path: impl AsRef<std::path::Path>,
        safe_options: &crate::safe_write::SafeWriteOptions<'_>,
    ) -> Result<WriteStats> {
        let (bytes, stats) = self.write_to_vec()?;
        crate::safe_write::safe_write(path, &bytes, safe_options)?;
        Ok(stats)
    }
}

enum PreparedPayload<'a> {
    Owned(Vec<u8>),
    Borrowed(&'a [u8]),
}

struct PreparedChunk<'a> {
    chunk_id: u64,
    kind: ChunkKind,
    flags: ChunkFlags,
    codec_id: CodecId,
    uncompressed_len: u64,
    checksum: u64,
    dependencies: Vec<u64>,
    payload: PreparedPayload<'a>,
    reused_verbatim: bool,
}

impl PreparedChunk<'_> {
    fn payload(&self) -> &[u8] {
        match &self.payload {
            PreparedPayload::Owned(v) => v,
            PreparedPayload::Borrowed(s) => s,
        }
    }
}

fn prepare_chunk<'a>(input: &ChunkInput<'a>) -> Result<PreparedChunk<'a>> {
    match input {
        ChunkInput::New {
            chunk_id,
            kind,
            flags,
            codec_id,
            split_width,
            data,
            dependencies,
        } => {
            let compressed = encode_chunk_payload(*codec_id, data, *split_width)?;
            let checksum = xxh3_64(&compressed);
            Ok(PreparedChunk {
                chunk_id: *chunk_id,
                kind: *kind,
                flags: *flags,
                codec_id: *codec_id,
                uncompressed_len: data.len() as u64,
                checksum,
                dependencies: dependencies.clone(),
                payload: PreparedPayload::Owned(compressed),
                reused_verbatim: false,
            })
        }
        ChunkInput::ReuseRaw {
            entry,
            raw_compressed_bytes,
        } => {
            if raw_compressed_bytes.len() as u64 != entry.compressed_len {
                return Err(Error::InvalidData(
                    "ReuseRaw byte length does not match ChunkEntry::compressed_len",
                ));
            }
            verify_xxh3_64(raw_compressed_bytes, entry.checksum)?;
            Ok(PreparedChunk {
                chunk_id: entry.chunk_id,
                kind: entry.kind,
                flags: entry.flags,
                codec_id: entry.codec_id,
                uncompressed_len: entry.uncompressed_len,
                checksum: entry.checksum,
                dependencies: entry.dependencies.clone(),
                payload: PreparedPayload::Borrowed(raw_compressed_bytes),
                reused_verbatim: true,
            })
        }
        ChunkInput::ReuseFromSource { source, entry } => {
            let len_usize = try_u64_to_usize(entry.compressed_len)?;
            let mut buf = try_alloc_zeroed_bytes(len_usize)?;
            source.read_range(entry.offset, &mut buf)?;
            verify_xxh3_64(&buf, entry.checksum)?;
            Ok(PreparedChunk {
                chunk_id: entry.chunk_id,
                kind: entry.kind,
                flags: entry.flags,
                codec_id: entry.codec_id,
                uncompressed_len: entry.uncompressed_len,
                checksum: entry.checksum,
                dependencies: entry.dependencies.clone(),
                payload: PreparedPayload::Owned(buf),
                reused_verbatim: true,
            })
        }
    }
}

fn pad_to_8_bytes(buf: &mut Vec<u8>) -> Result<()> {
    let rem = buf.len() % 8;
    if rem != 0 {
        let pad = 8 - rem;
        buf.try_reserve(pad)
            .map_err(|_| Error::OutOfMemory { requested: pad })?;
        buf.resize(buf.len() + pad, 0);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;
    use crate::container::{ContainerReader, SliceSource, SUPERBLOCK_SLOT_LEN};
    use crate::limits::Limits;

    #[test]
    fn canonical_snapshot_layout_alignment_and_determinism() {
        let mut writer_a = SnapshotWriter::new();
        writer_a
            .add_chunk(ChunkInput::New {
                chunk_id: 20,
                kind: ChunkKind::SpatialTile,
                flags: ChunkFlags::NONE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: b"tile-20-odd", // 11 bytes (tests 8-byte padding)
                dependencies: vec![10],
            })
            .add_chunk(ChunkInput::New {
                chunk_id: 10,
                kind: ChunkKind::Metadata,
                flags: ChunkFlags::NONE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: b"meta!", // 5 bytes (tests 8-byte padding)
                dependencies: vec![],
            });

        // Different insertion order must yield byte-identical canonical output.
        let mut writer_b = SnapshotWriter::new();
        writer_b
            .add_chunk(ChunkInput::New {
                chunk_id: 10,
                kind: ChunkKind::Metadata,
                flags: ChunkFlags::NONE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: b"meta!",
                dependencies: vec![],
            })
            .add_chunk(ChunkInput::New {
                chunk_id: 20,
                kind: ChunkKind::SpatialTile,
                flags: ChunkFlags::NONE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: b"tile-20-odd",
                dependencies: vec![10],
            });

        let (bytes_a, stats_a) = writer_a.write_to_vec().expect("write A");
        let (bytes_b, stats_b) = writer_b.write_to_vec().expect("write B");

        assert_eq!(bytes_a, bytes_b);
        assert_eq!(stats_a, stats_b);
        assert_eq!(stats_a.chunks_written, 2);
        assert_eq!(stats_a.chunks_reused_verbatim, 0);
        assert_eq!(stats_a.bytes_written, bytes_a.len() as u64);

        // Slot B must be completely zeroed.
        assert!(bytes_a[SUPERBLOCK_SLOT_LEN..SUPERBLOCK_TOTAL_LEN]
            .iter()
            .all(|&b| b == 0));

        let mut reader = ContainerReader::open(SliceSource::new(&bytes_a), Limits::default(), &[])
            .expect("open canonical container");
        assert!(reader
            .superblock()
            .flags
            .contains(SuperblockFlags::COMPACT_CANONICAL));
        assert_eq!(reader.superblock().generation, 1);
        assert_eq!(reader.superblock().toc_offset % 8, 0);

        // Chunks are sorted by chunk_id ascending and 8-byte aligned.
        let chunks = &reader.toc().chunks;
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].chunk_id, 10);
        assert_eq!(chunks[1].chunk_id, 20);
        assert_eq!(chunks[0].offset % 8, 0);
        assert_eq!(chunks[1].offset % 8, 0);

        assert_eq!(reader.read_decoded_chunk(10).expect("chunk 10"), b"meta!");
        assert_eq!(
            reader.read_decoded_chunk(20).expect("chunk 20"),
            b"tile-20-odd"
        );
    }

    #[test]
    fn verbatim_reuse_copies_untouched_chunks_without_recompression_and_is_byte_identical() {
        #[cfg(feature = "lz4")]
        let codec = CodecId::ByteStreamSplitLz4;
        #[cfg(not(feature = "lz4"))]
        let codec = CodecId::Raw;

        let payloads: [(u64, Vec<u8>); 4] = [
            (1, vec![0x11; 64]),
            (2, vec![0x22; 64]),
            (3, vec![0x33; 64]),
            (4, vec![0x44; 64]),
        ];

        // 1. Write initial 4-chunk container.
        let mut initial_writer = SnapshotWriter::new();
        for (id, data) in &payloads {
            initial_writer.add_chunk(ChunkInput::New {
                chunk_id: *id,
                kind: ChunkKind::SpatialTile,
                flags: ChunkFlags::NONE,
                codec_id: codec,
                split_width: 8,
                data,
                dependencies: vec![],
            });
        }
        let (initial_bytes, initial_stats) = initial_writer.write_to_vec().expect("initial save");
        assert_eq!(initial_stats.chunks_written, 4);
        assert_eq!(initial_stats.chunks_reused_verbatim, 0);

        // 2. Re-saving unchanged document via ReuseFromSource produces byte-identical .cadf bytes.
        let initial_reader =
            ContainerReader::open(SliceSource::new(&initial_bytes), Limits::default(), &[])
                .expect("open initial");
        let mut unchanged_writer = SnapshotWriter::new();
        for entry in &initial_reader.toc().chunks {
            unchanged_writer.add_chunk(ChunkInput::ReuseFromSource {
                source: initial_reader.source(),
                entry: entry.clone(),
            });
        }
        let (unchanged_bytes, unchanged_stats) =
            unchanged_writer.write_to_vec().expect("unchanged save");
        assert_eq!(unchanged_bytes, initial_bytes);
        assert_eq!(unchanged_stats.chunks_written, 0);
        assert_eq!(unchanged_stats.chunks_reused_verbatim, 4);

        // 3. Modify chunk 3 only; chunks 1, 2, 4 are copied verbatim (stats.chunks_reused_verbatim == 3).
        let modified_payload = vec![0x99u8; 64];
        let mut updated_writer = SnapshotWriter::new();
        for entry in &initial_reader.toc().chunks {
            if entry.chunk_id == 3 {
                updated_writer.add_chunk(ChunkInput::New {
                    chunk_id: 3,
                    kind: ChunkKind::SpatialTile,
                    flags: ChunkFlags::NONE,
                    codec_id: codec,
                    split_width: 8,
                    data: &modified_payload,
                    dependencies: vec![],
                });
            } else {
                updated_writer.add_chunk(ChunkInput::ReuseFromSource {
                    source: initial_reader.source(),
                    entry: entry.clone(),
                });
            }
        }
        let (updated_bytes, updated_stats) = updated_writer.write_to_vec().expect("updated save");
        assert_eq!(updated_stats.chunks_written, 1);
        assert_eq!(updated_stats.chunks_reused_verbatim, 3);

        // Verify untouched chunks retained identical compressed checksums and decoded payloads.
        let mut updated_reader =
            ContainerReader::open(SliceSource::new(&updated_bytes), Limits::default(), &[])
                .expect("open updated");
        for &(id, ref orig) in &payloads {
            if id == 3 {
                assert_eq!(
                    updated_reader.read_decoded_chunk(3).expect("chunk 3"),
                    modified_payload
                );
            } else {
                let old_entry = initial_reader.chunk_entry(id).expect("old entry");
                let new_entry = updated_reader.chunk_entry(id).expect("new entry");
                assert_eq!(old_entry.checksum, new_entry.checksum);
                assert_eq!(old_entry.compressed_len, new_entry.compressed_len);
                assert_eq!(updated_reader.read_decoded_chunk(id).expect("chunk"), *orig);
            }
        }
    }

    #[test]
    fn disposable_chunks_are_dropped_cleanly_under_budget_pressure() {
        let mut writer = SnapshotWriter::with_options(SnapshotWriteOptions {
            generation: 1,
            max_disposable_bytes: Some(16),
        });
        writer
            .add_chunk(ChunkInput::New {
                chunk_id: 1,
                kind: ChunkKind::Metadata,
                flags: ChunkFlags::NONE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: &[0xAA; 64], // authoritative: never dropped
                dependencies: vec![],
            })
            .add_chunk(ChunkInput::New {
                chunk_id: 2,
                kind: ChunkKind::DisposableCache,
                flags: ChunkFlags::DISPOSABLE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: &[0xBB; 12], // fits within 16-byte disposable budget
                dependencies: vec![],
            })
            .add_chunk(ChunkInput::New {
                chunk_id: 3,
                kind: ChunkKind::DisposableCache,
                flags: ChunkFlags::DISPOSABLE,
                codec_id: CodecId::Raw,
                split_width: 1,
                data: &[0xCC; 32], // exceeds remaining budget: must be dropped cleanly
                dependencies: vec![],
            });

        let (bytes, stats) = writer.write_to_vec().expect("save should succeed");
        assert_eq!(stats.chunks_written, 2);
        assert_eq!(stats.disposable_dropped, 1);

        let reader = ContainerReader::open(SliceSource::new(&bytes), Limits::default(), &[])
            .expect("open saved container");
        assert!(reader.chunk_entry(1).is_some());
        assert!(reader.chunk_entry(2).is_some());
        assert!(reader.chunk_entry(3).is_none());
    }
}
