//! Typed extension/custom-entity/blob accessors and D2 Host-DB deterministic sidecar codec.

use cadf::{
    decode_extensions_chunk, encode_extensions_chunk, verify_xxh3_64, xxh3_64, BindingKind,
    ExtensionDecl, ExtensionRecord, Limits, WorkBudget,
};

use crate::error::{CadfStatus, FfiError, FfiResult};
use crate::handles::{CadfByteBuffer, CadfDoc};
use crate::types::{
    parse_binding_kind, read_slice, CadfAabb3, CadfBytesView, CadfCustomEntityInfo,
    CadfExtensionDecl, CadfExtensionRecordInfo, CadfStrView, CadfTypedRef, CADF_BINDING_DOCUMENT,
    CADF_BINDING_ENTITY, CADF_BINDING_MULTI_ENTITY,
};

/// Four-byte magic prefix for the deterministic D2 Host-DB sidecar blob.
const SIDECAR_MAGIC: [u8; 4] = *b"CSDC";
/// Wire version for the D2 Host-DB sidecar blob.
const SIDECAR_VERSION: u16 = 1;

// ---------------------------------------------------------------------------
// Extension declarations
// ---------------------------------------------------------------------------

/// Declares an extension in `doc.extensions.extensions_used` (and optionally `extensions_required`).
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_declare_extension(
    doc: *mut CadfDoc,
    decl: *const CadfExtensionDecl,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if decl.is_null() {
            return Err(FfiError::null_ptr("decl"));
        }
        // SAFETY: `decl` is non-null.
        let d = unsafe { *decl };
        // SAFETY: validated inside `as_str`.
        let name = unsafe { d.name.as_str("decl.name")? };
        if name.is_empty() {
            return Err(FfiError::invalid_arg("extension name must not be empty"));
        }
        // SAFETY: `doc` is non-null.
        let ext = unsafe { &mut (*doc).doc.extensions };
        let entry = ExtensionDecl {
            id: d.id,
            name: name.to_owned(),
            version_major: d.version_major,
            version_minor: d.version_minor,
        };
        if let Some(existing) = ext.extensions_used.iter_mut().find(|e| e.id == entry.id) {
            *existing = entry;
        } else {
            ext.extensions_used.push(entry);
        }
        if d.required {
            if !ext.extensions_required.contains(&d.id) {
                ext.extensions_required.push(d.id);
            }
        } else {
            ext.extensions_required.retain(|&id| id != d.id);
        }
        Ok(())
    })
}

/// Returns the number of declared extensions in `doc.extensions.extensions_used`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_extension_decl_count(doc: *const CadfDoc) -> usize {
    crate::ffi_guard_value!(0, {
        if doc.is_null() {
            return 0;
        }
        // SAFETY: `doc` is non-null.
        unsafe { (*doc).doc.extensions.extensions_used.len() }
    })
}

/// Reads the `index`-th declared extension into `*out_decl`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_get_extension_decl(
    doc: *const CadfDoc,
    index: usize,
    out_decl: *mut CadfExtensionDecl,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_decl.is_null() {
            return Err(FfiError::null_ptr("out_decl"));
        }
        // SAFETY: `doc` is non-null.
        let ext = unsafe { &(*doc).doc.extensions };
        let decl = ext
            .extensions_used
            .get(index)
            .ok_or_else(|| FfiError::invalid_arg("extension_decl index out of bounds"))?;
        let required = ext.extensions_required.contains(&decl.id);
        // SAFETY: `out_decl` is non-null.
        unsafe {
            *out_decl = CadfExtensionDecl {
                id: decl.id,
                version_major: decl.version_major,
                version_minor: decl.version_minor,
                required,
                name: CadfStrView::from_str(&decl.name),
            };
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Custom entities (read)
// ---------------------------------------------------------------------------

/// Returns the number of `CustomEntityEnvelope` entries in `doc`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_custom_entity_count(doc: *const CadfDoc) -> usize {
    crate::ffi_guard_value!(0, {
        if doc.is_null() {
            return 0;
        }
        // SAFETY: `doc` is non-null.
        unsafe { (*doc).doc.extensions.custom_entities.len() }
    })
}

/// Reads the `index`-th `CustomEntityEnvelope` into `*out_info`.
///
/// Borrowed pointers (`refs_ptr`, `payload.ptr`) remain valid until the next call to
/// `cadf_doc_get_custom_entity`, `cadf_doc_get_extension_record`, or mutation/free of `doc`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_get_custom_entity(
    doc: *mut CadfDoc,
    index: usize,
    out_info: *mut CadfCustomEntityInfo,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_info.is_null() {
            return Err(FfiError::null_ptr("out_info"));
        }
        // SAFETY: `doc` is non-null.
        let handle = unsafe { &mut *doc };
        let env = handle
            .doc
            .extensions
            .custom_entities
            .get(index)
            .ok_or_else(|| FfiError::invalid_arg("custom_entity index out of bounds"))?;
        handle.ext_ref_scratch.clear();
        handle
            .ext_ref_scratch
            .extend(env.refs.iter().copied().map(CadfTypedRef::from_cadf));
        let refs_ptr = if handle.ext_ref_scratch.is_empty() {
            std::ptr::null()
        } else {
            handle.ext_ref_scratch.as_ptr()
        };
        // SAFETY: `out_info` is non-null.
        unsafe {
            *out_info = CadfCustomEntityInfo {
                entity_id: env.entity_id.0,
                extension_id: env.extension_id,
                space_id: env.space_id.0,
                layer_id: env.layer_id.0,
                draw_order: env.draw_order,
                aabb: CadfAabb3::from_cadf(env.aabb),
                envelope_transform: env.envelope_transform,
                transform_policy: env.transform_policy.to_u8(),
                has_proxy_geometry_ref: env.proxy_geometry_ref.is_some(),
                proxy_geometry_ref: env.proxy_geometry_ref.unwrap_or(0),
                flags: env.flags,
                refs_ptr,
                refs_len: handle.ext_ref_scratch.len(),
                payload: CadfBytesView::from_slice(&env.payload_bytes),
            };
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Extension records (push & read)
// ---------------------------------------------------------------------------

/// Pushes a single `ExtensionRecord` into `doc.extensions.records`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_extension_record(
    doc: *mut CadfDoc,
    info: *const CadfExtensionRecordInfo,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if info.is_null() {
            return Err(FfiError::null_ptr("info"));
        }
        // SAFETY: `info` is non-null.
        let i = unsafe { *info };
        // SAFETY: validated inside `parse_binding_kind`.
        let binding = unsafe {
            parse_binding_kind(
                i.binding_kind,
                i.on_delete,
                i.on_target_modify,
                i.target_ids_ptr,
                i.target_fingerprints_ptr,
                i.target_count,
            )?
        };
        // SAFETY: validated inside `read_slice`.
        let raw_refs = unsafe { read_slice(i.refs_ptr, i.refs_len, "ext_record.refs")? };
        let mut refs = Vec::with_capacity(raw_refs.len());
        for r in raw_refs {
            refs.push(r.to_cadf()?);
        }
        // SAFETY: validated inside `read_slice`.
        let payload_bytes =
            unsafe { read_slice(i.payload.ptr, i.payload.len, "ext_record.payload")?.to_vec() };
        let rec = ExtensionRecord {
            record_id: i.record_id,
            extension_id: i.extension_id,
            binding,
            flags: i.flags,
            refs,
            payload_bytes,
        };
        rec.validate().map_err(FfiError::from)?;
        // SAFETY: `doc` is non-null.
        let records = unsafe { &mut (*doc).doc.extensions.records };
        if let Some(existing) = records.iter_mut().find(|r| r.record_id == rec.record_id) {
            *existing = rec;
        } else {
            records.push(rec);
        }
        Ok(())
    })
}

/// Returns the number of `ExtensionRecord` entries in `doc`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_extension_record_count(doc: *const CadfDoc) -> usize {
    crate::ffi_guard_value!(0, {
        if doc.is_null() {
            return 0;
        }
        // SAFETY: `doc` is non-null.
        unsafe { (*doc).doc.extensions.records.len() }
    })
}

/// Reads the `index`-th `ExtensionRecord` into `*out_info`.
///
/// Borrowed pointers remain valid until the next `cadf_doc_get_extension_record`,
/// `cadf_doc_get_custom_entity`, or mutation/free of `doc`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_get_extension_record(
    doc: *mut CadfDoc,
    index: usize,
    out_info: *mut CadfExtensionRecordInfo,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_info.is_null() {
            return Err(FfiError::null_ptr("out_info"));
        }
        // SAFETY: `doc` is non-null.
        let handle = unsafe { &mut *doc };
        let rec = handle
            .doc
            .extensions
            .records
            .get(index)
            .ok_or_else(|| FfiError::invalid_arg("extension_record index out of bounds"))?;

        handle.ext_ref_scratch.clear();
        handle
            .ext_ref_scratch
            .extend(rec.refs.iter().copied().map(CadfTypedRef::from_cadf));
        handle.ext_target_ids_scratch.clear();
        handle.ext_target_fps_scratch.clear();

        let (binding_kind, on_delete, on_target_modify) = match &rec.binding {
            BindingKind::DocumentScoped => (CADF_BINDING_DOCUMENT, 0, 0),
            BindingKind::EntityAttached {
                target_id,
                on_delete,
                target_fingerprint,
                on_target_modify,
            } => {
                handle.ext_target_ids_scratch.push(target_id.0);
                handle.ext_target_fps_scratch.push(*target_fingerprint);
                (
                    CADF_BINDING_ENTITY,
                    on_delete.to_u8(),
                    on_target_modify.to_u8(),
                )
            }
            BindingKind::MultiEntityAttached {
                target_ids,
                on_any_delete,
                target_fingerprints,
                on_target_modify,
            } => {
                handle
                    .ext_target_ids_scratch
                    .extend(target_ids.iter().map(|id| id.0));
                handle
                    .ext_target_fps_scratch
                    .extend_from_slice(target_fingerprints);
                (
                    CADF_BINDING_MULTI_ENTITY,
                    on_any_delete.to_u8(),
                    on_target_modify.to_u8(),
                )
            }
        };

        let refs_ptr = if handle.ext_ref_scratch.is_empty() {
            std::ptr::null()
        } else {
            handle.ext_ref_scratch.as_ptr()
        };
        let tids_ptr = if handle.ext_target_ids_scratch.is_empty() {
            std::ptr::null()
        } else {
            handle.ext_target_ids_scratch.as_ptr()
        };
        let tfps_ptr = if handle.ext_target_fps_scratch.is_empty() {
            std::ptr::null()
        } else {
            handle.ext_target_fps_scratch.as_ptr()
        };

        // SAFETY: `out_info` is non-null.
        unsafe {
            *out_info = CadfExtensionRecordInfo {
                record_id: rec.record_id,
                extension_id: rec.extension_id,
                binding_kind,
                on_delete,
                on_target_modify,
                target_ids_ptr: tids_ptr,
                target_fingerprints_ptr: tfps_ptr,
                target_count: handle.ext_target_ids_scratch.len(),
                flags: rec.flags,
                refs_ptr,
                refs_len: handle.ext_ref_scratch.len(),
                payload: CadfBytesView::from_slice(&rec.payload_bytes),
            };
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Blobs
// ---------------------------------------------------------------------------

/// Inserts or replaces an authoritative binary blob keyed by `blob_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_set_blob(
    doc: *mut CadfDoc,
    blob_id: u64,
    data: *const u8,
    len: usize,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        // SAFETY: validated inside `read_slice`.
        let bytes = unsafe { read_slice(data, len, "data")?.to_vec() };
        // SAFETY: `doc` is non-null.
        unsafe { (*doc).doc.blobs.insert(blob_id, bytes) };
        Ok(())
    })
}

/// Returns the number of authoritative blobs in `doc`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_blob_count(doc: *const CadfDoc) -> usize {
    crate::ffi_guard_value!(0, {
        if doc.is_null() {
            return 0;
        }
        // SAFETY: `doc` is non-null.
        unsafe { (*doc).doc.blobs.len() }
    })
}

/// Reads the `index`-th blob ID and borrowed byte slice into `*out_blob_id` and `*out_data`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_get_blob(
    doc: *const CadfDoc,
    index: usize,
    out_blob_id: *mut u64,
    out_data: *mut CadfBytesView,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_blob_id.is_null() {
            return Err(FfiError::null_ptr("out_blob_id"));
        }
        if out_data.is_null() {
            return Err(FfiError::null_ptr("out_data"));
        }
        // SAFETY: `doc` is non-null.
        let (&blob_id, bytes) = unsafe { &(*doc).doc.blobs }
            .iter()
            .nth(index)
            .ok_or_else(|| FfiError::invalid_arg("blob index out of bounds"))?;
        // SAFETY: output pointers are non-null.
        unsafe {
            *out_blob_id = blob_id;
            *out_data = CadfBytesView::from_slice(bytes);
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// D2 Deterministic Host-DB Sidecar (`CSDC` magic + version + xxHash3-64)
// ---------------------------------------------------------------------------

struct SidecarCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SidecarCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> FfiResult<&'a [u8]> {
        if len > self.remaining() {
            return Err(FfiError::new(
                CadfStatus::CadfErrFormat,
                "unexpected EOF in CADF sidecar blob",
            ));
        }
        let s = &self.bytes[self.pos..self.pos + len];
        self.pos += len;
        Ok(s)
    }

    fn read_u16(&mut self) -> FfiResult<u16> {
        let b = self.read_slice(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> FfiResult<u32> {
        let b = self.read_slice(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> FfiResult<u64> {
        let b = self.read_slice(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }
}

/// Exports all `ExtensionStore` data (`extensions_used`, `extensions_required`,
/// `CustomEntityEnvelope`s, `ExtensionRecord`s), all `blobs`, and all `Metadata.properties`
/// into a deterministic, self-checksummed binary blob (`CSDC` magic + version + `xxHash3-64`)
/// suitable for D2 Host-DB `ACAD_NOD -> CADF_SIDECAR` Xrecord storage.
///
/// The caller owns `*out_buf` and must free it with `cadf_byte_buffer_free`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_export_sidecar_bytes(
    doc: *const CadfDoc,
    out_buf: *mut *mut CadfByteBuffer,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_buf.is_null() {
            return Err(FfiError::null_ptr("out_buf"));
        }
        // SAFETY: `doc` is non-null.
        let inner = unsafe { &(*doc).doc };

        let ext_bytes = encode_extensions_chunk(&inner.extensions).map_err(FfiError::from)?;
        let ext_len = u32::try_from(ext_bytes.len())
            .map_err(|_| FfiError::invalid_arg("sidecar extension chunk exceeds u32"))?;

        let mut body = Vec::new();
        body.extend_from_slice(&ext_len.to_le_bytes());
        body.extend_from_slice(&ext_bytes);

        let blob_count = u32::try_from(inner.blobs.len())
            .map_err(|_| FfiError::invalid_arg("sidecar blob count exceeds u32"))?;
        body.extend_from_slice(&blob_count.to_le_bytes());
        for (&blob_id, blob_data) in &inner.blobs {
            let blen = u32::try_from(blob_data.len())
                .map_err(|_| FfiError::invalid_arg("sidecar blob exceeds u32"))?;
            body.extend_from_slice(&blob_id.to_le_bytes());
            body.extend_from_slice(&blen.to_le_bytes());
            body.extend_from_slice(blob_data);
        }

        // Collect metadata properties sorted deterministically by key string.
        let mut props: Vec<(&str, &str)> = inner
            .metadata
            .properties
            .iter()
            .map(|(&k, &v)| {
                (
                    inner.strings.get(k).unwrap_or(""),
                    inner.strings.get(v).unwrap_or(""),
                )
            })
            .collect();
        props.sort_unstable();

        let prop_count = u32::try_from(props.len())
            .map_err(|_| FfiError::invalid_arg("sidecar metadata properties exceed u32"))?;
        body.extend_from_slice(&prop_count.to_le_bytes());
        for (k, v) in props {
            let klen = u32::try_from(k.len())
                .map_err(|_| FfiError::invalid_arg("sidecar property key exceeds u32"))?;
            let vlen = u32::try_from(v.len())
                .map_err(|_| FfiError::invalid_arg("sidecar property value exceeds u32"))?;
            body.extend_from_slice(&klen.to_le_bytes());
            body.extend_from_slice(k.as_bytes());
            body.extend_from_slice(&vlen.to_le_bytes());
            body.extend_from_slice(v.as_bytes());
        }

        let checksum = xxh3_64(&body);
        let mut out = Vec::with_capacity(16 + body.len());
        out.extend_from_slice(&SIDECAR_MAGIC);
        out.extend_from_slice(&SIDECAR_VERSION.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&body);

        // SAFETY: `out_buf` is non-null.
        unsafe {
            *out_buf = Box::into_raw(Box::new(CadfByteBuffer { data: out }));
        }
        Ok(())
    })
}

/// Validates and imports a `CSDC` sidecar blob produced by `cadf_doc_export_sidecar_bytes`,
/// restoring `extensions_used`, `extensions_required`, `CustomEntityEnvelope`s,
/// `ExtensionRecord`s, `blobs`, and `Metadata.properties` verbatim into `doc`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_import_sidecar_bytes(
    doc: *mut CadfDoc,
    data: *const u8,
    len: usize,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if data.is_null() {
            return Err(FfiError::null_ptr("data"));
        }
        // SAFETY: `data` is non-null and valid for `len` bytes per caller contract.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        if bytes.len() < 16 {
            return Err(FfiError::new(
                CadfStatus::CadfErrFormat,
                "sidecar blob shorter than 16-byte header",
            ));
        }
        let mut cur = SidecarCursor::new(bytes);
        let magic = cur.read_slice(4)?;
        if magic != SIDECAR_MAGIC {
            return Err(FfiError::new(
                CadfStatus::CadfErrFormat,
                "invalid sidecar magic (expected CSDC)",
            ));
        }
        let version = cur.read_u16()?;
        if version != SIDECAR_VERSION {
            return Err(FfiError::new(
                CadfStatus::CadfErrUnsupported,
                format!("unsupported sidecar version: {version}"),
            ));
        }
        let reserved = cur.read_u16()?;
        if reserved != 0 {
            return Err(FfiError::new(
                CadfStatus::CadfErrFormat,
                "non-zero reserved field in sidecar header",
            ));
        }
        let expected_checksum = cur.read_u64()?;
        let body = &bytes[16..];
        verify_xxh3_64(body, expected_checksum).map_err(FfiError::from)?;

        let ext_len = cur.read_u32()? as usize;
        let ext_bytes = cur.read_slice(ext_len)?;
        let limits = Limits::default();
        let mut budget = WorkBudget::new(limits.max_work_units);
        let decoded_ext =
            decode_extensions_chunk(ext_bytes, &limits, &mut budget).map_err(FfiError::from)?;

        let blob_count = cur.read_u32()? as usize;
        let mut decoded_blobs = Vec::with_capacity(blob_count);
        for _ in 0..blob_count {
            let blob_id = cur.read_u64()?;
            let blen = cur.read_u32()? as usize;
            let bbytes = cur.read_slice(blen)?;
            decoded_blobs.push((blob_id, bbytes.to_vec()));
        }

        let prop_count = cur.read_u32()? as usize;
        let mut decoded_props = Vec::with_capacity(prop_count);
        for _ in 0..prop_count {
            let klen = cur.read_u32()? as usize;
            let kbytes = cur.read_slice(klen)?;
            let vlen = cur.read_u32()? as usize;
            let vbytes = cur.read_slice(vlen)?;
            let kstr = std::str::from_utf8(kbytes).map_err(|_| {
                FfiError::new(CadfStatus::CadfErrFormat, "invalid UTF-8 sidecar key")
            })?;
            let vstr = std::str::from_utf8(vbytes).map_err(|_| {
                FfiError::new(CadfStatus::CadfErrFormat, "invalid UTF-8 sidecar value")
            })?;
            decoded_props.push((kstr.to_owned(), vstr.to_owned()));
        }

        if cur.remaining() != 0 {
            return Err(FfiError::new(
                CadfStatus::CadfErrFormat,
                "unexpected trailing bytes in sidecar blob",
            ));
        }

        // Apply atomically to `doc` after full validation.
        // SAFETY: `doc` is non-null.
        let inner = unsafe { &mut (*doc).doc };

        for decl in decoded_ext.extensions_used {
            if let Some(existing) = inner
                .extensions
                .extensions_used
                .iter_mut()
                .find(|e| e.id == decl.id)
            {
                *existing = decl;
            } else {
                inner.extensions.extensions_used.push(decl);
            }
        }
        for req_id in decoded_ext.extensions_required {
            if !inner.extensions.extensions_required.contains(&req_id) {
                inner.extensions.extensions_required.push(req_id);
            }
        }
        for env in decoded_ext.custom_entities {
            if let Some(existing) = inner
                .extensions
                .custom_entities
                .iter_mut()
                .find(|c| c.entity_id == env.entity_id)
            {
                *existing = env;
            } else {
                inner.extensions.custom_entities.push(env);
            }
        }
        for rec in decoded_ext.records {
            if let Some(existing) = inner
                .extensions
                .records
                .iter_mut()
                .find(|r| r.record_id == rec.record_id)
            {
                *existing = rec;
            } else {
                inner.extensions.records.push(rec);
            }
        }
        for (blob_id, blob_data) in decoded_blobs {
            inner.blobs.insert(blob_id, blob_data);
        }
        for (k, v) in decoded_props {
            let kid = inner.strings.intern(&k).map_err(FfiError::from)?;
            let vid = inner.strings.intern(&v).map_err(FfiError::from)?;
            inner.metadata.properties.insert(kid, vid);
        }

        Ok(())
    })
}
