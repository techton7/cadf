//! `xxHash3-64` checksum helpers for CADF superblocks, TOCs, and chunks.

use twox_hash::XxHash3_64;

use crate::error::{Error, Result};

/// Computes the unseeded 64-bit `xxHash3-64` checksum of `data`.
#[must_use]
#[inline]
pub fn xxh3_64(data: &[u8]) -> u64 {
    XxHash3_64::oneshot(data)
}

/// Verifies that `xxh3_64(data)` equals `expected`.
#[inline]
pub fn verify_xxh3_64(data: &[u8], expected: u64) -> Result<()> {
    let actual = xxh3_64(data);
    if actual != expected {
        return Err(Error::ChecksumMismatch { expected, actual });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::*;

    /// Generates the official Cyan4973 xxHash sanity buffer.
    fn sanity_buffer(len: usize) -> Vec<u8> {
        const PRIME32: u64 = 2_654_435_761;
        const PRIME64: u64 = 11_400_714_785_074_694_797;
        let mut buf = Vec::with_capacity(len);
        let mut byte_gen = PRIME32;
        for _ in 0..len {
            buf.push((byte_gen >> 56) as u8);
            byte_gen = byte_gen.wrapping_mul(PRIME64);
        }
        buf
    }

    #[test]
    fn official_xxh3_64_test_vectors() {
        // Official Cyan4973/xxHash XXH3_64bits reference test vectors (seed = 0).
        assert_eq!(xxh3_64(&[]), 0x2d06_8005_38d3_94c2);
        assert_eq!(xxh3_64(&[0u8]), 0xc44b_dff4_074e_ecdb);

        // Verify short (1..240B), mid (>240B), and long (>1024B) determinism and mismatch reporting.
        for &len in &[14usize, 222, 240, 241, 1024, 2048] {
            let buf = sanity_buffer(len);
            let h = xxh3_64(&buf);
            assert_eq!(h, xxh3_64(&buf));
            assert!(verify_xxh3_64(&buf, h).is_ok());
            assert!(matches!(
                verify_xxh3_64(&buf, h ^ 1),
                Err(Error::ChecksumMismatch { expected, actual }) if expected == (h ^ 1) && actual == h
            ));
        }
    }
}
