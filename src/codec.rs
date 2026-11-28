//! CADF v0.1 chunk compression codec pipeline (`Raw` and `ByteStreamSplit + lz4_flex`).
//!
//! Wire format contract:
//! - `CodecId::Raw (0)`: uncompressed payload bytes, verified against `declared_uncompressed_len`.
//! - `CodecId::ByteStreamSplitLz4 (1)`: 1-byte `split_width` header (`1`, `2`, `4`, or `8`)
//!   followed by a raw LZ4 block (`lz4_flex::block`) over the byte-stream-split payload.
//!   - `split_width == 1` is plain LZ4 with no byte transposition.
//!   - `split_width == 8` applies a bijective 8-lane transpose over little-endian `f64`/`u64`
//!     columns, preserving IEEE-754 bit patterns (`-0.0`, `+0.0`, subnormals, exact payloads).
//! - `CodecId::Pcodec (2)`, `CodecId::Zstd (3)`, and `CodecId::Unknown(_)`: reserved for v0.2
//!   and cleanly rejected with [`Error::UnsupportedCodec`].

use alloc::vec::Vec;

use crate::container::CodecId;
use crate::error::{Error, Result};
use crate::limits::{
    checked_mul_usize, try_alloc_zeroed_bytes, try_u64_to_usize, try_vec_with_capacity, Limits,
    WorkBudget,
};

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
        CodecId::Pcodec | CodecId::Zstd | CodecId::Unknown(_) => {
            Err(Error::UnsupportedCodec(codec.to_u8()))
        }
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
        CodecId::Pcodec | CodecId::Zstd | CodecId::Unknown(_) => {
            Err(Error::UnsupportedCodec(codec.to_u8()))
        }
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
    fn reserved_v02_codecs_return_unsupported_codec() {
        let limits = Limits::default();
        let mut work = WorkBudget::new(limits.max_work_units);

        for (codec, expected_id) in [
            (CodecId::Pcodec, 2u8),
            (CodecId::Zstd, 3u8),
            (CodecId::Unknown(99), 99u8),
        ] {
            assert!(matches!(
                encode_chunk_payload(codec, b"hello", 1),
                Err(Error::UnsupportedCodec(id)) if id == expected_id
            ));
            assert!(matches!(
                decode_chunk_payload(codec, b"hello", 5, &limits, &mut work),
                Err(Error::UnsupportedCodec(id)) if id == expected_id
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
