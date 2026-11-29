//! Document and IndexedReader I/O functions (`open_path`, `open_buffer`, `save_path`, `save_buffer`, spatial queries).

use std::ffi::{c_char, CStr};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use cadf::{
    CodecId, Document, FileSource, IndexedReader, Limits, SafeWriteOptions, SliceSource,
    SnapshotWriteOptions, SpaceId,
};

use crate::error::{CadfStatus, FfiError, FfiResult};
use crate::handles::{CadfByteBuffer, CadfDoc, CadfIndexedReader};
use crate::types::{
    parse_codec_id, read_slice, validate_struct_size, CadfAabb3, CadfLoadOptions, CadfSaveOptions,
};

/// Parses an optional `CadfLoadOptions` pointer into `(Limits, Vec<String>)`.
///
/// # Safety
/// If `options` is non-null, it must point to a valid `CadfLoadOptions`.
unsafe fn parse_load_options(options: *const CadfLoadOptions) -> FfiResult<(Limits, Vec<String>)> {
    if options.is_null() {
        return Ok((Limits::default(), Vec::new()));
    }
    // SAFETY: caller guarantees `options` is readable.
    let opts = unsafe { *options };
    validate_struct_size::<CadfLoadOptions>("CadfLoadOptions", opts.struct_size)?;

    let limits = if opts.limits.is_null() {
        Limits::default()
    } else {
        // SAFETY: caller guarantees `opts.limits` is readable when non-null.
        let lim = unsafe { *opts.limits };
        lim.to_cadf()?
    };

    // SAFETY: caller guarantees `supported_extensions` is valid for `supported_extensions_len`.
    let views = unsafe {
        read_slice(
            opts.supported_extensions,
            opts.supported_extensions_len,
            "supported_extensions",
        )?
    };
    let mut exts = Vec::with_capacity(views.len());
    for v in views {
        // SAFETY: each view points to valid UTF-8 per caller contract.
        let s = unsafe { v.as_str("supported_extensions[i]")? };
        exts.push(s.to_owned());
    }
    Ok((limits, exts))
}

/// Parses a NUL-terminated UTF-8 C path string into an owned `PathBuf`.
///
/// # Safety
/// `path` must be a valid NUL-terminated C string when non-null.
unsafe fn parse_c_path(path: *const c_char, name: &str) -> FfiResult<PathBuf> {
    if path.is_null() {
        return Err(FfiError::null_ptr(name));
    }
    // SAFETY: checked non-null; caller guarantees NUL-terminated C string.
    let cstr = unsafe { CStr::from_ptr(path) };
    let s = cstr
        .to_str()
        .map_err(|_| FfiError::invalid_arg(format!("{name} is not valid UTF-8")))?;
    if s.is_empty() {
        return Err(FfiError::invalid_arg(format!("{name} must not be empty")));
    }
    Ok(PathBuf::from(s))
}

struct ParsedSaveOptions<'a> {
    codec: CodecId,
    snapshot: SnapshotWriteOptions,
    create_backup: bool,
    cancel: Option<&'a std::sync::atomic::AtomicBool>,
}

/// Parses an optional `CadfSaveOptions` pointer.
///
/// # Safety
/// If `options` is non-null, it must point to a valid `CadfSaveOptions` and its `cancel_token`
/// (if non-null) must remain alive for `'a`.
unsafe fn parse_save_options<'a>(
    options: *const CadfSaveOptions,
) -> FfiResult<ParsedSaveOptions<'a>> {
    if options.is_null() {
        return Ok(ParsedSaveOptions {
            codec: CodecId::ByteStreamSplitLz4,
            snapshot: SnapshotWriteOptions::default(),
            create_backup: false,
            cancel: None,
        });
    }
    // SAFETY: caller guarantees `options` is readable.
    let opts = unsafe { *options };
    validate_struct_size::<CadfSaveOptions>("CadfSaveOptions", opts.struct_size)?;

    let codec = parse_codec_id(opts.codec_id)?;
    let generation = if opts.generation == 0 {
        1
    } else {
        opts.generation
    };
    let snapshot = SnapshotWriteOptions {
        generation,
        max_disposable_bytes: opts
            .has_max_disposable_bytes
            .then_some(opts.max_disposable_bytes),
    };
    let cancel = if opts.cancel_token.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `cancel_token` is valid for the duration of the save call.
        let tok = unsafe { &*opts.cancel_token };
        Some(tok.flag.as_ref())
    };
    Ok(ParsedSaveOptions {
        codec,
        snapshot,
        create_backup: opts.create_backup,
        cancel,
    })
}

/// Opens a `.cadf` container from a UTF-8 file path.
///
/// `options` may be `NULL` to use default limits and no extra required extensions.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_open_path(
    path: *const c_char,
    options: *const CadfLoadOptions,
    out_doc: *mut *mut CadfDoc,
) -> CadfStatus {
    crate::ffi_guard!({
        if out_doc.is_null() {
            return Err(FfiError::null_ptr("out_doc"));
        }
        // SAFETY: validated inside helper.
        let p = unsafe { parse_c_path(path, "path")? };
        // SAFETY: validated inside helper.
        let (limits, exts) = unsafe { parse_load_options(options)? };
        let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        let doc = Document::open_path(p, limits, &ext_refs).map_err(FfiError::from)?;
        // SAFETY: `out_doc` is non-null.
        unsafe {
            *out_doc = Box::into_raw(Box::new(CadfDoc::new(doc)));
        }
        Ok(())
    })
}

/// Opens a `.cadf` container from an in-memory byte buffer.
///
/// `options` may be `NULL` to use default limits and no extra required extensions.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_open_buffer(
    data: *const u8,
    len: usize,
    options: *const CadfLoadOptions,
    out_doc: *mut *mut CadfDoc,
) -> CadfStatus {
    crate::ffi_guard!({
        if out_doc.is_null() {
            return Err(FfiError::null_ptr("out_doc"));
        }
        if data.is_null() {
            return Err(FfiError::null_ptr("data"));
        }
        // SAFETY: `data` is non-null and valid for `len` bytes per caller contract.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        // SAFETY: validated inside helper.
        let (limits, exts) = unsafe { parse_load_options(options)? };
        let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        let doc =
            Document::open(SliceSource::new(bytes), limits, &ext_refs).map_err(FfiError::from)?;
        // SAFETY: `out_doc` is non-null.
        unsafe {
            *out_doc = Box::into_raw(Box::new(CadfDoc::new(doc)));
        }
        Ok(())
    })
}

/// Encodes and atomically saves `doc` to a UTF-8 file path.
///
/// `options` may be `NULL` to use default `ByteStreamSplitLz4` codec and generation `1`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_save_path(
    doc: *const CadfDoc,
    path: *const c_char,
    options: *const CadfSaveOptions,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        // SAFETY: validated inside helper.
        let p = unsafe { parse_c_path(path, "path")? };
        // SAFETY: validated inside helper.
        let opts = unsafe { parse_save_options(options)? };
        if let Some(flag) = opts.cancel {
            if flag.load(Ordering::Acquire) {
                return Err(FfiError::new(
                    CadfStatus::CadfErrCancelled,
                    "save cancelled before encode",
                ));
            }
        }
        // SAFETY: `doc` is non-null and valid per caller contract.
        let inner = unsafe { &*doc };
        let safe_opts = SafeWriteOptions {
            cancel: opts.cancel,
            create_backup: opts.create_backup,
            crash_at: None,
        };
        inner
            .doc
            .save_to_path(p, opts.codec, &opts.snapshot, &safe_opts)
            .map_err(FfiError::from)?;
        Ok(())
    })
}

/// Encodes `doc` into a Rust-owned `CadfByteBuffer`.
///
/// The caller owns `*out_buf` and must free it via `cadf_byte_buffer_free`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_save_buffer(
    doc: *const CadfDoc,
    options: *const CadfSaveOptions,
    out_buf: *mut *mut CadfByteBuffer,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_buf.is_null() {
            return Err(FfiError::null_ptr("out_buf"));
        }
        // SAFETY: validated inside helper.
        let opts = unsafe { parse_save_options(options)? };
        if let Some(flag) = opts.cancel {
            if flag.load(Ordering::Acquire) {
                return Err(FfiError::new(
                    CadfStatus::CadfErrCancelled,
                    "save cancelled before encode",
                ));
            }
        }
        // SAFETY: `doc` is non-null and valid per caller contract.
        let inner = unsafe { &*doc };
        let (bytes, _stats) = inner
            .doc
            .encode_to_vec(opts.codec, &opts.snapshot)
            .map_err(FfiError::from)?;
        if let Some(flag) = opts.cancel {
            if flag.load(Ordering::Acquire) {
                return Err(FfiError::new(
                    CadfStatus::CadfErrCancelled,
                    "save cancelled after encode",
                ));
            }
        }
        // SAFETY: `out_buf` is non-null.
        unsafe {
            *out_buf = Box::into_raw(Box::new(CadfByteBuffer { data: bytes }));
        }
        Ok(())
    })
}

/// Opens a `.cadf` container for lazy spatial-indexed queries without decoding tiles.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_indexed_reader_open_path(
    path: *const c_char,
    options: *const CadfLoadOptions,
    out_reader: *mut *mut CadfIndexedReader,
) -> CadfStatus {
    crate::ffi_guard!({
        if out_reader.is_null() {
            return Err(FfiError::null_ptr("out_reader"));
        }
        // SAFETY: validated inside helper.
        let p = unsafe { parse_c_path(path, "path")? };
        // SAFETY: validated inside helper.
        let (limits, exts) = unsafe { parse_load_options(options)? };
        let ext_refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        let source = FileSource::open(p).map_err(FfiError::from)?;
        let reader =
            IndexedReader::open_indexed(source, limits, &ext_refs).map_err(FfiError::from)?;
        // SAFETY: `out_reader` is non-null.
        unsafe {
            *out_reader = Box::into_raw(Box::new(CadfIndexedReader { reader }));
        }
        Ok(())
    })
}

/// Queries the number of indexed spaces in `reader` and optionally writes their `SpaceId`s.
///
/// If `out_space_ids` is `NULL`, writes only `*out_count`. Otherwise copies up to `capacity`
/// space IDs and writes the total count into `*out_count`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_indexed_reader_space_ids(
    reader: *const CadfIndexedReader,
    out_space_ids: *mut u32,
    capacity: usize,
    out_count: *mut usize,
) -> CadfStatus {
    crate::ffi_guard!({
        if reader.is_null() {
            return Err(FfiError::null_ptr("reader"));
        }
        if out_count.is_null() {
            return Err(FfiError::null_ptr("out_count"));
        }
        // SAFETY: `reader` is non-null and valid.
        let inner = unsafe { &*reader };
        let ids = inner.reader.space_ids();
        // SAFETY: `out_count` is non-null.
        unsafe {
            *out_count = ids.len();
        }
        if !out_space_ids.is_null() && capacity > 0 {
            let n = ids.len().min(capacity);
            // SAFETY: caller guarantees `out_space_ids` has room for `capacity` elements.
            let dst = unsafe { std::slice::from_raw_parts_mut(out_space_ids, n) };
            for (i, sid) in ids.iter().take(n).enumerate() {
                dst[i] = sid.0;
            }
        }
        Ok(())
    })
}

/// Queries spatial tile chunk IDs intersecting `aabb` in `space_id` without reading tile payloads.
///
/// If `out_chunk_ids` is `NULL`, writes only the total matching tile count into `*out_count`.
/// Otherwise copies up to `capacity` chunk IDs and writes the total count into `*out_count`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_indexed_reader_query_aabb(
    reader: *const CadfIndexedReader,
    space_id: u32,
    aabb: *const CadfAabb3,
    out_chunk_ids: *mut u64,
    capacity: usize,
    out_count: *mut usize,
) -> CadfStatus {
    crate::ffi_guard!({
        if reader.is_null() {
            return Err(FfiError::null_ptr("reader"));
        }
        if aabb.is_null() {
            return Err(FfiError::null_ptr("aabb"));
        }
        if out_count.is_null() {
            return Err(FfiError::null_ptr("out_count"));
        }
        // SAFETY: `reader` and `aabb` are non-null.
        let inner = unsafe { &*reader };
        let bbox = unsafe { (*aabb).to_cadf()? };
        let chunk_ids = inner
            .reader
            .query_space_tiles(SpaceId(space_id), &bbox, |_| true)
            .map_err(FfiError::from)?;
        // SAFETY: `out_count` is non-null.
        unsafe {
            *out_count = chunk_ids.len();
        }
        if !out_chunk_ids.is_null() && capacity > 0 {
            let n = chunk_ids.len().min(capacity);
            // SAFETY: caller guarantees `out_chunk_ids` has room for `capacity` elements.
            let dst = unsafe { std::slice::from_raw_parts_mut(out_chunk_ids, n) };
            dst.copy_from_slice(&chunk_ids[..n]);
        }
        Ok(())
    })
}
