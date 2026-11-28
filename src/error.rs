//! Error types for CADF container parsing, verification, and I/O.

use alloc::string::String;
use core::fmt;

use crate::FormatVersion;

/// Result alias using [`Error`].
pub type Result<T> = core::result::Result<T, Error>;

/// Errors returned by CADF container framing, verification, and DoS guards.
#[derive(Debug)]
pub enum Error {
    /// Input or underlying source ended before the required number of bytes.
    UnexpectedEof {
        /// Minimum number of bytes required.
        expected: u64,
        /// Actual number of bytes available.
        actual: u64,
    },
    /// Input did not begin with [`crate::MAGIC`].
    InvalidMagic([u8; 4]),
    /// Container format version is not supported by this reader.
    UnsupportedVersion(FormatVersion),
    /// Dual-slot superblock failed validation.
    CorruptSuperblock(&'static str),
    /// Tail Table of Contents failed structural or invariant validation.
    CorruptToc(&'static str),
    /// Verified `xxHash3-64` checksum did not match expected value.
    ChecksumMismatch {
        /// Checksum recorded in the container metadata.
        expected: u64,
        /// Checksum computed over the observed bytes.
        actual: u64,
    },
    /// Chunk uses a compression codec not supported by this build.
    UnsupportedCodec(u8),
    /// Container requires an extension not declared as supported by the caller.
    UnsupportedRequiredExtension {
        /// Numeric extension identifier from the TOC.
        id: u16,
        /// Human-readable extension name from the TOC.
        name: String,
    },
    /// A configured DoS resource budget was exceeded.
    BudgetExceeded {
        /// Name of the bounded resource.
        resource: &'static str,
        /// Configured upper limit.
        limit: u64,
        /// Requested or observed total that exceeded `limit`.
        requested: u64,
    },
    /// Fallible memory reservation (`try_reserve_exact`) failed.
    OutOfMemory {
        /// Requested allocation size in bytes or elements.
        requested: usize,
    },
    /// Generic malformed data error.
    InvalidData(&'static str),
    /// Underlying source length changed between open and a subsequent read.
    ToctouMismatch {
        /// Byte length observed when the container was opened.
        initial_len: u64,
        /// Byte length observed during a subsequent read.
        current_len: u64,
    },
    /// Requested chunk identifier does not exist in the container TOC.
    ChunkNotFound(u64),
    /// Operation was cooperatively cancelled before completion.
    Cancelled,
    /// Underlying standard I/O error.
    #[cfg(feature = "std")]
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof { expected, actual } => {
                write!(
                    f,
                    "unexpected EOF: expected at least {expected} bytes, got {actual}"
                )
            }
            Self::InvalidMagic(bytes) => {
                write!(f, "invalid CADF magic bytes: {bytes:02x?}")
            }
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported CADF format version: {version}")
            }
            Self::CorruptSuperblock(reason) => {
                write!(f, "corrupt superblock: {reason}")
            }
            Self::CorruptToc(reason) => {
                write!(f, "corrupt table of contents: {reason}")
            }
            Self::ChecksumMismatch { expected, actual } => {
                write!(
                    f,
                    "checksum mismatch: expected 0x{expected:016x}, got 0x{actual:016x}"
                )
            }
            Self::UnsupportedCodec(codec_id) => {
                write!(f, "unsupported compression codec id: {codec_id}")
            }
            Self::UnsupportedRequiredExtension { id, name } => {
                write!(f, "unsupported required extension {id} ({name:?})")
            }
            Self::BudgetExceeded {
                resource,
                limit,
                requested,
            } => {
                write!(
                    f,
                    "budget exceeded for {resource}: requested {requested}, limit {limit}"
                )
            }
            Self::OutOfMemory { requested } => {
                write!(f, "out of memory reserving {requested} units")
            }
            Self::InvalidData(reason) => {
                write!(f, "invalid data: {reason}")
            }
            Self::ToctouMismatch {
                initial_len,
                current_len,
            } => {
                write!(
                    f,
                    "TOCTOU source length mismatch: initial {initial_len} bytes, current {current_len} bytes"
                )
            }
            Self::ChunkNotFound(chunk_id) => {
                write!(f, "chunk id {chunk_id} not found in table of contents")
            }
            Self::Cancelled => {
                write!(f, "operation was cancelled")
            }
            #[cfg(feature = "std")]
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl core::error::Error for Error {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            #[cfg(feature = "std")]
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(feature = "std")]
impl From<std::io::Error> for Error {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}
