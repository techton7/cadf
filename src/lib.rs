//! Open CAD file format (`cadf`) foundational types and header codec.
//!
//! This initial `0.1.0` release defines the minimal file header layout and
//! format version primitives for `.cadf` files.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use core::fmt;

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
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

impl fmt::Display for FormatVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Fixed-size binary header at the start of every `.cadf` container.
///
/// Layout (12 bytes, little-endian):
/// - `0..4`: ASCII magic bytes (`b"CADF"`)
/// - `4..6`: `major` version (`u16`)
/// - `6..8`: `minor` version (`u16`)
/// - `8..12`: header `flags` (`u32`)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Header {
    /// Four-byte magic identifier (expected to be [`MAGIC`]).
    pub magic: [u8; 4],
    /// Format version stored in the container header.
    pub version: FormatVersion,
    /// Reserved bitflags for container-level options.
    pub flags: u32,
}

impl Header {
    /// Encoded byte length of a `.cadf` header.
    pub const BYTE_LEN: usize = 12;

    /// Creates a new [`Header`] with [`MAGIC`], the given `version`, and `flags`.
    pub const fn new(version: FormatVersion, flags: u32) -> Self {
        Self {
            magic: MAGIC,
            version,
            flags,
        }
    }

    /// Encodes the header into its 12-byte little-endian representation.
    pub const fn to_bytes(&self) -> [u8; Self::BYTE_LEN] {
        let major = self.version.major.to_le_bytes();
        let minor = self.version.minor.to_le_bytes();
        let flags = self.flags.to_le_bytes();

        [
            self.magic[0],
            self.magic[1],
            self.magic[2],
            self.magic[3],
            major[0],
            major[1],
            minor[0],
            minor[1],
            flags[0],
            flags[1],
            flags[2],
            flags[3],
        ]
    }

    /// Decodes a [`Header`] from the leading bytes of a `.cadf` buffer.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < Self::BYTE_LEN {
            return Err(Error::UnexpectedEof {
                expected: Self::BYTE_LEN,
                actual: bytes.len(),
            });
        }

        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if magic != MAGIC {
            return Err(Error::InvalidMagic(magic));
        }

        let major = u16::from_le_bytes([bytes[4], bytes[5]]);
        let minor = u16::from_le_bytes([bytes[6], bytes[7]]);
        let flags = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);

        Ok(Self {
            magic,
            version: FormatVersion::new(major, minor),
            flags,
        })
    }
}

/// Errors returned when parsing `.cadf` primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Input buffer was shorter than required.
    UnexpectedEof {
        /// Minimum number of bytes required.
        expected: usize,
        /// Actual number of bytes provided.
        actual: usize,
    },
    /// Input did not begin with [`MAGIC`].
    InvalidMagic([u8; 4]),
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
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip() {
        let header = Header::new(FormatVersion::CURRENT, 0x0000_0005);
        let bytes = header.to_bytes();
        assert_eq!(&bytes[0..4], b"CADF");
        assert_eq!(bytes.len(), Header::BYTE_LEN);

        let decoded = Header::from_bytes(&bytes).expect("header should decode");
        assert_eq!(decoded, header);
    }

    #[test]
    fn rejects_short_buffer() {
        let err = Header::from_bytes(b"CAD").expect_err("short buffer should fail");
        assert_eq!(
            err,
            Error::UnexpectedEof {
                expected: Header::BYTE_LEN,
                actual: 3,
            }
        );
    }

    #[test]
    fn rejects_invalid_magic() {
        let bytes = *b"AC1032000000";
        let err = Header::from_bytes(&bytes).expect_err("non-CADF magic should fail");
        assert_eq!(err, Error::InvalidMagic(*b"AC10"));
    }

    #[test]
    fn formats_version_display() {
        assert_eq!(FormatVersion::new(0, 1).to_string(), "0.1");
    }
}
