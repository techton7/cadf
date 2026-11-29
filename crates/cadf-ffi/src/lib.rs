//! Batch C-ABI FFI crate for CADF host adapters.
//!
//! Exposes a panic-safe, `struct_size`-validated C99 / C++17 ABI over `cadf` and `cadf-adapter`:
//! - Opaque handles (`CadfDoc`, `CadfIndexedReader`, `CadfByteBuffer`, `CadfCancelToken`, `CadfSpaceReader`)
//! - Document lifecycle, atomic path/buffer I/O, and lazy spatial AABB queries
//! - Metadata, `$INSUNITS` conversion, all 5 core symbol tables, topological block ordering, spaces, and draw order
//! - SoA batch push and `(draw_order, entity_id)`-sorted cursor pull for all 12 core v0.1 entity kinds + custom entities
//! - Typed extension/blob accessors and deterministic `CSDC` D2 Host-DB sidecar export/import

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod entities;
pub mod error;
pub mod handles;
pub mod io;
pub mod reader;
pub mod sidecar;
pub mod tables;
pub mod types;

pub use entities::*;
pub use error::{cadf_internal_test_panic, cadf_last_error_message, CadfStatus};
pub use handles::*;
pub use io::*;
pub use reader::*;
pub use sidecar::*;
pub use tables::*;
pub use types::*;

/// Returns the compiled CADF C-ABI version number (`CADF_ABI_VERSION`).
#[no_mangle]
pub extern "C" fn cadf_abi_version() -> u32 {
    ffi_guard_value!(CADF_ABI_VERSION, CADF_ABI_VERSION)
}
