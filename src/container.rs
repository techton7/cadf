//! CADF v0.1 container framing: Dual-Slot 4 KiB superblock, Tail TOC, `ChunkSource`, and `ContainerReader`.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::hash::{verify_xxh3_64, xxh3_64};
use crate::limits::{
    checked_add_u64, try_alloc_zeroed_bytes, try_u64_to_usize, try_vec_with_capacity, Limits,
    WorkBudget,
};
use crate::{FormatVersion, FORMAT_VERSION_MAJOR, FORMAT_VERSION_MINOR, MAGIC};

/// Size of a single superblock slot in bytes (4 KiB sector-aligned).
pub const SUPERBLOCK_SLOT_LEN: usize = 4096;

/// Combined size of Dual-Slot Superblock A + B in bytes (8 KiB).
pub const SUPERBLOCK_TOTAL_LEN: usize = SUPERBLOCK_SLOT_LEN * 2;

/// Byte offset of the trailing `xxHash3-64` checksum inside a 4 KiB superblock slot.
const SUPERBLOCK_CHECKSUM_OFFSET: usize = SUPERBLOCK_SLOT_LEN - 8;

/// Four-byte magic prefix identifying an encoded CADF Tail TOC payload.
pub const TOC_MAGIC: [u8; 4] = *b"CTOC";

/// Encoded TOC schema version supported by v0.1.
pub const TOC_VERSION: u16 = 1;

/// Four-byte magic prefix identifying a trailing CADF v0.2 [`CommitFooter`].
pub const COMMIT_FOOTER_MAGIC: [u8; 4] = *b"CFTR";

/// Encoded [`CommitFooter`] schema version supported by v0.2.
pub const COMMIT_FOOTER_VERSION: u16 = 1;

/// Fixed byte length of an encoded [`CommitFooter`] (48 bytes).
pub const COMMIT_FOOTER_LEN: usize = 48;

/// Byte offset of the trailing `xxHash3-64` checksum inside a [`CommitFooter`].
const COMMIT_FOOTER_CHECKSUM_OFFSET: usize = COMMIT_FOOTER_LEN - 8;

/// Maximum number of extension declarations permitted in a single TOC.
const MAX_EXTENSIONS: usize = 4096;

/// Maximum number of dependencies permitted on a single chunk entry.
const MAX_CHUNK_DEPENDENCIES: usize = 65_536;

/// Bitflags stored in a [`SuperblockSlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SuperblockFlags(pub u32);

impl SuperblockFlags {
    /// No superblock flags set.
    pub const NONE: Self = Self(0);
    /// Bit 0 (`0x0001`): canonical compact snapshot (zero unreferenced chunks, Slot A active, Slot B zeroed).
    pub const COMPACT_CANONICAL: Self = Self(0x0001);
    /// Bit 1 (`0x0002`): append-log mode (reserved in v0.1 wire format; activated in v0.2).
    pub const APPEND_LOG: Self = Self(0x0002);

    /// Returns the raw `u32` bit representation.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Wraps raw bitflags.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns the bitwise OR of `self` and `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Fixed 4 KiB little-endian superblock slot stored at `0x0000` (Slot A) and `0x1000` (Slot B).
///
/// Binary layout (4096 bytes, little-endian):
/// - `0..4`: `magic` (`b"CADF"`)
/// - `4..6`: `version.major` (`u16`)
/// - `6..8`: `version.minor` (`u16`)
/// - `8..16`: `generation` (`u64`, strictly monotonic; `0` means inactive)
/// - `16..24`: `toc_offset` (`u64`)
/// - `24..32`: `toc_len` (`u64`)
/// - `32..40`: `toc_checksum` (`u64`, `xxHash3-64`)
/// - `40..44`: `flags` (`u32`)
/// - `44..48`: reserved zero padding (`[u8; 4]`)
/// - `48..56`: `prev_toc_offset` (`u64`)
/// - `56..4088`: reserved zero bytes
/// - `4088..4096`: `slot_checksum` (`u64`, `xxHash3-64` over `0..4088`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SuperblockSlot {
    /// Four-byte magic prefix (expected to be [`MAGIC`]).
    pub magic: [u8; 4],
    /// Container format version.
    pub version: FormatVersion,
    /// Strictly monotonic commit generation (`0` denotes an empty/inactive slot).
    pub generation: u64,
    /// Byte offset of the Tail TOC chunk from the start of the file.
    pub toc_offset: u64,
    /// Byte length of the encoded Tail TOC payload.
    pub toc_len: u64,
    /// `xxHash3-64` checksum of the encoded Tail TOC payload.
    pub toc_checksum: u64,
    /// Container superblock flags.
    pub flags: SuperblockFlags,
    /// Previous TOC offset (reserved for v0.2 append-log history; `0` in canonical snapshots).
    pub prev_toc_offset: u64,
}

impl SuperblockSlot {
    /// Creates a new [`SuperblockSlot`] populated with [`MAGIC`] and [`FormatVersion::CURRENT`].
    #[must_use]
    pub const fn new(
        generation: u64,
        toc_offset: u64,
        toc_len: u64,
        toc_checksum: u64,
        flags: SuperblockFlags,
        prev_toc_offset: u64,
    ) -> Self {
        Self {
            magic: MAGIC,
            version: FormatVersion::CURRENT,
            generation,
            toc_offset,
            toc_len,
            toc_checksum,
            flags,
            prev_toc_offset,
        }
    }

    /// Encodes this superblock slot into its 4096-byte little-endian representation with trailing `xxHash3-64`.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; SUPERBLOCK_SLOT_LEN] {
        let mut buf = [0u8; SUPERBLOCK_SLOT_LEN];
        buf[0..4].copy_from_slice(&self.magic);
        buf[4..6].copy_from_slice(&self.version.major.to_le_bytes());
        buf[6..8].copy_from_slice(&self.version.minor.to_le_bytes());
        buf[8..16].copy_from_slice(&self.generation.to_le_bytes());
        buf[16..24].copy_from_slice(&self.toc_offset.to_le_bytes());
        buf[24..32].copy_from_slice(&self.toc_len.to_le_bytes());
        buf[32..40].copy_from_slice(&self.toc_checksum.to_le_bytes());
        buf[40..44].copy_from_slice(&self.flags.bits().to_le_bytes());
        // 44..48 reserved zero padding
        buf[48..56].copy_from_slice(&self.prev_toc_offset.to_le_bytes());
        // 56..4088 reserved zero bytes

        let checksum = xxh3_64(&buf[..SUPERBLOCK_CHECKSUM_OFFSET]);
        buf[SUPERBLOCK_CHECKSUM_OFFSET..SUPERBLOCK_SLOT_LEN]
            .copy_from_slice(&checksum.to_le_bytes());
        buf
    }

    /// Decodes and validates a single 4096-byte superblock slot.
    pub fn from_bytes(buf: &[u8; SUPERBLOCK_SLOT_LEN]) -> Result<Self> {
        let expected_checksum = read_u64_le(buf, SUPERBLOCK_CHECKSUM_OFFSET)?;
        verify_xxh3_64(&buf[..SUPERBLOCK_CHECKSUM_OFFSET], expected_checksum)?;

        let magic = [buf[0], buf[1], buf[2], buf[3]];
        if magic != MAGIC {
            return Err(Error::InvalidMagic(magic));
        }

        let major = read_u16_le(buf, 4)?;
        let minor = read_u16_le(buf, 6)?;
        let version = FormatVersion::new(major, minor);
        if version.major != FORMAT_VERSION_MAJOR
            || version.minor == 0
            || version.minor > FORMAT_VERSION_MINOR
        {
            return Err(Error::UnsupportedVersion(version));
        }

        let generation = read_u64_le(buf, 8)?;
        if generation == 0 {
            return Err(Error::CorruptSuperblock(
                "superblock slot has inactive generation 0",
            ));
        }

        let toc_offset = read_u64_le(buf, 16)?;
        let toc_len = read_u64_le(buf, 24)?;
        let toc_checksum = read_u64_le(buf, 32)?;
        let flags = SuperblockFlags::from_bits(read_u32_le(buf, 40)?);
        let prev_toc_offset = read_u64_le(buf, 48)?;

        if toc_offset < SUPERBLOCK_TOTAL_LEN as u64 {
            return Err(Error::CorruptSuperblock(
                "toc_offset overlaps 8 KiB superblock region",
            ));
        }
        if toc_len == 0 {
            return Err(Error::CorruptSuperblock("toc_len must be non-zero"));
        }
        let _ = checked_add_u64(toc_offset, toc_len)?;

        Ok(Self {
            magic,
            version,
            generation,
            toc_offset,
            toc_len,
            toc_checksum,
            flags,
            prev_toc_offset,
        })
    }
}

/// Encodes Slot A and optional Slot B into an 8 KiB dual-slot superblock header.
#[must_use]
pub fn encode_dual_superblock(
    slot_a: Option<&SuperblockSlot>,
    slot_b: Option<&SuperblockSlot>,
) -> [u8; SUPERBLOCK_TOTAL_LEN] {
    let mut out = [0u8; SUPERBLOCK_TOTAL_LEN];
    if let Some(a) = slot_a {
        out[0..SUPERBLOCK_SLOT_LEN].copy_from_slice(&a.to_bytes());
    }
    if let Some(b) = slot_b {
        out[SUPERBLOCK_SLOT_LEN..SUPERBLOCK_TOTAL_LEN].copy_from_slice(&b.to_bytes());
    }
    out
}

/// Validates Slot A (`0x0000..0x1000`) and Slot B (`0x1000..0x2000`) and selects the highest valid `generation > 0`.
///
/// Performs strictly O(1) validation on the leading 8 KiB header with zero backward EOF scanning.
pub fn select_active_superblock(header: &[u8; SUPERBLOCK_TOTAL_LEN]) -> Result<SuperblockSlot> {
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
                Ok(b)
            } else {
                Ok(a)
            }
        }
        (Ok(a), Err(_)) => Ok(a),
        (Err(_), Ok(b)) => Ok(b),
        (Err(Error::UnsupportedVersion(v)), Err(_))
        | (Err(_), Err(Error::UnsupportedVersion(v))) => Err(Error::UnsupportedVersion(v)),
        (Err(_), Err(_)) => Err(Error::CorruptSuperblock(
            "both superblock slots failed validation",
        )),
    }
}

/// Trailing 48-byte commit footer stored immediately at `toc_offset + toc_len`
/// in [`SuperblockFlags::APPEND_LOG`] containers.
///
/// Binary layout (48 bytes, little-endian):
/// - `0..4`: `magic` (`b"CFTR"`, [`COMMIT_FOOTER_MAGIC`])
/// - `4..6`: `version` (`u16 = 1`, [`COMMIT_FOOTER_VERSION`])
/// - `6..8`: `reserved` (`u16 = 0`)
/// - `8..16`: `generation` (`u64`, matches active superblock `generation`)
/// - `16..24`: `prev_toc_offset` (`u64`, matches active superblock `prev_toc_offset`)
/// - `24..32`: `toc_offset` (`u64`, matches active superblock `toc_offset`)
/// - `32..40`: `toc_len` (`u64`, matches active superblock `toc_len`)
/// - `40..48`: `footer_checksum` (`u64`, `xxHash3-64` over bytes `0..40`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CommitFooter {
    /// Commit footer schema version (expected to be [`COMMIT_FOOTER_VERSION`]).
    pub version: u16,
    /// Strictly monotonic commit generation matching the active [`SuperblockSlot`].
    pub generation: u64,
    /// Previous TOC byte offset matching [`SuperblockSlot::prev_toc_offset`].
    pub prev_toc_offset: u64,
    /// Byte offset of the Tail TOC matching [`SuperblockSlot::toc_offset`].
    pub toc_offset: u64,
    /// Byte length of the Tail TOC matching [`SuperblockSlot::toc_len`].
    pub toc_len: u64,
    /// `xxHash3-64` checksum over bytes `0..40` of the encoded footer.
    pub footer_checksum: u64,
}

impl CommitFooter {
    /// Creates a new [`CommitFooter`] with [`COMMIT_FOOTER_VERSION`] and a freshly computed
    /// `xxHash3-64` checksum over bytes `0..40`.
    #[must_use]
    pub fn new(generation: u64, prev_toc_offset: u64, toc_offset: u64, toc_len: u64) -> Self {
        let mut prefix = [0u8; COMMIT_FOOTER_CHECKSUM_OFFSET];
        prefix[0..4].copy_from_slice(&COMMIT_FOOTER_MAGIC);
        prefix[4..6].copy_from_slice(&COMMIT_FOOTER_VERSION.to_le_bytes());
        // 6..8 reserved zero bytes
        prefix[8..16].copy_from_slice(&generation.to_le_bytes());
        prefix[16..24].copy_from_slice(&prev_toc_offset.to_le_bytes());
        prefix[24..32].copy_from_slice(&toc_offset.to_le_bytes());
        prefix[32..40].copy_from_slice(&toc_len.to_le_bytes());
        let footer_checksum = xxh3_64(&prefix);

        Self {
            version: COMMIT_FOOTER_VERSION,
            generation,
            prev_toc_offset,
            toc_offset,
            toc_len,
            footer_checksum,
        }
    }

    /// Encodes this [`CommitFooter`] into its 48-byte little-endian wire representation.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; COMMIT_FOOTER_LEN] {
        let mut buf = [0u8; COMMIT_FOOTER_LEN];
        buf[0..4].copy_from_slice(&COMMIT_FOOTER_MAGIC);
        buf[4..6].copy_from_slice(&self.version.to_le_bytes());
        // 6..8 reserved zero bytes
        buf[8..16].copy_from_slice(&self.generation.to_le_bytes());
        buf[16..24].copy_from_slice(&self.prev_toc_offset.to_le_bytes());
        buf[24..32].copy_from_slice(&self.toc_offset.to_le_bytes());
        buf[32..40].copy_from_slice(&self.toc_len.to_le_bytes());
        buf[COMMIT_FOOTER_CHECKSUM_OFFSET..COMMIT_FOOTER_LEN]
            .copy_from_slice(&self.footer_checksum.to_le_bytes());
        buf
    }

    /// Decodes and validates a 48-byte [`CommitFooter`], verifying magic, version,
    /// `reserved == 0`, and the `xxHash3-64` checksum over bytes `0..40`.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < COMMIT_FOOTER_LEN {
            return Err(Error::UnexpectedEof {
                expected: COMMIT_FOOTER_LEN as u64,
                actual: bytes.len() as u64,
            });
        }
        if bytes.len() > COMMIT_FOOTER_LEN {
            return Err(Error::InvalidData("commit footer exceeds 48 bytes"));
        }

        if bytes[0..4] != COMMIT_FOOTER_MAGIC {
            return Err(Error::InvalidData("invalid commit footer magic bytes"));
        }

        let version = read_u16_le(bytes, 4)?;
        if version != COMMIT_FOOTER_VERSION {
            return Err(Error::InvalidData("unsupported commit footer version"));
        }

        let reserved = read_u16_le(bytes, 6)?;
        if reserved != 0 {
            return Err(Error::InvalidData(
                "commit footer reserved field must be zero",
            ));
        }

        let generation = read_u64_le(bytes, 8)?;
        let prev_toc_offset = read_u64_le(bytes, 16)?;
        let toc_offset = read_u64_le(bytes, 24)?;
        let toc_len = read_u64_le(bytes, 32)?;
        let footer_checksum = read_u64_le(bytes, COMMIT_FOOTER_CHECKSUM_OFFSET)?;

        verify_xxh3_64(&bytes[..COMMIT_FOOTER_CHECKSUM_OFFSET], footer_checksum)?;

        Ok(Self {
            version,
            generation,
            prev_toc_offset,
            toc_offset,
            toc_len,
            footer_checksum,
        })
    }
}

/// Semantic kind of a chunk stored in the CADF container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChunkKind {
    /// Global UTF-8 interned string pool (`1`).
    Strings,
    /// Document metadata chunk (`2`).
    Metadata,
    /// Core tables chunk (`3`).
    Tables,
    /// Space-scoped Tier 0 or Tier 1 spatial entity tile (`4`).
    SpatialTile,
    /// Packed Hilbert R-tree spatial index (`5`).
    SpatialIndex,
    /// Extension payload chunk (`6`).
    Extension,
    /// Binary large object chunk (`7`).
    Blob,
    /// Disposable cache chunk such as thumbnails or previews (`8`).
    DisposableCache,
    /// Tail Table of Contents chunk (`0xFFFF`).
    Toc,
    /// Forward-compatible unknown chunk kind.
    Unknown(u16),
}

impl ChunkKind {
    /// Converts this [`ChunkKind`] to its wire `u16` tag.
    #[must_use]
    pub const fn to_u16(self) -> u16 {
        match self {
            Self::Strings => 1,
            Self::Metadata => 2,
            Self::Tables => 3,
            Self::SpatialTile => 4,
            Self::SpatialIndex => 5,
            Self::Extension => 6,
            Self::Blob => 7,
            Self::DisposableCache => 8,
            Self::Toc => 0xFFFF,
            Self::Unknown(v) => v,
        }
    }

    /// Decodes a wire `u16` tag into a [`ChunkKind`].
    #[must_use]
    pub const fn from_u16(value: u16) -> Self {
        match value {
            1 => Self::Strings,
            2 => Self::Metadata,
            3 => Self::Tables,
            4 => Self::SpatialTile,
            5 => Self::SpatialIndex,
            6 => Self::Extension,
            7 => Self::Blob,
            8 => Self::DisposableCache,
            0xFFFF => Self::Toc,
            other => Self::Unknown(other),
        }
    }
}

/// Per-chunk bitflags stored in [`ChunkEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ChunkFlags(pub u32);

impl ChunkFlags {
    /// No chunk flags set.
    pub const NONE: Self = Self(0);
    /// Bit 0 (`0x0001`): disposable cache chunk excluded from canonical hashes and diffs.
    pub const DISPOSABLE: Self = Self(0x0001);

    /// Returns the raw `u32` bit representation.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Wraps raw bitflags.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if [`Self::DISPOSABLE`] is set.
    #[must_use]
    pub const fn is_disposable(self) -> bool {
        self.contains(Self::DISPOSABLE)
    }
}

/// Compression codec identifier stored in each chunk entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodecId {
    /// Uncompressed raw payload (`0`, v0.1 mandatory).
    Raw,
    /// Bijective ByteStreamSplit + `lz4_flex` block (`1`, v0.1 default).
    ByteStreamSplitLz4,
    /// Pcodec numeric compression (`2`, reserved in v0.1 for v0.2).
    Pcodec,
    /// Zstandard compression (`3`, reserved in v0.1 for v0.2).
    Zstd,
    /// Unknown future codec identifier.
    Unknown(u8),
}

impl CodecId {
    /// Converts this [`CodecId`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::ByteStreamSplitLz4 => 1,
            Self::Pcodec => 2,
            Self::Zstd => 3,
            Self::Unknown(v) => v,
        }
    }

    /// Decodes a wire `u8` tag into a [`CodecId`].
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Raw,
            1 => Self::ByteStreamSplitLz4,
            2 => Self::Pcodec,
            3 => Self::Zstd,
            other => Self::Unknown(other),
        }
    }
}

/// Extension declaration recorded in the container Tail TOC.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExtensionDecl {
    /// Local numeric extension identifier referenced by `extensions_required` and chunks.
    pub id: u16,
    /// Canonical UTF-8 extension name (e.g., `"cadf.ext.bim"`).
    pub name: String,
    /// Extension major version.
    pub version_major: u16,
    /// Extension minor version.
    pub version_minor: u16,
}

/// Directory entry for a single chunk in the container Tail TOC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChunkEntry {
    /// Unique non-duplicated chunk identifier within the container.
    pub chunk_id: u64,
    /// Semantic kind of the chunk.
    pub kind: ChunkKind,
    /// Chunk flags (e.g., [`ChunkFlags::DISPOSABLE`]).
    pub flags: ChunkFlags,
    /// Compression codec used for the chunk payload.
    pub codec_id: CodecId,
    /// Byte offset of the compressed chunk payload from the start of the file.
    pub offset: u64,
    /// On-disk compressed byte length.
    pub compressed_len: u64,
    /// Declared uncompressed byte length.
    pub uncompressed_len: u64,
    /// `xxHash3-64` checksum of the on-disk compressed chunk bytes.
    pub checksum: u64,
    /// Chunk IDs that this chunk depends on.
    pub dependencies: Vec<u64>,
}

/// Tail Table of Contents describing all chunks and declared extensions in a `.cadf` container.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Toc {
    /// All extensions present anywhere in the container.
    pub extensions_used: Vec<ExtensionDecl>,
    /// Subset of `extensions_used` IDs that a reader MUST support to open the container.
    pub extensions_required: Vec<u16>,
    /// All live chunk directory entries in the container.
    pub chunks: Vec<ChunkEntry>,
}

impl Toc {
    /// Encodes this [`Toc`] into its deterministic little-endian wire format.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let ext_used_len = u32::try_from(self.extensions_used.len())
            .map_err(|_| Error::CorruptToc("too many extensions_used"))?;
        let ext_req_len = u32::try_from(self.extensions_required.len())
            .map_err(|_| Error::CorruptToc("too many extensions_required"))?;
        let chunks_len =
            u32::try_from(self.chunks.len()).map_err(|_| Error::CorruptToc("too many chunks"))?;

        // Validate extensions_used uniqueness and extensions_required subset invariant before encoding.
        let mut declared_ids = BTreeSet::new();
        for ext in &self.extensions_used {
            if ext.name.is_empty() {
                return Err(Error::CorruptToc("extension name must not be empty"));
            }
            if !declared_ids.insert(ext.id) {
                return Err(Error::CorruptToc(
                    "duplicate extension id in extensions_used",
                ));
            }
        }
        let mut req_seen = BTreeSet::new();
        for &req_id in &self.extensions_required {
            if !declared_ids.contains(&req_id) {
                return Err(Error::CorruptToc(
                    "extensions_required references undeclared extension id",
                ));
            }
            if !req_seen.insert(req_id) {
                return Err(Error::CorruptToc(
                    "duplicate extension id in extensions_required",
                ));
            }
        }

        // Compute exact byte capacity to allocate once via try_reserve_exact.
        let mut total_bytes: usize = 4 + 2 + 2 + 4 + 4 + 4;
        for ext in &self.extensions_used {
            let name_len = u16::try_from(ext.name.len())
                .map_err(|_| Error::CorruptToc("extension name exceeds u16 length"))?;
            total_bytes = total_bytes
                .checked_add(8usize.saturating_add(usize::from(name_len)))
                .ok_or(Error::OutOfMemory {
                    requested: usize::MAX,
                })?;
        }
        total_bytes = total_bytes
            .checked_add(self.extensions_required.len().saturating_mul(2))
            .ok_or(Error::OutOfMemory {
                requested: usize::MAX,
            })?;
        for chunk in &self.chunks {
            let dep_bytes = chunk
                .dependencies
                .len()
                .checked_mul(8)
                .ok_or(Error::OutOfMemory {
                    requested: usize::MAX,
                })?;
            total_bytes = total_bytes
                .checked_add(52usize.saturating_add(dep_bytes))
                .ok_or(Error::OutOfMemory {
                    requested: usize::MAX,
                })?;
        }

        let mut out = try_vec_with_capacity::<u8>(total_bytes)?;
        out.extend_from_slice(&TOC_MAGIC);
        out.extend_from_slice(&TOC_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());

        out.extend_from_slice(&ext_used_len.to_le_bytes());
        for ext in &self.extensions_used {
            let name_len = u16::try_from(ext.name.len())
                .map_err(|_| Error::CorruptToc("extension name exceeds u16 length"))?;
            out.extend_from_slice(&ext.id.to_le_bytes());
            out.extend_from_slice(&ext.version_major.to_le_bytes());
            out.extend_from_slice(&ext.version_minor.to_le_bytes());
            out.extend_from_slice(&name_len.to_le_bytes());
            out.extend_from_slice(ext.name.as_bytes());
        }

        out.extend_from_slice(&ext_req_len.to_le_bytes());
        for &req_id in &self.extensions_required {
            out.extend_from_slice(&req_id.to_le_bytes());
        }

        out.extend_from_slice(&chunks_len.to_le_bytes());
        for chunk in &self.chunks {
            let dep_count = u32::try_from(chunk.dependencies.len())
                .map_err(|_| Error::CorruptToc("chunk dependency count exceeds u32"))?;
            out.extend_from_slice(&chunk.chunk_id.to_le_bytes());
            out.extend_from_slice(&chunk.kind.to_u16().to_le_bytes());
            out.push(chunk.codec_id.to_u8());
            out.push(0u8); // reserved
            out.extend_from_slice(&chunk.flags.bits().to_le_bytes());
            out.extend_from_slice(&chunk.offset.to_le_bytes());
            out.extend_from_slice(&chunk.compressed_len.to_le_bytes());
            out.extend_from_slice(&chunk.uncompressed_len.to_le_bytes());
            out.extend_from_slice(&chunk.checksum.to_le_bytes());
            out.extend_from_slice(&dep_count.to_le_bytes());
            for &dep in &chunk.dependencies {
                out.extend_from_slice(&dep.to_le_bytes());
            }
        }

        Ok(out)
    }

    /// Decodes a [`Toc`] while enforcing DoS limits, non-overlapping chunk ranges, unique chunk IDs,
    /// and the `extensions_required ⊆ extensions_used` invariant.
    pub fn decode(
        bytes: &[u8],
        file_len: u64,
        toc_offset: u64,
        limits: &Limits,
        budget: &mut WorkBudget,
    ) -> Result<Self> {
        let mut cursor = ByteCursor::new(bytes);

        let magic = cursor.read_exact_array::<4>()?;
        if magic != TOC_MAGIC {
            return Err(Error::CorruptToc("invalid TOC magic bytes"));
        }
        let toc_version = cursor.read_u16()?;
        if toc_version != TOC_VERSION {
            return Err(Error::CorruptToc("unsupported TOC schema version"));
        }
        let _reserved = cursor.read_u16()?;

        // Decode extensions_used
        let ext_used_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if ext_used_count > MAX_EXTENSIONS {
            return Err(Error::BudgetExceeded {
                resource: "extensions_used",
                limit: MAX_EXTENSIONS as u64,
                requested: ext_used_count as u64,
            });
        }
        budget.pay(ext_used_count as u64)?;
        let mut extensions_used = try_vec_with_capacity::<ExtensionDecl>(ext_used_count)?;
        let mut declared_ids = BTreeSet::new();

        for _ in 0..ext_used_count {
            let id = cursor.read_u16()?;
            let version_major = cursor.read_u16()?;
            let version_minor = cursor.read_u16()?;
            let name_len = usize::from(cursor.read_u16()?);
            if name_len == 0 {
                return Err(Error::CorruptToc("extension name must not be empty"));
            }
            budget.pay(name_len as u64)?;
            let name_bytes = cursor.read_slice(name_len)?;
            let name_str = core::str::from_utf8(name_bytes)
                .map_err(|_| Error::CorruptToc("extension name is not valid UTF-8"))?;
            let mut name = String::new();
            name.try_reserve_exact(name_str.len())
                .map_err(|_| Error::OutOfMemory {
                    requested: name_str.len(),
                })?;
            name.push_str(name_str);

            if !declared_ids.insert(id) {
                return Err(Error::CorruptToc(
                    "duplicate extension id in extensions_used",
                ));
            }
            extensions_used.push(ExtensionDecl {
                id,
                name,
                version_major,
                version_minor,
            });
        }

        // Decode extensions_required and verify strict subset of extensions_used
        let ext_req_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if ext_req_count > MAX_EXTENSIONS {
            return Err(Error::BudgetExceeded {
                resource: "extensions_required",
                limit: MAX_EXTENSIONS as u64,
                requested: ext_req_count as u64,
            });
        }
        budget.pay(ext_req_count as u64)?;
        let mut extensions_required = try_vec_with_capacity::<u16>(ext_req_count)?;
        let mut req_seen = BTreeSet::new();

        for _ in 0..ext_req_count {
            let req_id = cursor.read_u16()?;
            if !declared_ids.contains(&req_id) {
                return Err(Error::CorruptToc(
                    "extensions_required references undeclared extension id",
                ));
            }
            if !req_seen.insert(req_id) {
                return Err(Error::CorruptToc(
                    "duplicate extension id in extensions_required",
                ));
            }
            extensions_required.push(req_id);
        }

        // Decode chunks
        let chunks_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if chunks_count > limits.max_chunks {
            return Err(Error::BudgetExceeded {
                resource: "max_chunks",
                limit: limits.max_chunks as u64,
                requested: chunks_count as u64,
            });
        }
        budget.pay(chunks_count as u64)?;
        let mut chunks = try_vec_with_capacity::<ChunkEntry>(chunks_count)?;
        let mut seen_chunk_ids = BTreeSet::new();
        let mut ranges = try_vec_with_capacity::<(u64, u64)>(chunks_count)?;

        for _ in 0..chunks_count {
            let chunk_id = cursor.read_u64()?;
            if !seen_chunk_ids.insert(chunk_id) {
                return Err(Error::CorruptToc("duplicate chunk_id in TOC"));
            }
            let kind = ChunkKind::from_u16(cursor.read_u16()?);
            let codec_id = CodecId::from_u8(cursor.read_u8()?);
            let _reserved_byte = cursor.read_u8()?;
            let flags = ChunkFlags::from_bits(cursor.read_u32()?);
            let offset = cursor.read_u64()?;
            let compressed_len = cursor.read_u64()?;
            let uncompressed_len = cursor.read_u64()?;
            let checksum = cursor.read_u64()?;

            if compressed_len > limits.max_chunk_compressed_len {
                return Err(Error::BudgetExceeded {
                    resource: "chunk_compressed_len",
                    limit: limits.max_chunk_compressed_len,
                    requested: compressed_len,
                });
            }
            if uncompressed_len > limits.max_chunk_uncompressed_len {
                return Err(Error::BudgetExceeded {
                    resource: "chunk_uncompressed_len",
                    limit: limits.max_chunk_uncompressed_len,
                    requested: uncompressed_len,
                });
            }

            if offset < SUPERBLOCK_TOTAL_LEN as u64 {
                return Err(Error::CorruptToc("chunk range overlaps 8 KiB superblock"));
            }
            let end = checked_add_u64(offset, compressed_len)?;
            if end > toc_offset || end > file_len {
                return Err(Error::CorruptToc(
                    "chunk range overlaps TOC or exceeds container length",
                ));
            }
            ranges.push((offset, end));

            let dep_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
            if dep_count > MAX_CHUNK_DEPENDENCIES {
                return Err(Error::BudgetExceeded {
                    resource: "chunk_dependencies",
                    limit: MAX_CHUNK_DEPENDENCIES as u64,
                    requested: dep_count as u64,
                });
            }
            budget.pay(dep_count as u64)?;
            let mut dependencies = try_vec_with_capacity::<u64>(dep_count)?;
            for _ in 0..dep_count {
                dependencies.push(cursor.read_u64()?);
            }

            chunks.push(ChunkEntry {
                chunk_id,
                kind,
                flags,
                codec_id,
                offset,
                compressed_len,
                uncompressed_len,
                checksum,
                dependencies,
            });
        }

        if cursor.remaining() != 0 {
            return Err(Error::CorruptToc("unexpected trailing bytes in TOC"));
        }

        // Verify non-overlapping chunk byte ranges.
        ranges.sort_unstable_by_key(|&(start, end)| (start, end));
        for pair in ranges.windows(2) {
            let prev_end = pair[0].1;
            let next_start = pair[1].0;
            if next_start < prev_end {
                return Err(Error::CorruptToc("overlapping chunk byte ranges in TOC"));
            }
        }

        Ok(Self {
            extensions_used,
            extensions_required,
            chunks,
        })
    }
}

/// Random-access byte source abstraction shared across desktop files, memory slices, and WASM hosts.
pub trait ChunkSource {
    /// Returns the total byte length of the underlying container.
    fn len(&self) -> Result<u64>;

    /// Returns `true` if the container source has zero bytes.
    fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Reads exactly `buf.len()` bytes starting at byte `offset`.
    fn read_range(&self, offset: u64, buf: &mut [u8]) -> Result<()>;
}

/// In-memory [`ChunkSource`] backed by a borrowed byte slice (`no_std` + WASM compatible).
#[derive(Debug, Clone, Copy)]
pub struct SliceSource<'a> {
    data: &'a [u8],
}

impl<'a> SliceSource<'a> {
    /// Wraps a byte slice as a [`ChunkSource`].
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    /// Returns the underlying byte slice.
    #[must_use]
    pub const fn as_slice(&self) -> &'a [u8] {
        self.data
    }
}

impl ChunkSource for SliceSource<'_> {
    fn len(&self) -> Result<u64> {
        Ok(self.data.len() as u64)
    }

    fn read_range(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        let total = self.data.len() as u64;
        let end = checked_add_u64(offset, buf.len() as u64)?;
        if end > total {
            return Err(Error::UnexpectedEof {
                expected: end,
                actual: total,
            });
        }
        let start_idx = try_u64_to_usize(offset)?;
        let end_idx = try_u64_to_usize(end)?;
        buf.copy_from_slice(&self.data[start_idx..end_idx]);
        Ok(())
    }
}

/// Standard-library file-backed [`ChunkSource`] using safe positioned reads (`pread` on Unix, `seek_read` on Windows).
#[cfg(feature = "std")]
#[derive(Debug)]
pub struct FileSource {
    #[cfg(any(unix, windows))]
    file: std::fs::File,
    #[cfg(not(any(unix, windows)))]
    file: std::sync::Mutex<std::fs::File>,
}

#[cfg(feature = "std")]
impl FileSource {
    /// Opens a file at `path` in read-only mode.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let file = std::fs::File::open(path)?;
        Ok(Self::from_file(file))
    }

    /// Wraps an already-open [`std::fs::File`].
    #[must_use]
    pub fn from_file(file: std::fs::File) -> Self {
        #[cfg(any(unix, windows))]
        {
            Self { file }
        }
        #[cfg(not(any(unix, windows)))]
        {
            Self {
                file: std::sync::Mutex::new(file),
            }
        }
    }
}

#[cfg(feature = "std")]
impl ChunkSource for FileSource {
    fn len(&self) -> Result<u64> {
        #[cfg(any(unix, windows))]
        {
            Ok(self.file.metadata()?.len())
        }
        #[cfg(not(any(unix, windows)))]
        {
            let guard = self
                .file
                .lock()
                .map_err(|_| Error::InvalidData("file mutex poisoned"))?;
            Ok(guard.metadata()?.len())
        }
    }

    fn read_range(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileExt;
            let total = self.file.metadata()?.len();
            let end = checked_add_u64(offset, buf.len() as u64)?;
            if end > total {
                return Err(Error::UnexpectedEof {
                    expected: end,
                    actual: total,
                });
            }
            self.file.read_exact_at(buf, offset)?;
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileExt;
            let total = self.file.metadata()?.len();
            let end = checked_add_u64(offset, buf.len() as u64)?;
            if end > total {
                return Err(Error::UnexpectedEof {
                    expected: end,
                    actual: total,
                });
            }
            let mut pos = offset;
            let mut written = 0usize;
            while written < buf.len() {
                let n = self.file.seek_read(&mut buf[written..], pos)?;
                if n == 0 {
                    return Err(Error::UnexpectedEof {
                        expected: end,
                        actual: pos,
                    });
                }
                written += n;
                pos = checked_add_u64(pos, n as u64)?;
            }
            Ok(())
        }
        #[cfg(not(any(unix, windows)))]
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut guard = self
                .file
                .lock()
                .map_err(|_| Error::InvalidData("file mutex poisoned"))?;
            let total = guard.metadata()?.len();
            let end = checked_add_u64(offset, buf.len() as u64)?;
            if end > total {
                return Err(Error::UnexpectedEof {
                    expected: end,
                    actual: total,
                });
            }
            guard.seek(SeekFrom::Start(offset))?;
            guard.read_exact(buf)?;
            Ok(())
        }
    }
}

/// O(1)-open CADF container reader enforcing superblock recovery, TOC verification,
/// required-extension gating, TOCTOU length stability, and layered DoS budgets.
#[derive(Debug)]
pub struct ContainerReader<S: ChunkSource> {
    source: S,
    initial_file_len: u64,
    superblock: SuperblockSlot,
    toc: Toc,
    chunk_index: BTreeMap<u64, usize>,
    limits: Limits,
    work_budget: WorkBudget,
    hydrated_bytes: u64,
}

impl<S: ChunkSource> ContainerReader<S> {
    /// Opens a CADF container from `source` in O(1) by reading only the 8 KiB dual-slot superblock
    /// and the Tail TOC chunk.
    ///
    /// Fails closed immediately if any entry in `toc.extensions_required` is not present in
    /// `supported_extensions`.
    pub fn open(source: S, limits: Limits, supported_extensions: &[&str]) -> Result<Self> {
        let mut work_budget = WorkBudget::new(limits.max_work_units);
        let initial_file_len = source.len()?;

        if initial_file_len > limits.max_file_size {
            return Err(Error::BudgetExceeded {
                resource: "file_size",
                limit: limits.max_file_size,
                requested: initial_file_len,
            });
        }
        if initial_file_len < SUPERBLOCK_TOTAL_LEN as u64 {
            return Err(Error::UnexpectedEof {
                expected: SUPERBLOCK_TOTAL_LEN as u64,
                actual: initial_file_len,
            });
        }

        // Read strictly the leading 8 KiB dual-slot superblock.
        work_budget.pay(SUPERBLOCK_TOTAL_LEN as u64)?;
        let mut header_buf = [0u8; SUPERBLOCK_TOTAL_LEN];
        source.read_range(0, &mut header_buf)?;
        let superblock = select_active_superblock(&header_buf)?;

        // Bound and read the Tail TOC payload.
        if superblock.toc_len > limits.max_chunk_compressed_len {
            return Err(Error::BudgetExceeded {
                resource: "toc_len",
                limit: limits.max_chunk_compressed_len,
                requested: superblock.toc_len,
            });
        }
        let toc_end = checked_add_u64(superblock.toc_offset, superblock.toc_len)?;
        if toc_end > initial_file_len {
            return Err(Error::UnexpectedEof {
                expected: toc_end,
                actual: initial_file_len,
            });
        }

        work_budget.pay(superblock.toc_len)?;
        let toc_len_usize = try_u64_to_usize(superblock.toc_len)?;
        let mut toc_buf = try_alloc_zeroed_bytes(toc_len_usize)?;
        source.read_range(superblock.toc_offset, &mut toc_buf)?;

        // TOCTOU check after reading header and TOC.
        let current_len = source.len()?;
        if current_len != initial_file_len {
            return Err(Error::ToctouMismatch {
                initial_len: initial_file_len,
                current_len,
            });
        }

        verify_xxh3_64(&toc_buf, superblock.toc_checksum)?;
        let toc = Toc::decode(
            &toc_buf,
            initial_file_len,
            superblock.toc_offset,
            &limits,
            &mut work_budget,
        )?;

        // Upfront O(1) capability gating on required extensions.
        for &req_id in &toc.extensions_required {
            let decl = toc
                .extensions_used
                .iter()
                .find(|ext| ext.id == req_id)
                .ok_or(Error::CorruptToc(
                    "extensions_required references undeclared extension id",
                ))?;
            if !supported_extensions
                .iter()
                .any(|&supported| supported == decl.name)
            {
                return Err(Error::UnsupportedRequiredExtension {
                    id: decl.id,
                    name: decl.name.clone(),
                });
            }
        }

        let mut chunk_index = BTreeMap::new();
        for (idx, entry) in toc.chunks.iter().enumerate() {
            chunk_index.insert(entry.chunk_id, idx);
        }

        Ok(Self {
            source,
            initial_file_len,
            superblock,
            toc,
            chunk_index,
            limits,
            work_budget,
            hydrated_bytes: 0,
        })
    }

    /// Returns the active [`SuperblockSlot`] selected during open.
    #[must_use]
    pub const fn superblock(&self) -> &SuperblockSlot {
        &self.superblock
    }

    /// Returns the verified container [`Toc`].
    #[must_use]
    pub const fn toc(&self) -> &Toc {
        &self.toc
    }

    /// Returns the container byte length recorded at open time.
    #[must_use]
    pub const fn file_len(&self) -> u64 {
        self.initial_file_len
    }

    /// Returns the active [`Limits`] for this reader.
    #[must_use]
    pub const fn limits(&self) -> &Limits {
        &self.limits
    }

    /// Returns the cumulative number of chunk bytes hydrated through this reader.
    #[must_use]
    pub const fn hydrated_bytes(&self) -> u64 {
        self.hydrated_bytes
    }

    /// Returns the current [`WorkBudget`] state.
    #[must_use]
    pub const fn work_budget(&self) -> &WorkBudget {
        &self.work_budget
    }

    /// Looks up a [`ChunkEntry`] by `chunk_id`.
    #[must_use]
    pub fn chunk_entry(&self, chunk_id: u64) -> Option<&ChunkEntry> {
        let &idx = self.chunk_index.get(&chunk_id)?;
        self.toc.chunks.get(idx)
    }

    /// Reads the raw on-disk bytes for `chunk_id`, verifying TOCTOU length stability,
    /// `xxHash3-64` checksum, cumulative hydration budget, and CPU work budget.
    pub fn read_raw_chunk(&mut self, chunk_id: u64) -> Result<Vec<u8>> {
        let current_len = self.source.len()?;
        if current_len != self.initial_file_len {
            return Err(Error::ToctouMismatch {
                initial_len: self.initial_file_len,
                current_len,
            });
        }

        let &idx = self
            .chunk_index
            .get(&chunk_id)
            .ok_or(Error::ChunkNotFound(chunk_id))?;
        let entry = self
            .toc
            .chunks
            .get(idx)
            .ok_or(Error::ChunkNotFound(chunk_id))?;

        let offset = entry.offset;
        let compressed_len = entry.compressed_len;
        let expected_checksum = entry.checksum;

        if compressed_len > self.limits.max_chunk_compressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_compressed_len",
                limit: self.limits.max_chunk_compressed_len,
                requested: compressed_len,
            });
        }

        let next_hydrated = checked_add_u64(self.hydrated_bytes, compressed_len)?;
        if next_hydrated > self.limits.max_hydrated_bytes {
            return Err(Error::BudgetExceeded {
                resource: "hydrated_bytes",
                limit: self.limits.max_hydrated_bytes,
                requested: next_hydrated,
            });
        }

        self.work_budget.pay(compressed_len.max(1))?;
        self.hydrated_bytes = next_hydrated;

        let len_usize = try_u64_to_usize(compressed_len)?;
        let mut buf = try_alloc_zeroed_bytes(len_usize)?;
        self.source.read_range(offset, &mut buf)?;

        let after_len = self.source.len()?;
        if after_len != self.initial_file_len {
            return Err(Error::ToctouMismatch {
                initial_len: self.initial_file_len,
                current_len: after_len,
            });
        }

        verify_xxh3_64(&buf, expected_checksum)?;
        Ok(buf)
    }

    /// Reads and decodes the payload for `chunk_id`, verifying checksums, TOCTOU stability,
    /// decompression bomb bounds, cumulative hydration budget, and CPU work budget.
    pub fn read_decoded_chunk(&mut self, chunk_id: u64) -> Result<Vec<u8>> {
        let (codec_id, compressed_len, uncompressed_len) = {
            let entry = self
                .chunk_entry(chunk_id)
                .ok_or(Error::ChunkNotFound(chunk_id))?;
            (entry.codec_id, entry.compressed_len, entry.uncompressed_len)
        };

        if uncompressed_len > self.limits.max_chunk_uncompressed_len {
            return Err(Error::BudgetExceeded {
                resource: "chunk_uncompressed_len",
                limit: self.limits.max_chunk_uncompressed_len,
                requested: uncompressed_len,
            });
        }

        // Ensure cumulative hydrated bytes also accounts for expanded payload size.
        let extra_uncompressed = uncompressed_len.saturating_sub(compressed_len);
        let projected_total = checked_add_u64(
            checked_add_u64(self.hydrated_bytes, compressed_len)?,
            extra_uncompressed,
        )?;
        if projected_total > self.limits.max_hydrated_bytes {
            return Err(Error::BudgetExceeded {
                resource: "hydrated_bytes",
                limit: self.limits.max_hydrated_bytes,
                requested: projected_total,
            });
        }

        let raw = self.read_raw_chunk(chunk_id)?;
        let decoded = crate::codec::decode_chunk_payload(
            codec_id,
            &raw,
            uncompressed_len,
            &self.limits,
            &mut self.work_budget,
        )?;
        self.hydrated_bytes = checked_add_u64(self.hydrated_bytes, extra_uncompressed)?;
        Ok(decoded)
    }

    /// Returns a shared reference to the underlying [`ChunkSource`].
    #[must_use]
    pub const fn source(&self) -> &S {
        &self.source
    }

    /// Consumes the reader and returns the underlying [`ChunkSource`].
    #[must_use]
    pub fn into_source(self) -> S {
        self.source
    }
}

/// Zero-panic little-endian byte cursor for decoding TOC payloads.
struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or(Error::UnexpectedEof {
            expected: u64::MAX,
            actual: self.data.len() as u64,
        })?;
        if end > self.data.len() {
            return Err(Error::UnexpectedEof {
                expected: end as u64,
                actual: self.data.len() as u64,
            });
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_exact_array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let slice = self.read_slice(N)?;
        slice.try_into().map_err(|_| Error::UnexpectedEof {
            expected: N as u64,
            actual: slice.len() as u64,
        })
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_exact_array::<1>()?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read_exact_array::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_exact_array::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_exact_array::<8>()?))
    }
}

fn read_u16_le(buf: &[u8], offset: usize) -> Result<u16> {
    let end = offset.checked_add(2).ok_or(Error::UnexpectedEof {
        expected: u64::MAX,
        actual: buf.len() as u64,
    })?;
    let slice = buf.get(offset..end).ok_or(Error::UnexpectedEof {
        expected: end as u64,
        actual: buf.len() as u64,
    })?;
    let arr: [u8; 2] = slice
        .try_into()
        .map_err(|_| Error::InvalidData("failed to read u16"))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32> {
    let end = offset.checked_add(4).ok_or(Error::UnexpectedEof {
        expected: u64::MAX,
        actual: buf.len() as u64,
    })?;
    let slice = buf.get(offset..end).ok_or(Error::UnexpectedEof {
        expected: end as u64,
        actual: buf.len() as u64,
    })?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| Error::InvalidData("failed to read u32"))?;
    Ok(u32::from_le_bytes(arr))
}

fn read_u64_le(buf: &[u8], offset: usize) -> Result<u64> {
    let end = offset.checked_add(8).ok_or(Error::UnexpectedEof {
        expected: u64::MAX,
        actual: buf.len() as u64,
    })?;
    let slice = buf.get(offset..end).ok_or(Error::UnexpectedEof {
        expected: end as u64,
        actual: buf.len() as u64,
    })?;
    let arr: [u8; 8] = slice
        .try_into()
        .map_err(|_| Error::InvalidData("failed to read u64"))?;
    Ok(u64::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use core::cell::Cell;

    use super::*;
    use crate::limits::{checked_mul_bounded, checked_mul_usize};

    /// Builds a valid `.cadf` container byte buffer with optional dual superblock slots.
    fn build_container(
        chunks_data: &[(u64, ChunkKind, ChunkFlags, CodecId, &[u8])],
        extensions_used: Vec<ExtensionDecl>,
        extensions_required: Vec<u16>,
        slot_a_gen: Option<u64>,
        slot_b_gen: Option<u64>,
    ) -> Vec<u8> {
        let mut body = Vec::new();
        let mut entries = Vec::new();

        for &(chunk_id, kind, flags, codec_id, payload) in chunks_data {
            let offset = SUPERBLOCK_TOTAL_LEN as u64 + body.len() as u64;
            body.extend_from_slice(payload);
            entries.push(ChunkEntry {
                chunk_id,
                kind,
                flags,
                codec_id,
                offset,
                compressed_len: payload.len() as u64,
                uncompressed_len: payload.len() as u64,
                checksum: xxh3_64(payload),
                dependencies: Vec::new(),
            });
        }

        let toc = Toc {
            extensions_used,
            extensions_required,
            chunks: entries,
        };
        let toc_bytes = toc.encode().expect("TOC should encode");
        let toc_offset = SUPERBLOCK_TOTAL_LEN as u64 + body.len() as u64;
        let toc_len = toc_bytes.len() as u64;
        let toc_checksum = xxh3_64(&toc_bytes);

        let slot_a = slot_a_gen.map(|gen| {
            SuperblockSlot::new(
                gen,
                toc_offset,
                toc_len,
                toc_checksum,
                SuperblockFlags::COMPACT_CANONICAL,
                0,
            )
        });
        let slot_b = slot_b_gen.map(|gen| {
            SuperblockSlot::new(
                gen,
                toc_offset,
                toc_len,
                toc_checksum,
                SuperblockFlags::NONE,
                0,
            )
        });

        let header = encode_dual_superblock(slot_a.as_ref(), slot_b.as_ref());
        let mut file = Vec::with_capacity(SUPERBLOCK_TOTAL_LEN + body.len() + toc_bytes.len());
        file.extend_from_slice(&header);
        file.extend_from_slice(&body);
        file.extend_from_slice(&toc_bytes);
        file
    }

    #[test]
    fn torn_slot_b_falls_back_to_slot_a() {
        let mut file = build_container(
            &[(
                1,
                ChunkKind::Metadata,
                ChunkFlags::NONE,
                CodecId::Raw,
                b"meta",
            )],
            vec![],
            vec![],
            Some(5),
            Some(6),
        );
        // Corrupt Slot B (flip a byte in the middle of Slot B).
        file[SUPERBLOCK_SLOT_LEN + 20] ^= 0xFF;

        let mut reader = ContainerReader::open(SliceSource::new(&file), Limits::default(), &[])
            .expect("should fall back to Slot A");
        assert_eq!(reader.superblock().generation, 5);
        assert_eq!(reader.read_raw_chunk(1).expect("chunk 1"), b"meta");
    }

    #[test]
    fn torn_slot_a_falls_back_to_slot_b() {
        let mut file = build_container(
            &[(
                1,
                ChunkKind::Metadata,
                ChunkFlags::NONE,
                CodecId::Raw,
                b"meta",
            )],
            vec![],
            vec![],
            Some(5),
            Some(6),
        );
        // Corrupt Slot A.
        file[12] ^= 0xAA;

        let reader = ContainerReader::open(SliceSource::new(&file), Limits::default(), &[])
            .expect("should fall back to Slot B");
        assert_eq!(reader.superblock().generation, 6);
    }

    #[test]
    fn both_slots_corrupted_returns_corrupt_superblock() {
        let mut file = build_container(
            &[(
                1,
                ChunkKind::Metadata,
                ChunkFlags::NONE,
                CodecId::Raw,
                b"meta",
            )],
            vec![],
            vec![],
            Some(1),
            Some(2),
        );
        file[10] ^= 0x01;
        file[SUPERBLOCK_SLOT_LEN + 10] ^= 0x01;

        let err = ContainerReader::open(SliceSource::new(&file), Limits::default(), &[])
            .expect_err("both corrupt slots must fail");
        assert!(matches!(err, Error::CorruptSuperblock(_)));
    }

    #[test]
    fn embedded_cadf_magic_in_payload_cannot_hijack_superblock_or_toc() {
        // Construct a fake 4 KiB superblock with generation = 9999 and embed it inside a chunk payload.
        let fake_toc = b"CTOCfake";
        let fake_slot = SuperblockSlot::new(
            9999,
            SUPERBLOCK_TOTAL_LEN as u64,
            fake_toc.len() as u64,
            xxh3_64(fake_toc),
            SuperblockFlags::COMPACT_CANONICAL,
            0,
        );
        let mut evil_payload = Vec::new();
        evil_payload.extend_from_slice(&fake_slot.to_bytes());
        evil_payload.extend_from_slice(b"CADF_EMBEDDED_MAGIC_CADF");

        let mut file = build_container(
            &[(
                42,
                ChunkKind::SpatialTile,
                ChunkFlags::NONE,
                CodecId::Raw,
                &evil_payload,
            )],
            vec![],
            vec![],
            Some(1),
            None,
        );

        // Normal open selects real Slot A (generation 1), ignoring embedded fake superblock.
        let mut reader = ContainerReader::open(SliceSource::new(&file), Limits::default(), &[])
            .expect("valid container should open");
        assert_eq!(reader.superblock().generation, 1);
        assert_eq!(reader.read_raw_chunk(42).expect("chunk 42"), evil_payload);

        // Even if real superblock Slot A is corrupted, reader MUST NOT scan forward/backward
        // to the embedded fake superblock inside the payload.
        file[8] ^= 0xFF;
        let err = ContainerReader::open(SliceSource::new(&file), Limits::default(), &[])
            .expect_err("corrupt superblock must not scan into payload");
        assert!(matches!(err, Error::CorruptSuperblock(_)));
    }

    #[test]
    fn unknown_required_extension_fails_closed_in_o1_on_open() {
        /// Tracking source that asserts no data-chunk byte range is ever read during open.
        #[derive(Debug)]
        struct TrackingSource<'a> {
            data: &'a [u8],
            max_chunk_end: u64,
            read_body_chunk: Cell<bool>,
        }

        impl ChunkSource for TrackingSource<'_> {
            fn len(&self) -> Result<u64> {
                Ok(self.data.len() as u64)
            }

            fn read_range(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
                if offset >= SUPERBLOCK_TOTAL_LEN as u64 && offset < self.max_chunk_end {
                    self.read_body_chunk.set(true);
                }
                SliceSource::new(self.data).read_range(offset, buf)
            }
        }

        let payload = vec![0xABu8; 4096];
        let file = build_container(
            &[(
                10,
                ChunkKind::SpatialTile,
                ChunkFlags::NONE,
                CodecId::Raw,
                &payload,
            )],
            vec![ExtensionDecl {
                id: 7,
                name: String::from("cadf.ext.parametric_v2"),
                version_major: 1,
                version_minor: 0,
            }],
            vec![7],
            Some(1),
            None,
        );

        let tracker = TrackingSource {
            data: &file,
            max_chunk_end: SUPERBLOCK_TOTAL_LEN as u64 + payload.len() as u64,
            read_body_chunk: Cell::new(false),
        };

        let err = ContainerReader::open(tracker, Limits::default(), &["cadf.ext.other"])
            .expect_err("unknown required extension must fail closed");
        assert!(matches!(
            err,
            Error::UnsupportedRequiredExtension { id: 7, ref name } if name == "cadf.ext.parametric_v2"
        ));

        // Opening with the required extension listed succeeds and still does not read chunk bodies.
        let tracker_ok = TrackingSource {
            data: &file,
            max_chunk_end: SUPERBLOCK_TOTAL_LEN as u64 + payload.len() as u64,
            read_body_chunk: Cell::new(false),
        };
        let reader =
            ContainerReader::open(tracker_ok, Limits::default(), &["cadf.ext.parametric_v2"])
                .expect("supported required extension should open");
        assert!(!reader.into_source().read_body_chunk.get());
    }

    #[test]
    fn required_extension_referencing_undeclared_id_fails_corrupt_toc() {
        // Hand-craft a raw TOC where extensions_used is empty but extensions_required has [99].
        let mut raw_toc = Vec::new();
        raw_toc.extend_from_slice(&TOC_MAGIC);
        raw_toc.extend_from_slice(&TOC_VERSION.to_le_bytes());
        raw_toc.extend_from_slice(&0u16.to_le_bytes());
        raw_toc.extend_from_slice(&0u32.to_le_bytes()); // extensions_used = 0
        raw_toc.extend_from_slice(&1u32.to_le_bytes()); // extensions_required = 1
        raw_toc.extend_from_slice(&99u16.to_le_bytes()); // undeclared id 99
        raw_toc.extend_from_slice(&0u32.to_le_bytes()); // chunks = 0

        let toc_offset = SUPERBLOCK_TOTAL_LEN as u64;
        let slot_a = SuperblockSlot::new(
            1,
            toc_offset,
            raw_toc.len() as u64,
            xxh3_64(&raw_toc),
            SuperblockFlags::COMPACT_CANONICAL,
            0,
        );
        let mut file = Vec::new();
        file.extend_from_slice(&encode_dual_superblock(Some(&slot_a), None));
        file.extend_from_slice(&raw_toc);

        let err = ContainerReader::open(SliceSource::new(&file), Limits::default(), &[])
            .expect_err("undeclared required extension must return CorruptToc");
        assert!(matches!(err, Error::CorruptToc(_)));
    }

    #[test]
    fn toctou_source_length_change_returns_toctou_mismatch() {
        struct MutatingLenSource {
            data: Vec<u8>,
            reported_len: Cell<u64>,
        }

        impl ChunkSource for MutatingLenSource {
            fn len(&self) -> Result<u64> {
                Ok(self.reported_len.get())
            }

            fn read_range(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
                SliceSource::new(&self.data).read_range(offset, buf)
            }
        }

        let file = build_container(
            &[(1, ChunkKind::Blob, ChunkFlags::NONE, CodecId::Raw, b"hello")],
            vec![],
            vec![],
            Some(1),
            None,
        );
        let initial_len = file.len() as u64;
        let source = MutatingLenSource {
            data: file,
            reported_len: Cell::new(initial_len),
        };

        let mut reader = ContainerReader::open(source, Limits::default(), &[])
            .expect("initial open should succeed");
        // Simulate external truncation/extension between open and chunk read.
        reader.source.reported_len.set(initial_len + 16);

        let err = reader
            .read_raw_chunk(1)
            .expect_err("TOCTOU length change must fail");
        assert!(matches!(
            err,
            Error::ToctouMismatch {
                initial_len: init,
                current_len
            } if init == initial_len && current_len == initial_len + 16
        ));
    }

    #[test]
    fn dos_guards_enforce_file_chunk_hydration_work_overflow_and_truncation() {
        let payload = vec![0x5Au8; 512];
        let file = build_container(
            &[(1, ChunkKind::Blob, ChunkFlags::NONE, CodecId::Raw, &payload)],
            vec![],
            vec![],
            Some(1),
            None,
        );

        // 1. File size cap
        let lim = Limits {
            max_file_size: (file.len() - 1) as u64,
            ..Limits::default()
        };
        assert!(matches!(
            ContainerReader::open(SliceSource::new(&file), lim, &[]),
            Err(Error::BudgetExceeded {
                resource: "file_size",
                ..
            })
        ));

        // 2. Chunk compressed size cap
        let lim = Limits {
            max_chunk_compressed_len: 256,
            ..Limits::default()
        };
        assert!(matches!(
            ContainerReader::open(SliceSource::new(&file), lim, &[]),
            Err(Error::BudgetExceeded {
                resource: "chunk_compressed_len",
                ..
            })
        ));

        // 3. Repeated-reference hydration cap
        let lim = Limits {
            max_hydrated_bytes: 1024,
            ..Limits::default()
        };
        let mut reader = ContainerReader::open(SliceSource::new(&file), lim, &[])
            .expect("open within hydration cap");
        assert_eq!(reader.read_raw_chunk(1).expect("read 1").len(), 512);
        assert_eq!(reader.read_raw_chunk(1).expect("read 2").len(), 512);
        assert!(matches!(
            reader.read_raw_chunk(1),
            Err(Error::BudgetExceeded {
                resource: "hydrated_bytes",
                ..
            })
        ));

        // 4. CPU work cap
        let lim = Limits {
            max_work_units: 4096, // smaller than 8 KiB superblock read cost
            ..Limits::default()
        };
        assert!(matches!(
            ContainerReader::open(SliceSource::new(&file), lim, &[]),
            Err(Error::BudgetExceeded {
                resource: "work_units",
                ..
            })
        ));

        // 5. 32-bit multiplication overflow
        assert!(matches!(
            checked_mul_bounded(1 << 20, 1 << 13, u32::MAX as u64),
            Err(Error::BudgetExceeded {
                resource: "address_mul_overflow",
                ..
            })
        ));
        assert!(matches!(
            checked_mul_usize(usize::MAX, 2),
            Err(Error::BudgetExceeded {
                resource: "usize_mul_overflow",
                ..
            })
        ));

        // 6. Truncated inputs (header truncation and TOC truncation)
        assert!(matches!(
            ContainerReader::open(SliceSource::new(&file[..100]), Limits::default(), &[]),
            Err(Error::UnexpectedEof { .. })
        ));
        assert!(matches!(
            ContainerReader::open(
                SliceSource::new(&file[..file.len() - 4]),
                Limits::default(),
                &[]
            ),
            Err(Error::UnexpectedEof { .. })
        ));
    }

    #[test]
    fn toc_rejects_duplicate_chunk_ids_and_overlapping_ranges() {
        // Overlapping ranges: chunk 1 [8192..8202), chunk 2 [8200..8210)
        let toc = Toc {
            extensions_used: vec![],
            extensions_required: vec![],
            chunks: vec![
                ChunkEntry {
                    chunk_id: 1,
                    kind: ChunkKind::Blob,
                    flags: ChunkFlags::NONE,
                    codec_id: CodecId::Raw,
                    offset: SUPERBLOCK_TOTAL_LEN as u64,
                    compressed_len: 10,
                    uncompressed_len: 10,
                    checksum: 0,
                    dependencies: vec![],
                },
                ChunkEntry {
                    chunk_id: 2,
                    kind: ChunkKind::Blob,
                    flags: ChunkFlags::NONE,
                    codec_id: CodecId::Raw,
                    offset: SUPERBLOCK_TOTAL_LEN as u64 + 8,
                    compressed_len: 10,
                    uncompressed_len: 10,
                    checksum: 0,
                    dependencies: vec![],
                },
            ],
        };
        let encoded = toc.encode().expect("encode");
        let mut budget = WorkBudget::new(100_000);
        let err = Toc::decode(
            &encoded,
            SUPERBLOCK_TOTAL_LEN as u64 + 100 + encoded.len() as u64,
            SUPERBLOCK_TOTAL_LEN as u64 + 100,
            &Limits::default(),
            &mut budget,
        )
        .expect_err("overlapping chunks must fail");
        assert!(matches!(err, Error::CorruptToc(_)));

        // Duplicate chunk IDs
        let dup_toc = Toc {
            extensions_used: vec![],
            extensions_required: vec![],
            chunks: vec![
                ChunkEntry {
                    chunk_id: 7,
                    kind: ChunkKind::Blob,
                    flags: ChunkFlags::NONE,
                    codec_id: CodecId::Raw,
                    offset: SUPERBLOCK_TOTAL_LEN as u64,
                    compressed_len: 4,
                    uncompressed_len: 4,
                    checksum: 0,
                    dependencies: vec![],
                },
                ChunkEntry {
                    chunk_id: 7,
                    kind: ChunkKind::Blob,
                    flags: ChunkFlags::NONE,
                    codec_id: CodecId::Raw,
                    offset: SUPERBLOCK_TOTAL_LEN as u64 + 4,
                    compressed_len: 4,
                    uncompressed_len: 4,
                    checksum: 0,
                    dependencies: vec![],
                },
            ],
        };
        let dup_encoded = dup_toc.encode().expect("encode");
        let err = Toc::decode(
            &dup_encoded,
            SUPERBLOCK_TOTAL_LEN as u64 + 100 + dup_encoded.len() as u64,
            SUPERBLOCK_TOTAL_LEN as u64 + 100,
            &Limits::default(),
            &mut budget,
        )
        .expect_err("duplicate chunk_id must fail");
        assert!(matches!(err, Error::CorruptToc(_)));
    }

    #[cfg(feature = "std")]
    #[test]
    fn file_source_reads_container_via_positioned_io() {
        let payload = b"cadf-file-source-payload";
        let bytes = build_container(
            &[(
                99,
                ChunkKind::Strings,
                ChunkFlags::NONE,
                CodecId::Raw,
                payload,
            )],
            vec![],
            vec![],
            Some(1),
            None,
        );
        let path =
            std::env::temp_dir().join(format!("cadf_test_file_source_{}.cadf", std::process::id()));
        std::fs::write(&path, &bytes).expect("write temp file");

        let source = FileSource::open(&path).expect("open FileSource");
        let mut reader = ContainerReader::open(source, Limits::default(), &[])
            .expect("open container from FileSource");
        assert_eq!(reader.read_raw_chunk(99).expect("read chunk 99"), payload);

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn commit_footer_roundtrip_and_validation() {
        let footer = CommitFooter::new(7, 8192, 16384, 512);
        assert_eq!(footer.version, COMMIT_FOOTER_VERSION);
        assert_eq!(footer.generation, 7);
        assert_eq!(footer.prev_toc_offset, 8192);
        assert_eq!(footer.toc_offset, 16384);
        assert_eq!(footer.toc_len, 512);

        let bytes = footer.to_bytes();
        assert_eq!(bytes.len(), COMMIT_FOOTER_LEN);
        assert_eq!(&bytes[0..4], &COMMIT_FOOTER_MAGIC);
        let decoded = CommitFooter::from_bytes(&bytes).expect("decode valid commit footer");
        assert_eq!(decoded, footer);

        // Truncated footer fails with UnexpectedEof.
        assert!(matches!(
            CommitFooter::from_bytes(&bytes[..COMMIT_FOOTER_LEN - 1]),
            Err(Error::UnexpectedEof {
                expected: 48,
                actual: 47
            })
        ));

        // Oversized footer fails with InvalidData.
        let mut oversized = bytes.to_vec();
        oversized.push(0);
        assert!(matches!(
            CommitFooter::from_bytes(&oversized),
            Err(Error::InvalidData(_))
        ));

        // Bad magic fails.
        let mut bad_magic = bytes;
        bad_magic[0] = b'X';
        assert!(matches!(
            CommitFooter::from_bytes(&bad_magic),
            Err(Error::InvalidData(_))
        ));

        // Bad version fails.
        let mut bad_ver = bytes;
        bad_ver[4..6].copy_from_slice(&2u16.to_le_bytes());
        assert!(matches!(
            CommitFooter::from_bytes(&bad_ver),
            Err(Error::InvalidData(_))
        ));

        // Non-zero reserved fails.
        let mut bad_res = bytes;
        bad_res[6..8].copy_from_slice(&1u16.to_le_bytes());
        assert!(matches!(
            CommitFooter::from_bytes(&bad_res),
            Err(Error::InvalidData(_))
        ));

        // Corrupted checksum fails with ChecksumMismatch.
        let mut bad_crc = bytes;
        bad_crc[47] ^= 0x01;
        assert!(matches!(
            CommitFooter::from_bytes(&bad_crc),
            Err(Error::ChecksumMismatch { .. })
        ));

        // Tampering with generation without updating checksum fails with ChecksumMismatch.
        let mut bad_gen = bytes;
        bad_gen[8..16].copy_from_slice(&99u64.to_le_bytes());
        assert!(matches!(
            CommitFooter::from_bytes(&bad_gen),
            Err(Error::ChecksumMismatch { .. })
        ));
    }
}
