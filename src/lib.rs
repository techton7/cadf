//! Open CAD file format (`cadf`) container framing, checksums, and DoS-safe runtime foundations.
//!
//! This crate implements the CADF v0.1 binary container specification:
//! - Dual-Slot 4 KiB superblock header with O(1) crash-safe generation recovery
//! - Tail Table of Contents (TOC) with `xxHash3-64` integrity verification and O(1) required-extension gating
//! - Unified [`ChunkSource`] abstraction (`SliceSource` for `no_std`/WASM, [`FileSource`] for `std`)
//! - Multi-layered DoS limits, CPU work budgets, and 32-bit-safe checked allocation helpers
//!
//! # Quick Start
//!
//! ```rust
//! use cadf::{
//!     verify_container, CodecId, CommonProps, Document, Entity, EntityGeometry, IdGenerator,
//!     Layer, LayerFlags, LayerId, Limits, Linetype, LinetypeId, SliceSource, SnapshotWriteOptions,
//!     SpaceId, Color,
//! };
//!
//! let mut doc = Document::new();
//! let layer_name = doc.strings.intern("0")?;
//! let lt_name = doc.strings.intern("CONTINUOUS")?;
//! let lt_desc = doc.strings.intern("Solid")?;
//! doc.tables.linetypes.push(Linetype {
//!     id: LinetypeId(0),
//!     name: lt_name,
//!     description: lt_desc,
//!     dashes: Vec::new(),
//! });
//! doc.tables.layers.push(Layer {
//!     id: LayerId(0),
//!     name: layer_name,
//!     color: Color::Index(7),
//!     linetype_id: LinetypeId(0),
//!     lineweight: 25,
//!     flags: LayerFlags::PLOTTABLE,
//! });
//!
//! let mut ids = IdGenerator::new(1);
//! doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
//!     common: CommonProps::new(ids.next_id(), 10, LayerId(0)),
//!     geometry: EntityGeometry::Line {
//!         start: [0.0, 0.0, 0.0],
//!         end: [100.0, 50.0, 0.0],
//!     },
//! });
//!
//! let (bytes, _stats) = doc.encode_to_vec(CodecId::Raw, &SnapshotWriteOptions::default())?;
//! let report = verify_container(&SliceSource::new(&bytes), Limits::default());
//! assert!(report.ok);
//!
//! let reopened = Document::open(SliceSource::new(&bytes), Limits::default(), &[])?;
//! assert_eq!(reopened.spaces[&SpaceId(0)].len(), 1);
//! # Ok::<(), cadf::Error>(())
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]
#![warn(missing_docs)]
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

#[cfg(feature = "std")]
pub mod append_log;
pub mod codec;
pub mod container;
pub mod document;
pub mod error;
pub mod extensions;
pub mod hash;
pub mod indexed;
pub mod limits;
#[cfg(feature = "std")]
pub mod safe_write;
pub mod schema;
pub(crate) mod semantic_diff;
pub mod spatial;
pub mod tables;
pub mod writer;

use core::fmt;

#[cfg(feature = "std")]
pub use append_log::{
    AppendCommitMode, AppendCrashPoint, AppendLogWriter, AppendWriteOptions, AppendWriteStats,
    DEFAULT_MAX_DEAD_RATIO_PERCENT, DEFAULT_MIN_APPEND_FILE_BYTES,
};
pub use codec::{
    byte_stream_split, byte_stream_split_f64, byte_stream_unsplit, byte_stream_unsplit_f64,
    decode_chunk_payload, encode_chunk_payload,
};
#[cfg(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))]
pub use codec::{decode_zstd_native, encode_zstd_native};
#[cfg(feature = "codec-zstd")]
pub use codec::{decode_zstd_ruzstd, encode_zstd_ruzstd};
#[cfg(feature = "codec-pco")]
pub use codec::{encode_pco_typed, PcoDtype};
#[cfg(feature = "std")]
pub use container::FileSource;
pub use container::{
    encode_dual_superblock, select_active_superblock, ChunkEntry, ChunkFlags, ChunkKind,
    ChunkSource, CodecId, CommitFooter, ContainerReader, ExtensionDecl, SliceSource,
    SuperblockFlags, SuperblockSlot, Toc, COMMIT_FOOTER_LEN, COMMIT_FOOTER_MAGIC,
    COMMIT_FOOTER_VERSION, SUPERBLOCK_SLOT_LEN, SUPERBLOCK_TOTAL_LEN, TOC_MAGIC, TOC_VERSION,
};
pub use document::{
    diff_containers, diff_containers_semantic, diff_documents_semantic, diff_sources_semantic,
    doctor_container, inspect_container, local_tile_chunk_id, oversized_tile_chunk_id,
    spatial_index_chunk_id, verify_container, ActiveSlot, ChunkProvenance, DiffReport,
    DoctorReport, Document, IssueSeverity, SemanticDiffEntry, SemanticDiffOptions,
    SemanticDiffReport, SlotHealth, VerifyIssue, VerifyReport, CHUNK_ID_EXTENSIONS,
    CHUNK_ID_METADATA, CHUNK_ID_STRINGS, CHUNK_ID_TABLES,
};
pub use error::{Error, Result};
pub use extensions::{
    compute_hard_reachable_refs, compute_hard_reachable_refs_by_space, decode_extensions_chunk,
    detect_stale_bindings, encode_extensions_chunk, purge_unreferenced_tables,
    purge_unreferenced_tables_by_space, reconcile_extensions_on_save, verify_referential_integrity,
    BindingKind, CustomEntityEnvelope, ExtensionRecord, ExtensionStore, IntegrityIssue,
    OnDeletePolicy, OnTargetModifyPolicy, PurgeReport, ReachableRefs, ReconcileOptions,
    ReconcileReport, RefKind, RefStrength, TransformPolicy, TypedRef,
    CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, CUSTOM_ENTITY_FLAG_INVALIDATED, EXTENSIONS_MAGIC,
    EXTENSIONS_VERSION, EXTENSION_FLAG_STALE_BINDING, IDENTITY_TRANSFORM,
};
pub use hash::{verify_xxh3_64, xxh3_64};
pub use indexed::IndexedReader;
pub use limits::{
    checked_add_u64, checked_mul_bounded, checked_mul_usize, try_alloc_zeroed_bytes,
    try_u64_to_usize, try_vec_with_capacity, Limits, WorkBudget,
};
#[cfg(feature = "std")]
pub use safe_write::{safe_write, CancelToken, CrashPoint, SafeWriteOptions};
pub use schema::{
    canonical_geometry_fingerprint, decode_tile_entities, encode_tile_entities, Aabb3, CommonProps,
    Entity, EntityGeometry, EntityId, EntityKind, HatchLoop, IdGenerator, DEFAULT_EXTRUSION_NORMAL,
    ENTITY_FLAG_BY_BLOCK, ENTITY_FLAG_BY_LAYER, ENTITY_FLAG_VISIBLE, ENTITY_TILE_MAGIC,
    ENTITY_TILE_VERSION, MAX_SPLINE_DEGREE,
};
pub use spatial::{
    merge_visible_tiles, partition_space_entities, partition_space_entities_with_context,
    partition_space_with_custom_entities, partition_space_with_custom_entities_with_context,
    xy_to_hilbert, CombinedSpatialTile, LayerSummary, PackedRTree, PartitionConfig,
    PartitionedSpace, PartitionedSpaceWithCustom, RTreeLeafEntry, SpatialTier, SpatialTile,
    SpatialTileHeader, DEFAULT_MAX_TILE_ENTITIES, DEFAULT_OVERSIZED_MULTIPLIER,
    DEFAULT_TARGET_TILE_ENTITIES, RTREE_BRANCHING_FACTOR, RTREE_MAGIC, SPATIAL_SCHEMA_VERSION,
    SPATIAL_TILE_MAGIC,
};
pub use tables::{
    BlockDefinition, BlockId, Color, CoreTables, Layer, LayerFlags, LayerId, Layout, LayoutKind,
    Linetype, LinetypeId, Metadata, SpaceId, StringId, StringPool, TextStyle, TextStyleId, Units,
    METADATA_MAGIC, STRINGS_MAGIC, TABLES_MAGIC, TABLE_CHUNK_VERSION,
};
pub use writer::{ChunkInput, SnapshotWriteOptions, SnapshotWriter, WriteStats};

/// Four-byte magic prefix identifying a `.cadf` binary container.
pub const MAGIC: [u8; 4] = *b"CADF";

/// Current major format version supported by this crate.
pub const FORMAT_VERSION_MAJOR: u16 = 0;

/// Current minor format version supported by this crate.
pub const FORMAT_VERSION_MINOR: u16 = 1;

/// Semantic version of the `.cadf` binary container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FormatVersion {
    /// Breaking format revision.
    pub major: u16,
    /// Backwards-compatible format revision.
    pub minor: u16,
}

impl FormatVersion {
    /// Format version implemented by this crate release.
    pub const CURRENT: Self = Self {
        major: FORMAT_VERSION_MAJOR,
        minor: FORMAT_VERSION_MINOR,
    };

    /// Creates a new [`FormatVersion`].
    #[must_use]
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

impl fmt::Display for FormatVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;

    #[test]
    fn formats_version_display() {
        assert_eq!(FormatVersion::new(0, 1).to_string(), "0.1");
        assert_eq!(FormatVersion::CURRENT, FormatVersion::new(0, 1));
        assert_eq!(MAGIC, *b"CADF");
    }
}
