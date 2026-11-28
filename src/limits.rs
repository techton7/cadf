//! Multi-layered DoS limits, CPU work budgets, and 32-bit-safe allocation helpers.

use alloc::vec::Vec;

use crate::error::{Error, Result};

/// Default maximum container file size (2 GiB).
pub const DEFAULT_MAX_FILE_SIZE: u64 = 2 * 1024 * 1024 * 1024;
/// Default maximum number of chunks allowed in a container TOC.
pub const DEFAULT_MAX_CHUNKS: usize = 1_000_000;
/// Default maximum compressed byte length of a single chunk (256 MiB).
pub const DEFAULT_MAX_CHUNK_COMPRESSED_LEN: u64 = 256 * 1024 * 1024;
/// Default maximum uncompressed byte length of a single chunk (512 MiB).
pub const DEFAULT_MAX_CHUNK_UNCOMPRESSED_LEN: u64 = 512 * 1024 * 1024;
/// Default cumulative hydrated byte cap across repeated chunk reads (1 GiB).
pub const DEFAULT_MAX_HYDRATED_BYTES: u64 = 1024 * 1024 * 1024;
/// Default CPU work budget units for container operations.
pub const DEFAULT_MAX_WORK_UNITS: u64 = 100_000_000;
/// Default maximum nesting depth for structured/graph traversal.
pub const DEFAULT_MAX_DEPTH: usize = 64;

/// Configurable resource limits enforced by CADF readers and decoders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Maximum permitted total container size in bytes.
    pub max_file_size: u64,
    /// Maximum number of chunks permitted in the Table of Contents.
    pub max_chunks: usize,
    /// Maximum compressed size of a single chunk (also bounds TOC size).
    pub max_chunk_compressed_len: u64,
    /// Maximum declared uncompressed size of a single chunk.
    pub max_chunk_uncompressed_len: u64,
    /// Cumulative cap on bytes hydrated across chunk reads on one reader.
    pub max_hydrated_bytes: u64,
    /// Maximum abstract CPU work units permitted per reader session.
    pub max_work_units: u64,
    /// Maximum traversal/nesting depth for graph or container structures.
    pub max_depth: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_size: DEFAULT_MAX_FILE_SIZE,
            max_chunks: DEFAULT_MAX_CHUNKS,
            max_chunk_compressed_len: DEFAULT_MAX_CHUNK_COMPRESSED_LEN,
            max_chunk_uncompressed_len: DEFAULT_MAX_CHUNK_UNCOMPRESSED_LEN,
            max_hydrated_bytes: DEFAULT_MAX_HYDRATED_BYTES,
            max_work_units: DEFAULT_MAX_WORK_UNITS,
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

/// Deterministic CPU work budget to bound worst-case parsing work on untrusted input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkBudget {
    limit: u64,
    consumed: u64,
}

impl WorkBudget {
    /// Creates a new [`WorkBudget`] allowing at most `max_work_units`.
    #[must_use]
    pub const fn new(max_work_units: u64) -> Self {
        Self {
            limit: max_work_units,
            consumed: 0,
        }
    }

    /// Returns the total configured limit.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// Returns how many work units have been consumed so far.
    #[must_use]
    pub const fn consumed(&self) -> u64 {
        self.consumed
    }

    /// Returns how many work units remain available.
    #[must_use]
    pub const fn remaining(&self) -> u64 {
        self.limit.saturating_sub(self.consumed)
    }

    /// Charges `units` against the budget, failing with [`Error::BudgetExceeded`] on overflow or exhaustion.
    pub fn pay(&mut self, units: u64) -> Result<()> {
        let next = self
            .consumed
            .checked_add(units)
            .ok_or(Error::BudgetExceeded {
                resource: "work_units",
                limit: self.limit,
                requested: u64::MAX,
            })?;
        if next > self.limit {
            return Err(Error::BudgetExceeded {
                resource: "work_units",
                limit: self.limit,
                requested: next,
            });
        }
        self.consumed = next;
        Ok(())
    }
}

/// Fallibly reserves exact capacity for a new `Vec<T>` using `try_reserve_exact`.
pub fn try_vec_with_capacity<T>(len: usize) -> Result<Vec<T>> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(len)
        .map_err(|_| Error::OutOfMemory { requested: len })?;
    Ok(vec)
}

/// Fallibly allocates a zero-initialized byte buffer of length `len`.
pub fn try_alloc_zeroed_bytes(len: usize) -> Result<Vec<u8>> {
    let mut buf = try_vec_with_capacity::<u8>(len)?;
    buf.resize(len, 0);
    Ok(buf)
}

/// Converts a `u64` byte count or offset into `usize` without silent truncation on 32-bit targets.
pub fn try_u64_to_usize(value: u64) -> Result<usize> {
    usize::try_from(value).map_err(|_| Error::BudgetExceeded {
        resource: "usize_address_space",
        limit: usize::MAX as u64,
        requested: value,
    })
}

/// Checked multiplication for `count * stride` in `usize` (prevents 32-bit WASM wrap-around).
pub fn checked_mul_usize(count: usize, stride: usize) -> Result<usize> {
    count.checked_mul(stride).ok_or(Error::BudgetExceeded {
        resource: "usize_mul_overflow",
        limit: usize::MAX as u64,
        requested: u64::MAX,
    })
}

/// Checked multiplication for `count * stride` bounded by `max_addressable` (e.g., `u32::MAX as u64` on 32-bit WASM).
pub fn checked_mul_bounded(count: u64, stride: u64, max_addressable: u64) -> Result<u64> {
    let product = count.checked_mul(stride).ok_or(Error::BudgetExceeded {
        resource: "address_mul_overflow",
        limit: max_addressable,
        requested: u64::MAX,
    })?;
    if product > max_addressable {
        return Err(Error::BudgetExceeded {
            resource: "address_mul_overflow",
            limit: max_addressable,
            requested: product,
        });
    }
    Ok(product)
}

/// Checked `u64` addition returning [`Error::BudgetExceeded`] on overflow.
pub fn checked_add_u64(lhs: u64, rhs: u64) -> Result<u64> {
    lhs.checked_add(rhs).ok_or(Error::BudgetExceeded {
        resource: "u64_add_overflow",
        limit: u64::MAX,
        requested: u64::MAX,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_budget_tracks_and_enforces_limit() {
        let mut budget = WorkBudget::new(100);
        assert_eq!(budget.remaining(), 100);
        budget.pay(60).expect("60 <= 100");
        assert_eq!(budget.consumed(), 60);
        assert_eq!(budget.remaining(), 40);
        let err = budget.pay(41).expect_err("101 > 100");
        assert!(matches!(
            err,
            Error::BudgetExceeded {
                resource: "work_units",
                limit: 100,
                requested: 101
            }
        ));
        assert_eq!(budget.consumed(), 60);
    }

    #[test]
    fn checked_mul_rejects_overflow_and_32bit_limit() {
        let err = checked_mul_usize(usize::MAX, 2).expect_err("usize overflow must fail");
        assert!(matches!(
            err,
            Error::BudgetExceeded {
                resource: "usize_mul_overflow",
                ..
            }
        ));

        let err32 = checked_mul_bounded(1_000_000_000, 8, u32::MAX as u64)
            .expect_err("32-bit multiplication overflow must fail");
        assert!(matches!(
            err32,
            Error::BudgetExceeded {
                resource: "address_mul_overflow",
                ..
            }
        ));
    }
}
