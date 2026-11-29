//! Opaque FFI handle types and lifecycle functions.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use cadf::{Document, Entity, FileSource, IndexedReader, SpaceId, StringPool};

use crate::error::{CadfStatus, FfiError};
use crate::types::CadfLimits;

/// Opaque mutable in-memory CADF document handle.
pub struct CadfDoc {
    pub(crate) doc: Document,
    /// Scratch cache for returning borrowed `ExtensionRecord` target IDs/refs/views.
    pub(crate) ext_ref_scratch: Vec<crate::types::CadfTypedRef>,
    /// Scratch cache for returning borrowed `ExtensionRecord` target IDs.
    pub(crate) ext_target_ids_scratch: Vec<u64>,
    /// Scratch cache for returning borrowed `ExtensionRecord` target fingerprints.
    pub(crate) ext_target_fps_scratch: Vec<u64>,
}

impl CadfDoc {
    pub(crate) fn new(doc: Document) -> Self {
        Self {
            doc,
            ext_ref_scratch: Vec::new(),
            ext_target_ids_scratch: Vec::new(),
            ext_target_fps_scratch: Vec::new(),
        }
    }
}

/// Opaque lazy/spatial-indexed CADF reader handle.
pub struct CadfIndexedReader {
    pub(crate) reader: IndexedReader<FileSource>,
}

/// Opaque Rust-owned byte buffer returned to C/C++ callers.
pub struct CadfByteBuffer {
    pub(crate) data: Vec<u8>,
}

/// Opaque cooperative cancellation token handle.
pub struct CadfCancelToken {
    pub(crate) flag: Arc<AtomicBool>,
}

/// Opaque per-space cursor yielding sorted `(draw_order, entity_id)` entity batches.
pub struct CadfSpaceReader {
    pub(crate) space_id: SpaceId,
    pub(crate) entities: Vec<Entity>,
    pub(crate) strings: Arc<StringPool>,
    pub(crate) cursor: usize,
    pub(crate) max_batch_entities: usize,
}

/// Returns the default `CadfLimits` struct with `struct_size` populated.
#[no_mangle]
pub extern "C" fn cadf_limits_default() -> CadfLimits {
    crate::ffi_guard_value!(CadfLimits::from_cadf(cadf::Limits::default()), {
        CadfLimits::from_cadf(cadf::Limits::default())
    })
}

/// Creates a new empty `CadfDoc` handle.
///
/// The caller owns the returned handle and must free it with `cadf_doc_free`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_new(out_doc: *mut *mut CadfDoc) -> CadfStatus {
    crate::ffi_guard!({
        if out_doc.is_null() {
            return Err(FfiError::null_ptr("out_doc"));
        }
        let doc = Box::new(CadfDoc::new(Document::new()));
        // SAFETY: `out_doc` was checked non-null; caller provides a valid writable slot.
        unsafe {
            *out_doc = Box::into_raw(doc);
        }
        Ok(())
    })
}

/// Frees a `CadfDoc` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_free(doc: *mut CadfDoc) {
    crate::ffi_guard_value!((), {
        if !doc.is_null() {
            // SAFETY: `doc` was allocated by `Box::into_raw` in this crate.
            unsafe {
                drop(Box::from_raw(doc));
            }
        }
    });
}

/// Frees a `CadfIndexedReader` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_indexed_reader_free(reader: *mut CadfIndexedReader) {
    crate::ffi_guard_value!((), {
        if !reader.is_null() {
            // SAFETY: `reader` was allocated by `Box::into_raw` in this crate.
            unsafe {
                drop(Box::from_raw(reader));
            }
        }
    });
}

/// Returns a pointer to the byte slice owned by `buf`, or `NULL` if `buf` is `NULL` or empty.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_byte_buffer_data(buf: *const CadfByteBuffer) -> *const u8 {
    crate::ffi_guard_value!(std::ptr::null(), {
        if buf.is_null() {
            return std::ptr::null();
        }
        // SAFETY: `buf` is non-null and valid per caller contract.
        let inner = unsafe { &*buf };
        if inner.data.is_empty() {
            std::ptr::null()
        } else {
            inner.data.as_ptr()
        }
    })
}

/// Returns the byte length of `buf`, or `0` if `buf` is `NULL`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_byte_buffer_len(buf: *const CadfByteBuffer) -> usize {
    crate::ffi_guard_value!(0, {
        if buf.is_null() {
            return 0;
        }
        // SAFETY: `buf` is non-null and valid per caller contract.
        let inner = unsafe { &*buf };
        inner.data.len()
    })
}

/// Frees a `CadfByteBuffer` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_byte_buffer_free(buf: *mut CadfByteBuffer) {
    crate::ffi_guard_value!((), {
        if !buf.is_null() {
            // SAFETY: `buf` was allocated by `Box::into_raw` in this crate.
            unsafe {
                drop(Box::from_raw(buf));
            }
        }
    });
}

/// Creates a new non-cancelled `CadfCancelToken`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_cancel_token_new(out_token: *mut *mut CadfCancelToken) -> CadfStatus {
    crate::ffi_guard!({
        if out_token.is_null() {
            return Err(FfiError::null_ptr("out_token"));
        }
        let token = Box::new(CadfCancelToken {
            flag: Arc::new(AtomicBool::new(false)),
        });
        // SAFETY: `out_token` was checked non-null.
        unsafe {
            *out_token = Box::into_raw(token);
        }
        Ok(())
    })
}

/// Signals cooperative cancellation on `token`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_cancel_token_cancel(token: *const CadfCancelToken) -> CadfStatus {
    crate::ffi_guard!({
        if token.is_null() {
            return Err(FfiError::null_ptr("token"));
        }
        // SAFETY: `token` is non-null and valid per caller contract.
        let inner = unsafe { &*token };
        inner.flag.store(true, Ordering::Release);
        Ok(())
    })
}

/// Returns `true` if `token` has been cancelled (`false` if `NULL`).
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_cancel_token_is_cancelled(token: *const CadfCancelToken) -> bool {
    crate::ffi_guard_value!(false, {
        if token.is_null() {
            return false;
        }
        // SAFETY: `token` is non-null and valid per caller contract.
        let inner = unsafe { &*token };
        inner.flag.load(Ordering::Acquire)
    })
}

/// Frees a `CadfCancelToken` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_cancel_token_free(token: *mut CadfCancelToken) {
    crate::ffi_guard_value!((), {
        if !token.is_null() {
            // SAFETY: `token` was allocated by `Box::into_raw` in this crate.
            unsafe {
                drop(Box::from_raw(token));
            }
        }
    });
}

/// Frees a `CadfSpaceReader` handle. Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_space_reader_free(reader: *mut CadfSpaceReader) {
    crate::ffi_guard_value!((), {
        if !reader.is_null() {
            // SAFETY: `reader` was allocated by `Box::into_raw` in this crate.
            unsafe {
                drop(Box::from_raw(reader));
            }
        }
    });
}
