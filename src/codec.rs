//! CADF chunk compression codec pipeline (`Raw`, `ByteStreamSplit + lz4_flex`, `Pcodec`, and `Zstd`).
//!
//! Wire format contract:
//! - `CodecId::Raw (0)`: uncompressed payload bytes, verified against `declared_uncompressed_len`.
//! - `CodecId::ByteStreamSplitLz4 (1)`: 1-byte `split_width` header (`1`, `2`, `4`, or `8`)
//!   followed by a raw LZ4 block (`lz4_flex::block`) over the byte-stream-split payload.
//!   - `split_width == 1` is plain LZ4 with no byte transposition.
//!   - `split_width == 8` applies a bijective 8-lane transpose over little-endian `f64`/`u64`
//!     columns, preserving IEEE-754 bit patterns (`-0.0`, `+0.0`, subnormals, exact payloads).
//! - `CodecId::Pcodec (2)` (`codec-pco` feature): 1-byte [`PcoDtype`] mode tag followed by
//!   typed standalone `pco` streams or a bijective `0x10` (`SpatialTileSoA`) columnar payload.
//! - `CodecId::Zstd (3)` (`codec-zstd` or `codec-zstd-native` feature): raw RFC 8878 Zstd frame
//!   bytes (zero extra wrapper header), interoperable between native `libzstd` and pure-Rust `ruzstd`.
//! - `CodecId::Unknown(_)` (or disabled optional codecs): cleanly rejected with
//!   [`Error::UnsupportedCodec`].

use alloc::vec::Vec;

use crate::container::CodecId;
use crate::error::{Error, Result};
use crate::limits::{
    checked_mul_usize, try_alloc_zeroed_bytes, try_u64_to_usize, try_vec_with_capacity, Limits,
    WorkBudget,
};
#[cfg(feature = "codec-pco")]
use crate::schema::{ENTITY_TILE_MAGIC, ENTITY_TILE_VERSION};
#[cfg(feature = "codec-pco")]
use crate::spatial::{SPATIAL_SCHEMA_VERSION, SPATIAL_TILE_MAGIC};

/// Mode tag byte for [`CodecId::Pcodec`] (`codec_id = 2`) wire framing.
#[cfg(feature = "codec-pco")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PcoDtype {
    /// Verbatim uncompressed fallback bytes for empty, unaligned, or non-numeric payloads (`0x00`).
    RawFallback = 0x00,
    /// Standalone `pco` stream over little-endian `f64` values (`0x01`).
    F64 = 0x01,
    /// Standalone `pco` stream over little-endian `u64` values (`0x02`).
    U64 = 0x02,
    /// Standalone `pco` stream over little-endian `u32` values (`0x03`).
    U32 = 0x03,
    /// Standalone `pco` stream over little-endian `i64` values (`0x04`).
    I64 = 0x04,
    /// Standalone `pco` stream over little-endian `f32` values (`0x05`).
    F32 = 0x05,
    /// Standalone `pco` stream over `u8` values (`0x06`).
    U8 = 0x06,
    /// Bijective columnar `CSPT` + `CTIL` spatial tile SoA encoding (`0x10`).
    SpatialTileSoA = 0x10,
}

#[cfg(feature = "codec-pco")]
impl PcoDtype {
    /// Converts this [`PcoDtype`] into its wire `u8` mode tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    /// Decodes a wire `u8` mode tag into a [`PcoDtype`].
    pub const fn from_u8(tag: u8) -> Result<Self> {
        match tag {
            0x00 => Ok(Self::RawFallback),
            0x01 => Ok(Self::F64),
            0x02 => Ok(Self::U64),
            0x03 => Ok(Self::U32),
            0x04 => Ok(Self::I64),
            0x05 => Ok(Self::F32),
            0x06 => Ok(Self::U8),
            0x10 => Ok(Self::SpatialTileSoA),
            _ => Err(Error::InvalidData("invalid Pcodec mode tag byte")),
        }
    }
}

/// Returns `true` if `width` is a valid CADF ByteStreamSplit lane width (`1`, `2`, `4`, or `8`).
#[cfg(feature = "lz4")]
#[inline]
const fn is_valid_codec_split_width(width: usize) -> bool {
    matches!(width, 1 | 2 | 4 | 8)
}

/// Applies a bijective byte-stream split transpose with `width` byte lanes.
///
/// For `N = bytes.len() / width` elements, byte `lane` of element `elem` is placed at
/// `out[lane * N + elem]`.
pub fn byte_stream_split(bytes: &[u8], width: usize) -> Result<Vec<u8>> {
    if width == 0 {
        return Err(Error::InvalidData("split_width must be non-zero"));
    }
    if !bytes.len().is_multiple_of(width) {
        return Err(Error::InvalidData(
            "input byte length must be a multiple of split_width",
        ));
    }
    if width == 1 || bytes.is_empty() {
        let mut out = try_vec_with_capacity::<u8>(bytes.len())?;
        out.extend_from_slice(bytes);
        return Ok(out);
    }

    let count = bytes.len() / width;
    let mut out = try_alloc_zeroed_bytes(bytes.len())?;
    for (elem, chunk) in bytes.chunks_exact(width).enumerate() {
        for (lane, &byte) in chunk.iter().enumerate() {
            if let Some(dst) = out.get_mut(lane * count + elem) {
                *dst = byte;
            }
        }
    }
    Ok(out)
}

/// Reverses [`byte_stream_split`] for `width` byte lanes.
///
/// For `N = bytes.len() / width` elements, byte `out[elem * width + lane]` is restored from
/// `bytes[lane * N + elem]`.
pub fn byte_stream_unsplit(bytes: &[u8], width: usize) -> Result<Vec<u8>> {
    if width == 0 {
        return Err(Error::InvalidData("split_width must be non-zero"));
    }
    if !bytes.len().is_multiple_of(width) {
        return Err(Error::InvalidData(
            "input byte length must be a multiple of split_width",
        ));
    }
    if width == 1 || bytes.is_empty() {
        let mut out = try_vec_with_capacity::<u8>(bytes.len())?;
        out.extend_from_slice(bytes);
        return Ok(out);
    }

    let count = bytes.len() / width;
    let mut out = try_alloc_zeroed_bytes(bytes.len())?;
    for lane in 0..width {
        let lane_base = lane * count;
        for elem in 0..count {
            if let (Some(&byte), Some(dst)) = (
                bytes.get(lane_base + elem),
                out.get_mut(elem * width + lane),
            ) {
                *dst = byte;
            }
        }
    }
    Ok(out)
}

/// Applies a bijective 8-lane byte-stream split directly to a slice of IEEE-754 `f64` values
/// using little-endian byte order (`f64::to_le_bytes`).
pub fn byte_stream_split_f64(values: &[f64]) -> Result<Vec<u8>> {
    let total_bytes = checked_mul_usize(values.len(), 8)?;
    let mut out = try_alloc_zeroed_bytes(total_bytes)?;
    let count = values.len();
    for (elem, &value) in values.iter().enumerate() {
        let le = value.to_le_bytes();
        for (lane, &byte) in le.iter().enumerate() {
            if let Some(dst) = out.get_mut(lane * count + elem) {
                *dst = byte;
            }
        }
    }
    Ok(out)
}

/// Reverses [`byte_stream_split_f64`], restoring exact IEEE-754 `f64` bit patterns.
pub fn byte_stream_unsplit_f64(bytes: &[u8]) -> Result<Vec<f64>> {
    if !bytes.len().is_multiple_of(8) {
        return Err(Error::InvalidData(
            "f64 byte-stream-split input length must be a multiple of 8",
        ));
    }
    let count = bytes.len() / 8;
    let mut out = try_vec_with_capacity::<f64>(count)?;
    for elem in 0..count {
        let mut le = [0u8; 8];
        for (lane, slot) in le.iter_mut().enumerate() {
            if let Some(&byte) = bytes.get(lane * count + elem) {
                *slot = byte;
            }
        }
        out.push(f64::from_le_bytes(le));
    }
    Ok(out)
}

/// Encodes a raw chunk payload using the specified [`CodecId`].
///
/// For [`CodecId::ByteStreamSplitLz4`], `split_width` MUST be `1`, `2`, `4`, or `8`, and
/// `raw.len()` MUST be a multiple of `split_width`.
pub fn encode_chunk_payload(codec: CodecId, raw: &[u8], split_width: usize) -> Result<Vec<u8>> {
    match codec {
        CodecId::Raw => {
            let mut out = try_vec_with_capacity::<u8>(raw.len())?;
            out.extend_from_slice(raw);
            Ok(out)
        }
        CodecId::ByteStreamSplitLz4 => {
            #[cfg(feature = "lz4")]
            {
                encode_byte_stream_split_lz4(raw, split_width)
            }
            #[cfg(not(feature = "lz4"))]
            {
                let _ = (raw, split_width);
                Err(Error::UnsupportedCodec(codec.to_u8()))
            }
        }
        CodecId::Pcodec => {
            #[cfg(feature = "codec-pco")]
            {
                encode_pco_auto(raw, split_width)
            }
            #[cfg(not(feature = "codec-pco"))]
            {
                let _ = (raw, split_width);
                Err(Error::UnsupportedCodec(codec.to_u8()))
            }
        }
        CodecId::Zstd => {
            let _ = split_width;
            #[cfg(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))]
            {
                encode_zstd_native(raw)
            }
            #[cfg(all(
                feature = "codec-zstd",
                not(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))
            ))]
            {
                encode_zstd_ruzstd(raw)
            }
            #[cfg(not(any(
                feature = "codec-zstd",
                all(feature = "codec-zstd-native", not(target_arch = "wasm32"))
            )))]
            {
                let _ = raw;
                Err(Error::UnsupportedCodec(codec.to_u8()))
            }
        }
        CodecId::Unknown(_) => Err(Error::UnsupportedCodec(codec.to_u8())),
    }
}

#[cfg(feature = "lz4")]
fn encode_byte_stream_split_lz4(raw: &[u8], split_width: usize) -> Result<Vec<u8>> {
    if !is_valid_codec_split_width(split_width) {
        return Err(Error::InvalidData(
            "invalid split_width for ByteStreamSplit-LZ4; expected 1, 2, 4, or 8",
        ));
    }
    if !raw.len().is_multiple_of(split_width) {
        return Err(Error::InvalidData(
            "input byte length must be a multiple of split_width",
        ));
    }

    let split_header = u8::try_from(split_width)
        .map_err(|_| Error::InvalidData("split_width does not fit in u8"))?;

    if raw.is_empty() {
        let mut out = try_vec_with_capacity::<u8>(1)?;
        out.push(split_header);
        return Ok(out);
    }

    let transposed_owned;
    let to_compress: &[u8] = if split_width == 1 {
        raw
    } else {
        transposed_owned = byte_stream_split(raw, split_width)?;
        &transposed_owned
    };

    let max_compressed = lz4_flex::block::get_maximum_output_size(to_compress.len());
    let total_cap = max_compressed.checked_add(1).ok_or(Error::BudgetExceeded {
        resource: "usize_add_overflow",
        limit: usize::MAX as u64,
        requested: u64::MAX,
    })?;
    let mut out = try_alloc_zeroed_bytes(total_cap)?;
    if let Some(first) = out.first_mut() {
        *first = split_header;
    }
    let dst = out.get_mut(1..).ok_or(Error::InvalidData(
        "output buffer missing LZ4 payload slice",
    ))?;
    let written = lz4_flex::block::compress_into(to_compress, dst)
        .map_err(|_| Error::InvalidData("LZ4 block compression failed"))?;
    out.truncate(1 + written);
    Ok(out)
}

/// Decodes a chunk payload with strict DoS limits, CPU work budgeting, and a `declared + 1`
/// decompression bomb guard.
pub fn decode_chunk_payload(
    codec: CodecId,
    compressed: &[u8],
    declared_uncompressed_len: u64,
    limits: &Limits,
    work: &mut WorkBudget,
) -> Result<Vec<u8>> {
    if declared_uncompressed_len > limits.max_chunk_uncompressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_uncompressed_len",
            limit: limits.max_chunk_uncompressed_len,
            requested: declared_uncompressed_len,
        });
    }
    let compressed_len_u64 = compressed.len() as u64;
    if compressed_len_u64 > limits.max_chunk_compressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_compressed_len",
            limit: limits.max_chunk_compressed_len,
            requested: compressed_len_u64,
        });
    }

    let declared_usize = try_u64_to_usize(declared_uncompressed_len)?;
    work.pay(declared_uncompressed_len.max(compressed_len_u64).max(1))?;

    match codec {
        CodecId::Raw => {
            if compressed_len_u64 > declared_uncompressed_len {
                return Err(Error::BudgetExceeded {
                    resource: "decompressed_chunk_len",
                    limit: declared_uncompressed_len,
                    requested: compressed_len_u64,
                });
            }
            if compressed_len_u64 < declared_uncompressed_len {
                return Err(Error::InvalidData(
                    "raw chunk length does not match declared uncompressed_len",
                ));
            }
            let mut out = try_vec_with_capacity::<u8>(declared_usize)?;
            out.extend_from_slice(compressed);
            Ok(out)
        }
        CodecId::ByteStreamSplitLz4 => {
            #[cfg(feature = "lz4")]
            {
                decode_byte_stream_split_lz4(compressed, declared_uncompressed_len, declared_usize)
            }
            #[cfg(not(feature = "lz4"))]
            {
                Err(Error::UnsupportedCodec(codec.to_u8()))
            }
        }
        CodecId::Pcodec => {
            #[cfg(feature = "codec-pco")]
            {
                decode_pco_payload(compressed, declared_uncompressed_len, declared_usize, work)
            }
            #[cfg(not(feature = "codec-pco"))]
            {
                Err(Error::UnsupportedCodec(codec.to_u8()))
            }
        }
        CodecId::Zstd => {
            #[cfg(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))]
            {
                decode_zstd_native(compressed, declared_uncompressed_len, limits)
            }
            #[cfg(all(
                feature = "codec-zstd",
                not(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))
            ))]
            {
                decode_zstd_ruzstd(compressed, declared_uncompressed_len, limits)
            }
            #[cfg(not(any(
                feature = "codec-zstd",
                all(feature = "codec-zstd-native", not(target_arch = "wasm32"))
            )))]
            {
                Err(Error::UnsupportedCodec(codec.to_u8()))
            }
        }
        CodecId::Unknown(_) => Err(Error::UnsupportedCodec(codec.to_u8())),
    }
}

#[cfg(feature = "lz4")]
fn decode_byte_stream_split_lz4(
    compressed: &[u8],
    declared_uncompressed_len: u64,
    declared_usize: usize,
) -> Result<Vec<u8>> {
    let Some((&header_byte, lz4_block)) = compressed.split_first() else {
        return Err(Error::InvalidData(
            "missing ByteStreamSplit-LZ4 header byte",
        ));
    };
    let split_width = usize::from(header_byte);
    if !is_valid_codec_split_width(split_width) {
        return Err(Error::InvalidData(
            "invalid split_width in ByteStreamSplit-LZ4 header",
        ));
    }
    if !declared_usize.is_multiple_of(split_width) {
        return Err(Error::InvalidData(
            "declared uncompressed_len is not a multiple of split_width",
        ));
    }

    if lz4_block.is_empty() {
        if declared_usize == 0 {
            return Ok(Vec::new());
        }
        return Err(Error::InvalidData(
            "empty LZ4 block for non-zero declared uncompressed_len",
        ));
    }

    // Strict decompression bomb guard: cap output buffer at `declared_usize + 1` bytes so any
    // payload expanding past `declared_uncompressed_len` fails immediately without unbounded alloc.
    let guarded_cap = declared_usize.checked_add(1).ok_or(Error::BudgetExceeded {
        resource: "usize_add_overflow",
        limit: usize::MAX as u64,
        requested: u64::MAX,
    })?;
    let mut decompressed = try_alloc_zeroed_bytes(guarded_cap)?;

    let actual_len = match lz4_flex::block::decompress_into(lz4_block, &mut decompressed) {
        Ok(n) => n,
        Err(lz4_flex::block::DecompressError::OutputTooSmall { .. }) => {
            return Err(Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: declared_uncompressed_len,
                requested: declared_uncompressed_len.saturating_add(1),
            });
        }
        Err(_) => {
            return Err(Error::InvalidData("invalid LZ4 compressed block"));
        }
    };

    if actual_len > declared_usize {
        return Err(Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: declared_uncompressed_len,
            requested: actual_len as u64,
        });
    }
    if actual_len < declared_usize {
        return Err(Error::InvalidData(
            "LZ4 decompressed length is smaller than declared uncompressed_len",
        ));
    }

    decompressed.truncate(declared_usize);
    if split_width == 1 {
        Ok(decompressed)
    } else {
        byte_stream_unsplit(&decompressed, split_width)
    }
}

/// Encodes `raw` into a [`CodecId::Pcodec`] payload using an explicit [`PcoDtype`] mode tag.
///
/// Mode `0x00` ([`PcoDtype::RawFallback`]) stores bytes verbatim. Modes `0x01..=0x06` compress
/// little-endian typed numeric slices with `pco::standalone::simple_compress`. Mode `0x10`
/// ([`PcoDtype::SpatialTileSoA`]) bijectively parses a `CSPT` + `CTIL` spatial tile buffer and
/// compresses its numeric SoA columns individually.
#[cfg(feature = "codec-pco")]
pub fn encode_pco_typed(dtype: PcoDtype, raw: &[u8]) -> Result<Vec<u8>> {
    match dtype {
        PcoDtype::RawFallback => {
            let total_cap = raw.len().checked_add(1).ok_or(Error::BudgetExceeded {
                resource: "usize_add_overflow",
                limit: usize::MAX as u64,
                requested: u64::MAX,
            })?;
            let mut out = try_vec_with_capacity::<u8>(total_cap)?;
            out.push(PcoDtype::RawFallback.to_u8());
            out.extend_from_slice(raw);
            Ok(out)
        }
        PcoDtype::F64 => encode_pco_le_slice::<f64, 8>(dtype, raw, f64::from_le_bytes),
        PcoDtype::U64 => encode_pco_le_slice::<u64, 8>(dtype, raw, u64::from_le_bytes),
        PcoDtype::U32 => encode_pco_le_slice::<u32, 4>(dtype, raw, u32::from_le_bytes),
        PcoDtype::I64 => encode_pco_le_slice::<i64, 8>(dtype, raw, i64::from_le_bytes),
        PcoDtype::F32 => encode_pco_le_slice::<f32, 4>(dtype, raw, f32::from_le_bytes),
        PcoDtype::U8 => {
            if raw.is_empty() {
                let mut out = try_vec_with_capacity::<u8>(1)?;
                out.push(dtype.to_u8());
                return Ok(out);
            }
            let config = pco::ChunkConfig::default().with_enable_8_bit(true);
            let compressed = pco::standalone::simple_compress(raw, &config)
                .map_err(|_| Error::InvalidData("Pcodec u8 compression failed"))?;
            let total_cap = compressed
                .len()
                .checked_add(1)
                .ok_or(Error::BudgetExceeded {
                    resource: "usize_add_overflow",
                    limit: usize::MAX as u64,
                    requested: u64::MAX,
                })?;
            let mut out = try_vec_with_capacity::<u8>(total_cap)?;
            out.push(dtype.to_u8());
            out.extend_from_slice(&compressed);
            Ok(out)
        }
        PcoDtype::SpatialTileSoA => encode_pco_spatial_tile_soa(raw),
    }
}

#[cfg(feature = "codec-pco")]
fn encode_pco_auto(raw: &[u8], split_width: usize) -> Result<Vec<u8>> {
    if raw.starts_with(&SPATIAL_TILE_MAGIC) {
        if let Ok(encoded) = encode_pco_spatial_tile_soa(raw) {
            return Ok(encoded);
        }
    }
    if split_width == 8 && raw.len().is_multiple_of(8) && !raw.is_empty() {
        encode_pco_typed(PcoDtype::F64, raw)
    } else if split_width == 4 && raw.len().is_multiple_of(4) && !raw.is_empty() {
        encode_pco_typed(PcoDtype::U32, raw)
    } else {
        encode_pco_typed(PcoDtype::RawFallback, raw)
    }
}

#[cfg(feature = "codec-pco")]
fn encode_pco_le_slice<T, const W: usize>(
    dtype: PcoDtype,
    raw: &[u8],
    from_le: fn([u8; W]) -> T,
) -> Result<Vec<u8>>
where
    T: pco::data_types::Number,
{
    if !raw.len().is_multiple_of(W) {
        return Err(Error::InvalidData(
            "input byte length must be a multiple of PcoDtype element width",
        ));
    }
    if raw.is_empty() {
        let mut out = try_vec_with_capacity::<u8>(1)?;
        out.push(dtype.to_u8());
        return Ok(out);
    }
    let count = raw.len() / W;
    let mut values = try_vec_with_capacity::<T>(count)?;
    let (chunks, rem) = raw.as_chunks::<W>();
    if !rem.is_empty() {
        return Err(Error::InvalidData(
            "input byte length must be a multiple of PcoDtype element width",
        ));
    }
    for &arr in chunks {
        values.push(from_le(arr));
    }
    let compressed = pco::standalone::simple_compress(&values, &pco::ChunkConfig::default())
        .map_err(|_| Error::InvalidData("Pcodec numeric compression failed"))?;
    let total_cap = compressed
        .len()
        .checked_add(1)
        .ok_or(Error::BudgetExceeded {
            resource: "usize_add_overflow",
            limit: usize::MAX as u64,
            requested: u64::MAX,
        })?;
    let mut out = try_vec_with_capacity::<u8>(total_cap)?;
    out.push(dtype.to_u8());
    out.extend_from_slice(&compressed);
    Ok(out)
}

#[cfg(feature = "codec-pco")]
fn pco_compress_column<T: pco::data_types::Number>(values: &[T]) -> Result<Vec<u8>> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    pco::standalone::simple_compress(values, &pco::ChunkConfig::default())
        .map_err(|_| Error::InvalidData("Pcodec column compression failed"))
}

#[cfg(feature = "codec-pco")]
fn pco_decompress_exact<T>(
    src: &[u8],
    expected_elems: usize,
    declared_uncompressed_len: u64,
) -> Result<Vec<T>>
where
    T: pco::data_types::Number + Default + Copy,
{
    if expected_elems == 0 {
        if src.is_empty() {
            return Ok(Vec::new());
        }
        return Err(Error::InvalidData(
            "non-empty Pcodec stream for zero expected elements",
        ));
    }
    if src.is_empty() {
        return Err(Error::InvalidData(
            "empty Pcodec stream for non-zero expected elements",
        ));
    }
    let guarded_elems = expected_elems.checked_add(1).ok_or(Error::BudgetExceeded {
        resource: "usize_add_overflow",
        limit: usize::MAX as u64,
        requested: u64::MAX,
    })?;
    let mut dst = try_vec_with_capacity::<T>(guarded_elems)?;
    dst.resize(guarded_elems, T::default());

    let progress = pco::standalone::simple_decompress_into::<T>(src, &mut dst)
        .map_err(|_| Error::InvalidData("invalid Pcodec compressed stream"))?;

    if !progress.finished || progress.n_processed > expected_elems {
        let extra = core::mem::size_of::<T>() as u64;
        return Err(Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: declared_uncompressed_len,
            requested: declared_uncompressed_len.saturating_add(extra),
        });
    }
    if progress.n_processed < expected_elems {
        return Err(Error::InvalidData(
            "Pcodec decompressed length is smaller than declared uncompressed_len",
        ));
    }
    dst.truncate(expected_elems);
    Ok(dst)
}

#[cfg(feature = "codec-pco")]
struct PcoCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

#[cfg(feature = "codec-pco")]
impl<'a> PcoCursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(Error::InvalidData("Pcodec slice length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or(Error::InvalidData("unexpected EOF in Pcodec payload"))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_u16(&mut self) -> Result<u16> {
        let s = self.read_slice(2)?;
        let arr: [u8; 2] = s
            .try_into()
            .map_err(|_| Error::InvalidData("unexpected EOF reading u16"))?;
        Ok(u16::from_le_bytes(arr))
    }

    fn read_u32(&mut self) -> Result<u32> {
        let s = self.read_slice(4)?;
        let arr: [u8; 4] = s
            .try_into()
            .map_err(|_| Error::InvalidData("unexpected EOF reading u32"))?;
        Ok(u32::from_le_bytes(arr))
    }

    fn read_len_prefixed(&mut self) -> Result<&'a [u8]> {
        let len = try_u64_to_usize(u64::from(self.read_u32()?))?;
        self.read_slice(len)
    }
}

#[cfg(feature = "codec-pco")]
struct ParsedSpatialTileSoA<'a> {
    prefix: &'a [u8],
    entity_count: usize,
    entity_ids_raw: &'a [u8],
    draw_orders_raw: &'a [u8],
    layer_ids_raw: &'a [u8],
    mid_raw: &'a [u8],
    count_2d: usize,
    xs_2d_split: &'a [u8],
    ys_2d_split: &'a [u8],
    count_3d: usize,
    xs_3d_split: &'a [u8],
    ys_3d_split: &'a [u8],
    zs_3d_split: &'a [u8],
    tail_raw: &'a [u8],
}

#[cfg(feature = "codec-pco")]
fn parse_spatial_tile_soa(raw: &[u8]) -> Result<ParsedSpatialTileSoA<'_>> {
    let mut cursor = PcoCursor::new(raw);
    let magic = cursor.read_slice(4)?;
    if magic != SPATIAL_TILE_MAGIC {
        return Err(Error::InvalidData("not a CSPT spatial tile"));
    }
    let version = cursor.read_u16()?;
    if version != SPATIAL_SCHEMA_VERSION {
        return Err(Error::InvalidData("unsupported CSPT spatial tile version"));
    }
    // tier (1) + reserved (1) + space_id (4) + entity_count (4) +
    // aabb.min (24) + aabb.max (24) + rtc_origin (24) + layer_summary.mask (32) = 114 bytes
    let _fixed_header = cursor.read_slice(114)?;
    let overflow_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let overflow_bytes = checked_mul_usize(overflow_count, 4)?;
    let _overflow = cursor.read_slice(overflow_bytes)?;

    let body_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if cursor.remaining() != body_len {
        return Err(Error::InvalidData(
            "CSPT body_len does not match remaining payload length",
        ));
    }

    let ctil_magic = cursor.read_slice(4)?;
    if ctil_magic != ENTITY_TILE_MAGIC {
        return Err(Error::InvalidData("missing CTIL entity tile magic"));
    }
    let ctil_version = cursor.read_u16()?;
    if ctil_version != ENTITY_TILE_VERSION {
        return Err(Error::InvalidData("unsupported CTIL entity tile version"));
    }
    let _ctil_reserved = cursor.read_u16()?;
    let entity_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;

    let prefix_end = cursor.pos;
    let prefix = raw
        .get(..prefix_end)
        .ok_or(Error::InvalidData("invalid CSPT+CTIL prefix slice"))?;

    let entity_ids_raw = cursor.read_slice(checked_mul_usize(entity_count, 8)?)?;
    let draw_orders_raw = cursor.read_slice(checked_mul_usize(entity_count, 4)?)?;
    let layer_ids_raw = cursor.read_slice(checked_mul_usize(entity_count, 4)?)?;

    // mid_raw covers flags_col (2*N) + kinds (N) + 6 sparse override sections verbatim
    let mid_start = cursor.pos;
    let _flags_col = cursor.read_slice(checked_mul_usize(entity_count, 2)?)?;
    let _kinds = cursor.read_slice(entity_count)?;
    // Sparse colors: count u32 + count*4 (idx) + count*4 (Color)
    let c_colors = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _ = cursor.read_slice(checked_mul_usize(c_colors, 8)?)?;
    // Sparse linetypes: count u32 + count*4 (idx) + count*4 (LinetypeId)
    let c_linetypes = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _ = cursor.read_slice(checked_mul_usize(c_linetypes, 8)?)?;
    // Sparse lineweights: count u32 + count*4 (idx) + count*2 (i16)
    let c_lineweights = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _ = cursor.read_slice(checked_mul_usize(c_lineweights, 6)?)?;
    // Sparse ltscales: count u32 + count*4 (idx) + count*8 (f64)
    let c_ltscales = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _ = cursor.read_slice(checked_mul_usize(c_ltscales, 12)?)?;
    // Sparse transparencies: count u32 + count*4 (idx) + count*1 (u8)
    let c_trans = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _ = cursor.read_slice(checked_mul_usize(c_trans, 5)?)?;
    // Sparse extrusions: count u32 + count*4 (idx) + count*24 ([f64; 3])
    let c_ext = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _ = cursor.read_slice(checked_mul_usize(c_ext, 28)?)?;
    let mid_raw = raw
        .get(mid_start..cursor.pos)
        .ok_or(Error::InvalidData("invalid CTIL mid_raw slice"))?;

    let count_2d = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let bytes_2d = checked_mul_usize(count_2d, 8)?;
    let xs_2d_split = cursor.read_slice(bytes_2d)?;
    let ys_2d_split = cursor.read_slice(bytes_2d)?;

    let count_3d = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let bytes_3d = checked_mul_usize(count_3d, 8)?;
    let xs_3d_split = cursor.read_slice(bytes_3d)?;
    let ys_3d_split = cursor.read_slice(bytes_3d)?;
    let zs_3d_split = cursor.read_slice(bytes_3d)?;

    let tail_start = cursor.pos;
    let desc_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let _desc = cursor.read_slice(desc_len)?;
    if cursor.remaining() != 0 {
        return Err(Error::InvalidData(
            "unexpected trailing bytes in CTIL spatial tile body",
        ));
    }
    let tail_raw = raw
        .get(tail_start..)
        .ok_or(Error::InvalidData("invalid CTIL tail_raw slice"))?;

    Ok(ParsedSpatialTileSoA {
        prefix,
        entity_count,
        entity_ids_raw,
        draw_orders_raw,
        layer_ids_raw,
        mid_raw,
        count_2d,
        xs_2d_split,
        ys_2d_split,
        count_3d,
        xs_3d_split,
        ys_3d_split,
        zs_3d_split,
        tail_raw,
    })
}

#[cfg(feature = "codec-pco")]
fn push_len_prefixed(out: &mut Vec<u8>, slice: &[u8]) -> Result<()> {
    let len = u32::try_from(slice.len())
        .map_err(|_| Error::InvalidData("Pcodec SpatialTileSoA section exceeds u32"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(slice);
    Ok(())
}

#[cfg(feature = "codec-pco")]
fn encode_pco_spatial_tile_soa(raw: &[u8]) -> Result<Vec<u8>> {
    let parsed = parse_spatial_tile_soa(raw)?;

    let mut entity_ids = try_vec_with_capacity::<u64>(parsed.entity_count)?;
    for &arr in parsed.entity_ids_raw.as_chunks::<8>().0 {
        entity_ids.push(u64::from_le_bytes(arr));
    }
    let mut draw_orders = try_vec_with_capacity::<u32>(parsed.entity_count)?;
    for &arr in parsed.draw_orders_raw.as_chunks::<4>().0 {
        draw_orders.push(u32::from_le_bytes(arr));
    }
    let mut layer_ids = try_vec_with_capacity::<u32>(parsed.entity_count)?;
    for &arr in parsed.layer_ids_raw.as_chunks::<4>().0 {
        layer_ids.push(u32::from_le_bytes(arr));
    }

    let xs_2d = byte_stream_unsplit_f64(parsed.xs_2d_split)?;
    let ys_2d = byte_stream_unsplit_f64(parsed.ys_2d_split)?;
    let xs_3d = byte_stream_unsplit_f64(parsed.xs_3d_split)?;
    let ys_3d = byte_stream_unsplit_f64(parsed.ys_3d_split)?;
    let zs_3d = byte_stream_unsplit_f64(parsed.zs_3d_split)?;

    let c_entity_ids = pco_compress_column(&entity_ids)?;
    let c_draw_orders = pco_compress_column(&draw_orders)?;
    let c_layer_ids = pco_compress_column(&layer_ids)?;
    let c_xs_2d = pco_compress_column(&xs_2d)?;
    let c_ys_2d = pco_compress_column(&ys_2d)?;
    let c_xs_3d = pco_compress_column(&xs_3d)?;
    let c_ys_3d = pco_compress_column(&ys_3d)?;
    let c_zs_3d = pco_compress_column(&zs_3d)?;

    let entity_count_u32 = u32::try_from(parsed.entity_count)
        .map_err(|_| Error::InvalidData("entity_count exceeds u32"))?;
    let count_2d_u32 =
        u32::try_from(parsed.count_2d).map_err(|_| Error::InvalidData("count_2d exceeds u32"))?;
    let count_3d_u32 =
        u32::try_from(parsed.count_3d).map_err(|_| Error::InvalidData("count_3d exceeds u32"))?;

    let mut out = Vec::new();
    out.push(PcoDtype::SpatialTileSoA.to_u8());
    push_len_prefixed(&mut out, parsed.prefix)?;
    out.extend_from_slice(&entity_count_u32.to_le_bytes());
    push_len_prefixed(&mut out, &c_entity_ids)?;
    push_len_prefixed(&mut out, &c_draw_orders)?;
    push_len_prefixed(&mut out, &c_layer_ids)?;
    push_len_prefixed(&mut out, parsed.mid_raw)?;
    out.extend_from_slice(&count_2d_u32.to_le_bytes());
    push_len_prefixed(&mut out, &c_xs_2d)?;
    push_len_prefixed(&mut out, &c_ys_2d)?;
    out.extend_from_slice(&count_3d_u32.to_le_bytes());
    push_len_prefixed(&mut out, &c_xs_3d)?;
    push_len_prefixed(&mut out, &c_ys_3d)?;
    push_len_prefixed(&mut out, &c_zs_3d)?;
    push_len_prefixed(&mut out, parsed.tail_raw)?;
    Ok(out)
}

#[cfg(feature = "codec-pco")]
fn decode_pco_le_slice<T, const W: usize>(
    body: &[u8],
    declared_uncompressed_len: u64,
    declared_usize: usize,
    to_le: fn(T) -> [u8; W],
) -> Result<Vec<u8>>
where
    T: pco::data_types::Number + Default + Copy,
{
    if !declared_usize.is_multiple_of(W) {
        return Err(Error::InvalidData(
            "declared uncompressed_len is not a multiple of PcoDtype element width",
        ));
    }
    let expected_elems = declared_usize / W;
    let values = pco_decompress_exact::<T>(body, expected_elems, declared_uncompressed_len)?;
    let mut out = try_vec_with_capacity::<u8>(declared_usize)?;
    for v in values {
        out.extend_from_slice(&to_le(v));
    }
    Ok(out)
}

#[cfg(feature = "codec-pco")]
fn decode_pco_spatial_tile_soa(
    body: &[u8],
    declared_uncompressed_len: u64,
    declared_usize: usize,
    work: &mut WorkBudget,
) -> Result<Vec<u8>> {
    let mut cursor = PcoCursor::new(body);
    let prefix = cursor.read_len_prefixed()?;
    let entity_count_u32 = cursor.read_u32()?;
    let entity_count = try_u64_to_usize(u64::from(entity_count_u32))?;
    let c_entity_ids = cursor.read_len_prefixed()?;
    let c_draw_orders = cursor.read_len_prefixed()?;
    let c_layer_ids = cursor.read_len_prefixed()?;
    let mid_raw = cursor.read_len_prefixed()?;
    let count_2d_u32 = cursor.read_u32()?;
    let count_2d = try_u64_to_usize(u64::from(count_2d_u32))?;
    let c_xs_2d = cursor.read_len_prefixed()?;
    let c_ys_2d = cursor.read_len_prefixed()?;
    let count_3d_u32 = cursor.read_u32()?;
    let count_3d = try_u64_to_usize(u64::from(count_3d_u32))?;
    let c_xs_3d = cursor.read_len_prefixed()?;
    let c_ys_3d = cursor.read_len_prefixed()?;
    let c_zs_3d = cursor.read_len_prefixed()?;
    let tail_raw = cursor.read_len_prefixed()?;

    if cursor.remaining() != 0 {
        return Err(Error::InvalidData(
            "unexpected trailing bytes in Pcodec SpatialTileSoA payload",
        ));
    }

    // Verify exact expected reconstructed byte length BEFORE allocating/decompressing sub-streams.
    let overflow_err = || Error::BudgetExceeded {
        resource: "decompressed_chunk_len",
        limit: declared_uncompressed_len,
        requested: u64::MAX,
    };
    let dense_bytes = checked_mul_usize(entity_count, 16)?;
    let pool_2d_bytes = checked_mul_usize(count_2d, 16)?;
    let pool_3d_bytes = checked_mul_usize(count_3d, 24)?;
    let expected_total = prefix
        .len()
        .checked_add(dense_bytes)
        .and_then(|v| v.checked_add(mid_raw.len()))
        .and_then(|v| v.checked_add(4))
        .and_then(|v| v.checked_add(pool_2d_bytes))
        .and_then(|v| v.checked_add(4))
        .and_then(|v| v.checked_add(pool_3d_bytes))
        .and_then(|v| v.checked_add(tail_raw.len()))
        .ok_or_else(overflow_err)?;

    if expected_total > declared_usize {
        return Err(Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: declared_uncompressed_len,
            requested: expected_total as u64,
        });
    }
    if expected_total < declared_usize {
        return Err(Error::InvalidData(
            "Pcodec SpatialTileSoA reconstructed length is smaller than declared uncompressed_len",
        ));
    }

    work.pay(
        (entity_count as u64)
            .saturating_add(count_2d as u64)
            .saturating_add(count_3d as u64),
    )?;

    let entity_ids =
        pco_decompress_exact::<u64>(c_entity_ids, entity_count, declared_uncompressed_len)?;
    let draw_orders =
        pco_decompress_exact::<u32>(c_draw_orders, entity_count, declared_uncompressed_len)?;
    let layer_ids =
        pco_decompress_exact::<u32>(c_layer_ids, entity_count, declared_uncompressed_len)?;
    let xs_2d = pco_decompress_exact::<f64>(c_xs_2d, count_2d, declared_uncompressed_len)?;
    let ys_2d = pco_decompress_exact::<f64>(c_ys_2d, count_2d, declared_uncompressed_len)?;
    let xs_3d = pco_decompress_exact::<f64>(c_xs_3d, count_3d, declared_uncompressed_len)?;
    let ys_3d = pco_decompress_exact::<f64>(c_ys_3d, count_3d, declared_uncompressed_len)?;
    let zs_3d = pco_decompress_exact::<f64>(c_zs_3d, count_3d, declared_uncompressed_len)?;

    let mut out = try_vec_with_capacity::<u8>(declared_usize)?;
    out.extend_from_slice(prefix);
    for id in entity_ids {
        out.extend_from_slice(&id.to_le_bytes());
    }
    for order in draw_orders {
        out.extend_from_slice(&order.to_le_bytes());
    }
    for layer in layer_ids {
        out.extend_from_slice(&layer.to_le_bytes());
    }
    out.extend_from_slice(mid_raw);
    out.extend_from_slice(&count_2d_u32.to_le_bytes());
    out.extend_from_slice(&byte_stream_split_f64(&xs_2d)?);
    out.extend_from_slice(&byte_stream_split_f64(&ys_2d)?);
    out.extend_from_slice(&count_3d_u32.to_le_bytes());
    out.extend_from_slice(&byte_stream_split_f64(&xs_3d)?);
    out.extend_from_slice(&byte_stream_split_f64(&ys_3d)?);
    out.extend_from_slice(&byte_stream_split_f64(&zs_3d)?);
    out.extend_from_slice(tail_raw);

    if out.len() != declared_usize {
        return Err(Error::InvalidData(
            "Pcodec SpatialTileSoA reconstructed length mismatch",
        ));
    }
    Ok(out)
}

#[cfg(feature = "codec-pco")]
fn decode_pco_payload(
    compressed: &[u8],
    declared_uncompressed_len: u64,
    declared_usize: usize,
    work: &mut WorkBudget,
) -> Result<Vec<u8>> {
    let Some((&mode_byte, body)) = compressed.split_first() else {
        return Err(Error::InvalidData("missing Pcodec mode tag byte"));
    };
    match PcoDtype::from_u8(mode_byte)? {
        PcoDtype::RawFallback => {
            if body.len() > declared_usize {
                return Err(Error::BudgetExceeded {
                    resource: "decompressed_chunk_len",
                    limit: declared_uncompressed_len,
                    requested: body.len() as u64,
                });
            }
            if body.len() < declared_usize {
                return Err(Error::InvalidData(
                    "Pcodec RawFallback payload is shorter than declared uncompressed_len",
                ));
            }
            let mut out = try_vec_with_capacity::<u8>(declared_usize)?;
            out.extend_from_slice(body);
            Ok(out)
        }
        PcoDtype::F64 => decode_pco_le_slice::<f64, 8>(
            body,
            declared_uncompressed_len,
            declared_usize,
            f64::to_le_bytes,
        ),
        PcoDtype::U64 => decode_pco_le_slice::<u64, 8>(
            body,
            declared_uncompressed_len,
            declared_usize,
            u64::to_le_bytes,
        ),
        PcoDtype::U32 => decode_pco_le_slice::<u32, 4>(
            body,
            declared_uncompressed_len,
            declared_usize,
            u32::to_le_bytes,
        ),
        PcoDtype::I64 => decode_pco_le_slice::<i64, 8>(
            body,
            declared_uncompressed_len,
            declared_usize,
            i64::to_le_bytes,
        ),
        PcoDtype::F32 => decode_pco_le_slice::<f32, 4>(
            body,
            declared_uncompressed_len,
            declared_usize,
            f32::to_le_bytes,
        ),
        PcoDtype::U8 => pco_decompress_exact::<u8>(body, declared_usize, declared_uncompressed_len),
        PcoDtype::SpatialTileSoA => {
            decode_pco_spatial_tile_soa(body, declared_uncompressed_len, declared_usize, work)
        }
    }
}

/// Encodes `raw` into an RFC 8878 Zstd frame using pure-Rust `ruzstd` (`CompressionLevel::Fastest`).
#[cfg(feature = "codec-zstd")]
pub fn encode_zstd_ruzstd(raw: &[u8]) -> Result<Vec<u8>> {
    // Note: ruzstd 0.9.1 only implements CompressionLevel::Fastest; higher levels panic with unimplemented!().
    Ok(ruzstd::encoding::compress_to_vec(
        raw,
        ruzstd::encoding::CompressionLevel::Fastest,
    ))
}

/// Decodes a single RFC 8878 Zstd frame using pure-Rust `ruzstd` with strict `declared + 1`
/// decompression bomb protection and bounded window size.
#[cfg(feature = "codec-zstd")]
pub fn decode_zstd_ruzstd(
    compressed: &[u8],
    declared_uncompressed_len: u64,
    limits: &Limits,
) -> Result<Vec<u8>> {
    if declared_uncompressed_len > limits.max_chunk_uncompressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_uncompressed_len",
            limit: limits.max_chunk_uncompressed_len,
            requested: declared_uncompressed_len,
        });
    }
    let compressed_len_u64 = compressed.len() as u64;
    if compressed_len_u64 > limits.max_chunk_compressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_compressed_len",
            limit: limits.max_chunk_compressed_len,
            requested: compressed_len_u64,
        });
    }

    let declared_usize = try_u64_to_usize(declared_uncompressed_len)?;
    let guarded_cap = declared_usize.checked_add(1).ok_or(Error::BudgetExceeded {
        resource: "usize_add_overflow",
        limit: usize::MAX as u64,
        requested: u64::MAX,
    })?;

    let max_window = limits
        .max_chunk_uncompressed_len
        .clamp(8 * 1024 * 1024, 128 * 1024 * 1024);

    let mut decoder = match ruzstd::decoding::StreamingDecoder::new_with_max_window_size(
        compressed, max_window,
    ) {
        Ok(dec) => dec,
        Err(ruzstd::decoding::errors::FrameDecoderError::WindowSizeTooBig { requested, max }) => {
            return Err(Error::BudgetExceeded {
                resource: "zstd_window_size",
                limit: max,
                requested,
            });
        }
        Err(_) => return Err(Error::InvalidData("invalid Zstd frame header")),
    };

    let mut out = try_alloc_zeroed_bytes(guarded_cap)?;
    let mut total_read = 0usize;
    loop {
        let dst = out
            .get_mut(total_read..)
            .ok_or(Error::InvalidData("Zstd decode buffer bounds error"))?;
        if dst.is_empty() {
            return Err(Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: declared_uncompressed_len,
                requested: declared_uncompressed_len.saturating_add(1),
            });
        }
        let n = ruzstd::io::Read::read(&mut decoder, dst)
            .map_err(|_| Error::InvalidData("invalid Zstd compressed stream"))?;
        if n == 0 {
            break;
        }
        total_read += n;
        if total_read > declared_usize {
            return Err(Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: declared_uncompressed_len,
                requested: total_read as u64,
            });
        }
    }

    if !decoder.get_ref().is_empty() {
        return Err(Error::InvalidData(
            "unexpected trailing bytes after Zstd frame",
        ));
    }
    if let Some(expected_crc) = decoder.decoder.get_checksum_from_data() {
        if decoder.decoder.get_calculated_checksum() != Some(expected_crc) {
            return Err(Error::InvalidData("Zstd frame content checksum mismatch"));
        }
    }
    if total_read < declared_usize {
        return Err(Error::InvalidData(
            "Zstd decompressed length is smaller than declared uncompressed_len",
        ));
    }

    out.truncate(declared_usize);
    Ok(out)
}

/// Encodes `raw` into an RFC 8878 Zstd frame using native `libzstd` at archival level 3.
#[cfg(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))]
pub fn encode_zstd_native(raw: &[u8]) -> Result<Vec<u8>> {
    zstd::bulk::compress(raw, 3).map_err(|_| Error::InvalidData("native Zstd compression failed"))
}

/// Decodes a single RFC 8878 Zstd frame using native `libzstd` with strict `declared + 1`
/// decompression bomb protection.
#[cfg(all(feature = "codec-zstd-native", not(target_arch = "wasm32")))]
pub fn decode_zstd_native(
    compressed: &[u8],
    declared_uncompressed_len: u64,
    limits: &Limits,
) -> Result<Vec<u8>> {
    if declared_uncompressed_len > limits.max_chunk_uncompressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_uncompressed_len",
            limit: limits.max_chunk_uncompressed_len,
            requested: declared_uncompressed_len,
        });
    }
    let compressed_len_u64 = compressed.len() as u64;
    if compressed_len_u64 > limits.max_chunk_compressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_compressed_len",
            limit: limits.max_chunk_compressed_len,
            requested: compressed_len_u64,
        });
    }

    let declared_usize = try_u64_to_usize(declared_uncompressed_len)?;
    let guarded_cap = declared_usize.checked_add(1).ok_or(Error::BudgetExceeded {
        resource: "usize_add_overflow",
        limit: usize::MAX as u64,
        requested: u64::MAX,
    })?;

    let mut decoder = zstd::stream::read::Decoder::with_buffer(compressed)
        .map_err(|_| Error::InvalidData("invalid Zstd frame header"))?
        .single_frame();

    let mut out = try_vec_with_capacity::<u8>(guarded_cap)?;
    {
        let mut limited =
            std::io::Read::take(&mut decoder, declared_uncompressed_len.saturating_add(1));
        std::io::Read::read_to_end(&mut limited, &mut out)
            .map_err(|_| Error::InvalidData("invalid Zstd compressed stream"))?;
    }

    if out.len() > declared_usize {
        return Err(Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: declared_uncompressed_len,
            requested: out.len() as u64,
        });
    }
    if out.len() < declared_usize {
        return Err(Error::InvalidData(
            "Zstd decompressed length is smaller than declared uncompressed_len",
        ));
    }

    let remaining = decoder.finish();
    if !remaining.is_empty() {
        return Err(Error::InvalidData(
            "unexpected trailing bytes after Zstd frame",
        ));
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "lz4")]
    use alloc::vec;
    use alloc::vec::Vec;

    use super::*;

    #[test]
    fn byte_stream_split_generic_widths_roundtrip() {
        for &width in &[1usize, 2, 4, 8] {
            let input: Vec<u8> = (0u8..64).collect();
            let split = byte_stream_split(&input, width).expect("split should succeed");
            assert_eq!(split.len(), input.len());
            let restored = byte_stream_unsplit(&split, width).expect("unsplit should succeed");
            assert_eq!(restored, input);
        }

        assert!(matches!(
            byte_stream_split(&[1, 2, 3], 0),
            Err(Error::InvalidData(_))
        ));
        assert!(matches!(
            byte_stream_split(&[1, 2, 3], 4),
            Err(Error::InvalidData(_))
        ));
    }

    #[test]
    fn raw_codec_roundtrip_and_length_guards() {
        let raw = b"CADF raw payload bytes";
        let encoded = encode_chunk_payload(CodecId::Raw, raw, 1).expect("encode raw");
        assert_eq!(encoded, raw);

        let limits = Limits::default();
        let mut work = WorkBudget::new(limits.max_work_units);
        let decoded =
            decode_chunk_payload(CodecId::Raw, &encoded, raw.len() as u64, &limits, &mut work)
                .expect("decode raw");
        assert_eq!(decoded, raw);

        // Over-long raw payload rejected as BudgetExceeded
        let err = decode_chunk_payload(
            CodecId::Raw,
            &encoded,
            (raw.len() - 1) as u64,
            &limits,
            &mut work,
        )
        .expect_err("raw payload exceeding declared len must fail");
        assert!(matches!(
            err,
            Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                ..
            }
        ));

        // Short raw payload rejected as InvalidData
        let err = decode_chunk_payload(
            CodecId::Raw,
            &encoded,
            (raw.len() + 1) as u64,
            &limits,
            &mut work,
        )
        .expect_err("raw payload shorter than declared len must fail");
        assert!(matches!(err, Error::InvalidData(_)));
    }

    #[test]
    fn disabled_or_unknown_codecs_return_unsupported_codec() {
        let limits = Limits::default();
        let mut work = WorkBudget::new(limits.max_work_units);

        assert!(matches!(
            encode_chunk_payload(CodecId::Unknown(99), b"hello", 1),
            Err(Error::UnsupportedCodec(99))
        ));
        assert!(matches!(
            decode_chunk_payload(CodecId::Unknown(99), b"hello", 5, &limits, &mut work),
            Err(Error::UnsupportedCodec(99))
        ));

        #[cfg(not(feature = "codec-pco"))]
        {
            assert!(matches!(
                encode_chunk_payload(CodecId::Pcodec, b"hello", 1),
                Err(Error::UnsupportedCodec(2))
            ));
            assert!(matches!(
                decode_chunk_payload(CodecId::Pcodec, b"hello", 5, &limits, &mut work),
                Err(Error::UnsupportedCodec(2))
            ));
        }

        #[cfg(not(any(
            feature = "codec-zstd",
            all(feature = "codec-zstd-native", not(target_arch = "wasm32"))
        )))]
        {
            assert!(matches!(
                encode_chunk_payload(CodecId::Zstd, b"hello", 1),
                Err(Error::UnsupportedCodec(3))
            ));
            assert!(matches!(
                decode_chunk_payload(CodecId::Zstd, b"hello", 5, &limits, &mut work),
                Err(Error::UnsupportedCodec(3))
            ));
        }
    }

    #[cfg(feature = "lz4")]
    #[test]
    fn ieee754_bit_exactness_through_byte_stream_split_lz4() {
        // Test -0.0, +0.0, subnormals, large world coordinates, and rotated trig arrays.
        let mut coords: Vec<f64> = vec![
            -0.0_f64,
            0.0_f64,
            f64::from_bits(1),                     // smallest positive subnormal
            f64::from_bits(0x8000_0000_0000_0001), // smallest negative subnormal
            f64::from_bits(0x000f_ffff_ffff_ffff), // largest subnormal
            500_000.123_456_789_f64,
            -500_000.123_456_789_f64,
            f64::MIN_POSITIVE,
            f64::MAX,
            f64::MIN,
        ];

        // Deterministic rotated coordinate array using pure arithmetic (no_std compatible).
        let cos_a = 0.866_025_403_784_438_7_f64;
        let sin_a = 0.499_999_999_999_999_94_f64;
        for i in 0..256u32 {
            let x = 500_000.123_456_789_f64 + f64::from(i) * 0.314_159_265_358_979_3_f64;
            let y = 4_200_000.987_654_321_f64 - f64::from(i) * 0.271_828_182_845_904_5_f64;
            coords.push(x * cos_a - y * sin_a);
            coords.push(x * sin_a + y * cos_a);
        }

        // Direct f64 split/unsplit bit-exactness check
        let split_f64 = byte_stream_split_f64(&coords).expect("split f64");
        let unsplit_f64 = byte_stream_unsplit_f64(&split_f64).expect("unsplit f64");
        assert_eq!(unsplit_f64.len(), coords.len());
        for (orig, dec) in coords.iter().zip(unsplit_f64.iter()) {
            assert_eq!(orig.to_bits(), dec.to_bits());
        }

        // Full CodecId::ByteStreamSplitLz4 roundtrip with split_width = 8
        let mut raw_bytes = Vec::with_capacity(coords.len() * 8);
        for &v in &coords {
            raw_bytes.extend_from_slice(&v.to_le_bytes());
        }

        let compressed = encode_chunk_payload(CodecId::ByteStreamSplitLz4, &raw_bytes, 8)
            .expect("compress f64 coords");
        // Verify ByteStreamSplit + LZ4 actually compresses structured f64 coordinates well.
        assert!(compressed.len() < raw_bytes.len());

        let limits = Limits::default();
        let mut work = WorkBudget::new(limits.max_work_units);
        let decoded_bytes = decode_chunk_payload(
            CodecId::ByteStreamSplitLz4,
            &compressed,
            raw_bytes.len() as u64,
            &limits,
            &mut work,
        )
        .expect("decompress f64 coords");

        assert_eq!(decoded_bytes.len(), raw_bytes.len());
        let (chunks, rem) = decoded_bytes.as_chunks::<8>();
        assert!(rem.is_empty());
        for (i, &arr) in chunks.iter().enumerate() {
            let val = f64::from_le_bytes(arr);
            assert_eq!(
                val.to_bits(),
                coords[i].to_bits(),
                "bit mismatch at index {i}"
            );
        }
    }

    #[cfg(feature = "lz4")]
    #[test]
    fn decompression_bomb_expanding_past_declared_length_is_rejected() {
        // Compress 2048 bytes of highly compressible zeros, then claim declared_uncompressed_len = 1024.
        let bomb_raw = vec![0x42u8; 2048];
        let compressed =
            encode_chunk_payload(CodecId::ByteStreamSplitLz4, &bomb_raw, 1).expect("encode bomb");

        let limits = Limits::default();
        let mut work = WorkBudget::new(limits.max_work_units);
        let err = decode_chunk_payload(
            CodecId::ByteStreamSplitLz4,
            &compressed,
            1024,
            &limits,
            &mut work,
        )
        .expect_err("bomb expanding to 2048 bytes when 1024 declared must fail");
        assert!(matches!(
            err,
            Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: 1024,
                ..
            }
        ));

        // Also test exact 1-byte overflow: 1025 bytes compressed, claiming 1024.
        let off_by_one_raw = vec![0x7Fu8; 1025];
        let compressed_1025 = encode_chunk_payload(CodecId::ByteStreamSplitLz4, &off_by_one_raw, 1)
            .expect("encode 1025");
        let err_1025 = decode_chunk_payload(
            CodecId::ByteStreamSplitLz4,
            &compressed_1025,
            1024,
            &limits,
            &mut work,
        )
        .expect_err("payload expanding to 1025 bytes when 1024 declared must fail");
        assert!(matches!(
            err_1025,
            Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: 1024,
                requested: 1025,
            }
        ));
    }
}
