//! Batch C-ABI FFI crate for CADF host adapters.
//!
//! Full C-ABI implementation is delivered in Slice S2; this scaffold provides
//! the ABI version symbol so workspace builds succeed in Slice S1.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

/// Current CADF C-ABI version number.
pub const CADF_ABI_VERSION: u32 = 1;

/// Returns the compiled CADF C-ABI version number.
#[no_mangle]
pub extern "C" fn cadf_abi_version() -> u32 {
    CADF_ABI_VERSION
}
