//! Typed extension/custom-entity/blob accessors and D2 Host-DB deterministic sidecar codec.

use std::collections::BTreeMap;

use cadf::{
    decode_extensions_chunk, encode_extensions_chunk, verify_xxh3_64, xxh3_64, Aabb3, BindingKind,
    BlockId, ExtensionDecl, ExtensionRecord, LayerId, LayoutKind, Limits, LinetypeId, RefKind,
    SpaceId, TextStyleId, TypedRef, WorkBudget,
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
/// Wire version for the D2 Host-DB sidecar blob (v2 adds table name maps & AABB/extents metadata).
const SIDECAR_VERSION: u16 = 2;
/// Space kind tag for `LayoutKind::ModelSpace` in v2 sidecar space maps.
const SIDECAR_SPACE_MODEL: u8 = 0;
/// Space kind tag for `LayoutKind::PaperSpace` in v2 sidecar space maps.
const SIDECAR_SPACE_PAPER: u8 = 1;
/// Space kind tag for `BlockDefinition` space in v2 sidecar space maps.
const SIDECAR_SPACE_BLOCK: u8 = 2;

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

    fn read_u8(&mut self) -> FfiResult<u8> {
        let b = self.read_slice(1)?;
        Ok(b[0])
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

    fn read_f64(&mut self) -> FfiResult<f64> {
        let b = self.read_slice(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_str(&mut self, ctx: &str) -> FfiResult<String> {
        let len = self.read_u32()? as usize;
        let bytes = self.read_slice(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| FfiError::new(CadfStatus::CadfErrFormat, format!("invalid UTF-8 {ctx}")))
    }

    fn read_aabb3(&mut self) -> FfiResult<Aabb3> {
        let min = [self.read_f64()?, self.read_f64()?, self.read_f64()?];
        let max = [self.read_f64()?, self.read_f64()?, self.read_f64()?];
        Aabb3::new(min, max).map_err(FfiError::from)
    }
}

fn write_str(body: &mut Vec<u8>, s: &str, ctx: &str) -> FfiResult<()> {
    let len = u32::try_from(s.len())
        .map_err(|_| FfiError::invalid_arg(format!("sidecar {ctx} exceeds u32")))?;
    body.extend_from_slice(&len.to_le_bytes());
    body.extend_from_slice(s.as_bytes());
    Ok(())
}

fn write_aabb3(body: &mut Vec<u8>, aabb: &Aabb3) {
    for v in aabb.min {
        body.extend_from_slice(&v.to_le_bytes());
    }
    for v in aabb.max {
        body.extend_from_slice(&v.to_le_bytes());
    }
}

fn write_id_name_map(body: &mut Vec<u8>, entries: &[(u32, &str)], ctx: &str) -> FfiResult<()> {
    let count = u32::try_from(entries.len())
        .map_err(|_| FfiError::invalid_arg(format!("sidecar {ctx} count exceeds u32")))?;
    body.extend_from_slice(&count.to_le_bytes());
    for &(id, name) in entries {
        body.extend_from_slice(&id.to_le_bytes());
        write_str(body, name, ctx)?;
    }
    Ok(())
}

fn alloc_sidecar_vec<T>(
    cur: &SidecarCursor<'_>,
    count: usize,
    min_entry_bytes: usize,
) -> FfiResult<Vec<T>> {
    if count > cur.remaining() / min_entry_bytes {
        return Err(FfiError::new(
            CadfStatus::CadfErrFormat,
            "sidecar entry count exceeds remaining payload",
        ));
    }
    let mut v = Vec::new();
    v.try_reserve(count)
        .map_err(|_| FfiError::new(CadfStatus::CadfErrBudget, "sidecar allocation failed"))?;
    Ok(v)
}

fn read_id_name_map(cur: &mut SidecarCursor<'_>, ctx: &str) -> FfiResult<Vec<(u32, String)>> {
    let count = cur.read_u32()? as usize;
    let mut out = alloc_sidecar_vec(cur, count, 8)?;
    for _ in 0..count {
        let id = cur.read_u32()?;
        let name = cur.read_str(ctx)?;
        out.push((id, name));
    }
    Ok(out)
}

fn is_zero_aabb(aabb: &Aabb3) -> bool {
    aabb.min == [0.0, 0.0, 0.0] && aabb.max == [0.0, 0.0, 0.0]
}

fn remap_typed_refs(
    refs: &mut [TypedRef],
    layer_remap: &BTreeMap<u32, LayerId>,
    linetype_remap: &BTreeMap<u32, LinetypeId>,
    text_style_remap: &BTreeMap<u32, TextStyleId>,
    block_remap: &BTreeMap<u32, BlockId>,
) {
    for r in refs {
        match r.kind {
            RefKind::Layer => {
                if let Some(&new_id) = layer_remap.get(&(r.target_id as u32)) {
                    r.target_id = u64::from(new_id.0);
                }
            }
            RefKind::Linetype => {
                if let Some(&new_id) = linetype_remap.get(&(r.target_id as u32)) {
                    r.target_id = u64::from(new_id.0);
                }
            }
            RefKind::TextStyle => {
                if let Some(&new_id) = text_style_remap.get(&(r.target_id as u32)) {
                    r.target_id = u64::from(new_id.0);
                }
            }
            RefKind::BlockDef => {
                if let Some(&new_id) = block_remap.get(&(r.target_id as u32)) {
                    r.target_id = u64::from(new_id.0);
                }
            }
            _ => {}
        }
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
            write_str(&mut body, k, "property key")?;
            write_str(&mut body, v, "property value")?;
        }

        // v2 section: original table ID -> name maps and block/layout bounds for host-neutral remapping.
        let mut layer_names: Vec<(u32, &str)> = inner
            .tables
            .layers
            .iter()
            .map(|l| (l.id.0, inner.strings.get(l.name).unwrap_or("")))
            .collect();
        layer_names.sort_unstable_by_key(|&(id, _)| id);
        write_id_name_map(&mut body, &layer_names, "layer name")?;

        let mut linetype_names: Vec<(u32, &str)> = inner
            .tables
            .linetypes
            .iter()
            .map(|lt| (lt.id.0, inner.strings.get(lt.name).unwrap_or("")))
            .collect();
        linetype_names.sort_unstable_by_key(|&(id, _)| id);
        write_id_name_map(&mut body, &linetype_names, "linetype name")?;

        let mut text_style_names: Vec<(u32, &str)> = inner
            .tables
            .text_styles
            .iter()
            .map(|ts| (ts.id.0, inner.strings.get(ts.name).unwrap_or("")))
            .collect();
        text_style_names.sort_unstable_by_key(|&(id, _)| id);
        write_id_name_map(&mut body, &text_style_names, "text style name")?;

        let mut block_names: Vec<(u32, &str)> = inner
            .tables
            .blocks
            .iter()
            .map(|b| (b.id.0, inner.strings.get(b.name).unwrap_or("")))
            .collect();
        block_names.sort_unstable_by_key(|&(id, _)| id);
        write_id_name_map(&mut body, &block_names, "block name")?;

        let mut space_names: Vec<(u32, u8, &str)> = Vec::new();
        for layout in &inner.tables.layouts {
            let kind = match layout.kind {
                LayoutKind::ModelSpace => SIDECAR_SPACE_MODEL,
                LayoutKind::PaperSpace => SIDECAR_SPACE_PAPER,
            };
            space_names.push((
                layout.space_id.0,
                kind,
                inner.strings.get(layout.name).unwrap_or(""),
            ));
        }
        for blk in &inner.tables.blocks {
            space_names.push((
                blk.space_id.0,
                SIDECAR_SPACE_BLOCK,
                inner.strings.get(blk.name).unwrap_or(""),
            ));
        }
        space_names.sort_unstable_by_key(|&(id, kind, _)| (id, kind));
        let space_count = u32::try_from(space_names.len())
            .map_err(|_| FfiError::invalid_arg("sidecar space map count exceeds u32"))?;
        body.extend_from_slice(&space_count.to_le_bytes());
        for (sid, kind, name) in space_names {
            body.extend_from_slice(&sid.to_le_bytes());
            body.push(kind);
            write_str(&mut body, name, "space name")?;
        }

        let mut block_aabbs: Vec<(&str, Aabb3)> = inner
            .tables
            .blocks
            .iter()
            .map(|b| (inner.strings.get(b.name).unwrap_or(""), b.local_aabb))
            .collect();
        block_aabbs.sort_unstable_by(|a, b| a.0.cmp(b.0));
        let blk_aabb_count = u32::try_from(block_aabbs.len())
            .map_err(|_| FfiError::invalid_arg("sidecar block aabb count exceeds u32"))?;
        body.extend_from_slice(&blk_aabb_count.to_le_bytes());
        for (name, aabb) in block_aabbs {
            write_str(&mut body, name, "block aabb name")?;
            write_aabb3(&mut body, &aabb);
        }

        let mut layout_extents: Vec<(u8, &str, Aabb3)> = inner
            .tables
            .layouts
            .iter()
            .map(|l| {
                let kind = match l.kind {
                    LayoutKind::ModelSpace => SIDECAR_SPACE_MODEL,
                    LayoutKind::PaperSpace => SIDECAR_SPACE_PAPER,
                };
                (kind, inner.strings.get(l.name).unwrap_or(""), l.extents)
            })
            .collect();
        layout_extents.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let layout_ext_count = u32::try_from(layout_extents.len())
            .map_err(|_| FfiError::invalid_arg("sidecar layout extents count exceeds u32"))?;
        body.extend_from_slice(&layout_ext_count.to_le_bytes());
        for (kind, name, extents) in layout_extents {
            body.push(kind);
            write_str(&mut body, name, "layout extents name")?;
            write_aabb3(&mut body, &extents);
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
        if version != 1 && version != SIDECAR_VERSION {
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
        let mut decoded_ext =
            decode_extensions_chunk(ext_bytes, &limits, &mut budget).map_err(FfiError::from)?;

        let blob_count = cur.read_u32()? as usize;
        let mut decoded_blobs = alloc_sidecar_vec(&cur, blob_count, 12)?;
        for _ in 0..blob_count {
            let blob_id = cur.read_u64()?;
            let blen = cur.read_u32()? as usize;
            let bbytes = cur.read_slice(blen)?;
            decoded_blobs.push((blob_id, bbytes.to_vec()));
        }

        let prop_count = cur.read_u32()? as usize;
        let mut decoded_props = alloc_sidecar_vec(&cur, prop_count, 8)?;
        for _ in 0..prop_count {
            let kstr = cur.read_str("sidecar key")?;
            let vstr = cur.read_str("sidecar value")?;
            decoded_props.push((kstr, vstr));
        }

        // Optional v2 metadata: table name maps and block/layout bounds.
        let mut old_layers: Vec<(u32, String)> = Vec::new();
        let mut old_linetypes: Vec<(u32, String)> = Vec::new();
        let mut old_text_styles: Vec<(u32, String)> = Vec::new();
        let mut old_blocks: Vec<(u32, String)> = Vec::new();
        let mut old_spaces: Vec<(u32, u8, String)> = Vec::new();
        let mut old_block_aabbs: Vec<(String, Aabb3)> = Vec::new();
        let mut old_layout_extents: Vec<(u8, String, Aabb3)> = Vec::new();

        if version >= 2 {
            old_layers = read_id_name_map(&mut cur, "layer name")?;
            old_linetypes = read_id_name_map(&mut cur, "linetype name")?;
            old_text_styles = read_id_name_map(&mut cur, "text style name")?;
            old_blocks = read_id_name_map(&mut cur, "block name")?;

            let space_count = cur.read_u32()? as usize;
            old_spaces = alloc_sidecar_vec(&cur, space_count, 9)?;
            for _ in 0..space_count {
                let sid = cur.read_u32()?;
                let kind = cur.read_u8()?;
                let name = cur.read_str("space name")?;
                old_spaces.push((sid, kind, name));
            }

            let blk_aabb_count = cur.read_u32()? as usize;
            old_block_aabbs = alloc_sidecar_vec(&cur, blk_aabb_count, 52)?;
            for _ in 0..blk_aabb_count {
                let name = cur.read_str("block aabb name")?;
                let aabb = cur.read_aabb3()?;
                old_block_aabbs.push((name, aabb));
            }

            let layout_ext_count = cur.read_u32()? as usize;
            old_layout_extents = alloc_sidecar_vec(&cur, layout_ext_count, 53)?;
            for _ in 0..layout_ext_count {
                let kind = cur.read_u8()?;
                let name = cur.read_str("layout extents name")?;
                let extents = cur.read_aabb3()?;
                old_layout_extents.push((kind, name, extents));
            }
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

        if version >= 2 {
            // 1. Restore canonical linetype casing when `doc` has a case-insensitive match
            //    (e.g., "Continuous" -> "CONTINUOUS").
            let mut lt_renames: Vec<(usize, String)> = Vec::new();
            for (idx, lt) in inner.tables.linetypes.iter().enumerate() {
                if let Some(cur_name) = inner.strings.get(lt.name) {
                    let exact = old_linetypes.iter().any(|(_, n)| n == cur_name);
                    if !exact {
                        if let Some((_, canonical)) = old_linetypes
                            .iter()
                            .find(|(_, n)| n.eq_ignore_ascii_case(cur_name))
                        {
                            lt_renames.push((idx, canonical.clone()));
                        }
                    }
                }
            }
            for (idx, canonical) in lt_renames {
                let new_sid = inner.strings.intern(&canonical).map_err(FfiError::from)?;
                inner.tables.linetypes[idx].name = new_sid;
            }

            // 2. Build old-ID -> new-ID remapping tables by canonical name (with ASCII
            //    case-insensitive fallback for built-ins like "Continuous"/"Standard"/"Model").
            let mut layer_remap: BTreeMap<u32, LayerId> = BTreeMap::new();
            for (old_id, name) in &old_layers {
                let found = inner
                    .tables
                    .layers
                    .iter()
                    .find(|l| inner.strings.get(l.name) == Some(name.as_str()))
                    .or_else(|| {
                        inner.tables.layers.iter().find(|l| {
                            inner
                                .strings
                                .get(l.name)
                                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                        })
                    });
                if let Some(l) = found {
                    layer_remap.insert(*old_id, l.id);
                }
            }

            let mut linetype_remap: BTreeMap<u32, LinetypeId> = BTreeMap::new();
            for (old_id, name) in &old_linetypes {
                let found = inner
                    .tables
                    .linetypes
                    .iter()
                    .find(|lt| inner.strings.get(lt.name) == Some(name.as_str()))
                    .or_else(|| {
                        inner.tables.linetypes.iter().find(|lt| {
                            inner
                                .strings
                                .get(lt.name)
                                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                        })
                    });
                if let Some(lt) = found {
                    linetype_remap.insert(*old_id, lt.id);
                }
            }

            let mut text_style_remap: BTreeMap<u32, TextStyleId> = BTreeMap::new();
            for (old_id, name) in &old_text_styles {
                let found = inner
                    .tables
                    .text_styles
                    .iter()
                    .find(|ts| inner.strings.get(ts.name) == Some(name.as_str()))
                    .or_else(|| {
                        inner.tables.text_styles.iter().find(|ts| {
                            inner
                                .strings
                                .get(ts.name)
                                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                        })
                    });
                if let Some(ts) = found {
                    text_style_remap.insert(*old_id, ts.id);
                }
            }

            let mut block_remap: BTreeMap<u32, BlockId> = BTreeMap::new();
            for (old_id, name) in &old_blocks {
                let found = inner
                    .tables
                    .blocks
                    .iter()
                    .find(|b| inner.strings.get(b.name) == Some(name.as_str()))
                    .or_else(|| {
                        inner.tables.blocks.iter().find(|b| {
                            inner
                                .strings
                                .get(b.name)
                                .is_some_and(|n| n.eq_ignore_ascii_case(name))
                        })
                    });
                if let Some(b) = found {
                    block_remap.insert(*old_id, b.id);
                }
            }

            let mut space_remap: BTreeMap<u32, SpaceId> = BTreeMap::new();
            for (old_sid, kind, name) in &old_spaces {
                let matched_sid = match *kind {
                    SIDECAR_SPACE_MODEL => inner
                        .tables
                        .layouts
                        .iter()
                        .find(|l| {
                            l.kind == LayoutKind::ModelSpace
                                && inner.strings.get(l.name) == Some(name.as_str())
                        })
                        .or_else(|| {
                            inner.tables.layouts.iter().find(|l| {
                                l.kind == LayoutKind::ModelSpace
                                    && inner
                                        .strings
                                        .get(l.name)
                                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                            })
                        })
                        .or_else(|| {
                            inner
                                .tables
                                .layouts
                                .iter()
                                .find(|l| l.kind == LayoutKind::ModelSpace)
                        })
                        .map(|l| l.space_id),
                    SIDECAR_SPACE_PAPER => inner
                        .tables
                        .layouts
                        .iter()
                        .find(|l| {
                            l.kind == LayoutKind::PaperSpace
                                && inner.strings.get(l.name) == Some(name.as_str())
                        })
                        .or_else(|| {
                            inner.tables.layouts.iter().find(|l| {
                                l.kind == LayoutKind::PaperSpace
                                    && inner
                                        .strings
                                        .get(l.name)
                                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                            })
                        })
                        .map(|l| l.space_id),
                    SIDECAR_SPACE_BLOCK => inner
                        .tables
                        .blocks
                        .iter()
                        .find(|b| inner.strings.get(b.name) == Some(name.as_str()))
                        .or_else(|| {
                            inner.tables.blocks.iter().find(|b| {
                                inner
                                    .strings
                                    .get(b.name)
                                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
                            })
                        })
                        .map(|b| b.space_id),
                    _ => None,
                };
                if let Some(new_sid) = matched_sid {
                    space_remap.insert(*old_sid, new_sid);
                }
            }

            // 3. Remap custom entities and extension record typed refs to new numeric IDs.
            for env in &mut decoded_ext.custom_entities {
                if let Some(&new_lid) = layer_remap.get(&env.layer_id.0) {
                    env.layer_id = new_lid;
                }
                if let Some(&new_sid) = space_remap.get(&env.space_id.0) {
                    env.space_id = new_sid;
                }
                remap_typed_refs(
                    &mut env.refs,
                    &layer_remap,
                    &linetype_remap,
                    &text_style_remap,
                    &block_remap,
                );
            }
            for rec in &mut decoded_ext.records {
                remap_typed_refs(
                    &mut rec.refs,
                    &layer_remap,
                    &linetype_remap,
                    &text_style_remap,
                    &block_remap,
                );
            }

            // 4. Restore BlockDefinition::local_aabb and Layout::extents when zeroed in `doc`.
            for blk in &mut inner.tables.blocks {
                if is_zero_aabb(&blk.local_aabb) {
                    if let Some(bname) = inner.strings.get(blk.name) {
                        if let Some((_, saved)) = old_block_aabbs
                            .iter()
                            .find(|(n, _)| n == bname)
                            .or_else(|| {
                                old_block_aabbs
                                    .iter()
                                    .find(|(n, _)| n.eq_ignore_ascii_case(bname))
                            })
                        {
                            blk.local_aabb = *saved;
                        }
                    }
                }
            }
            for layout in &mut inner.tables.layouts {
                if is_zero_aabb(&layout.extents) {
                    let kind = match layout.kind {
                        LayoutKind::ModelSpace => SIDECAR_SPACE_MODEL,
                        LayoutKind::PaperSpace => SIDECAR_SPACE_PAPER,
                    };
                    if let Some(lname) = inner.strings.get(layout.name) {
                        if let Some((_, _, saved)) = old_layout_extents
                            .iter()
                            .find(|(k, n, _)| *k == kind && n == lname)
                            .or_else(|| {
                                old_layout_extents
                                    .iter()
                                    .find(|(k, n, _)| *k == kind && n.eq_ignore_ascii_case(lname))
                            })
                        {
                            layout.extents = *saved;
                        }
                    }
                }
            }
        }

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handles::{cadf_byte_buffer_data, cadf_byte_buffer_free, cadf_byte_buffer_len};
    use cadf::{
        diff_containers_semantic, verify_container, BlockDefinition, CodecId, Color, CommonProps,
        CustomEntityEnvelope, Document, Entity, EntityGeometry, EntityId, Layer, LayerFlags,
        Layout, Linetype, OnDeletePolicy, OnTargetModifyPolicy, RefStrength, SemanticDiffOptions,
        SliceSource, SnapshotWriteOptions, TextStyle, TransformPolicy, Units, IDENTITY_TRANSFORM,
    };

    #[test]
    fn sidecar_v2_remaps_permuted_ids_and_restores_metadata() {
        // Source document with original IDs:
        // Linetype CONTINUOUS=0, Layer "0"=0, Layer "WALLS"=1, TextStyle "Standard"=0,
        // Block "BOLT"=1 (space_id=2), ModelSpace space_id=0, PaperSpace "Sheet-1" space_id=1.
        let mut src = Document::new();
        src.metadata.units = Units::Millimeters;
        let lt_cont = src.strings.intern("CONTINUOUS").unwrap();
        let lt_desc = src.strings.intern("Solid").unwrap();
        let l0 = src.strings.intern("0").unwrap();
        let lwalls = src.strings.intern("WALLS").unwrap();
        let ts_std = src.strings.intern("Standard").unwrap();
        let ts_font = src.strings.intern("txt.shx").unwrap();
        let model_name = src.strings.intern("Model").unwrap();
        let paper_name = src.strings.intern("Sheet-1").unwrap();
        let blk_name = src.strings.intern("BOLT").unwrap();

        src.tables.linetypes.push(Linetype {
            id: LinetypeId(0),
            name: lt_cont,
            description: lt_desc,
            dashes: Vec::new(),
        });
        src.tables.layers.push(Layer {
            id: LayerId(0),
            name: l0,
            color: Color::Index(7),
            linetype_id: LinetypeId(0),
            lineweight: 25,
            flags: LayerFlags::PLOTTABLE,
        });
        src.tables.layers.push(Layer {
            id: LayerId(1),
            name: lwalls,
            color: Color::Index(1),
            linetype_id: LinetypeId(0),
            lineweight: 35,
            flags: LayerFlags::PLOTTABLE,
        });
        src.tables.text_styles.push(TextStyle {
            id: TextStyleId(0),
            name: ts_std,
            font: ts_font,
            fixed_height: 0.0,
            width_factor: 1.0,
            oblique_angle: 0.0,
        });
        let model_ext = Aabb3::new([0.0, 0.0, 0.0], [100.0, 50.0, 0.0]).unwrap();
        let paper_ext = Aabb3::new([0.0, 0.0, 0.0], [297.0, 210.0, 0.0]).unwrap();
        let blk_aabb = Aabb3::new([-5.0, -5.0, 0.0], [5.0, 5.0, 0.0]).unwrap();
        src.tables.layouts.push(Layout {
            space_id: SpaceId(0),
            name: model_name,
            kind: LayoutKind::ModelSpace,
            extents: model_ext,
            active: true,
        });
        src.tables.layouts.push(Layout {
            space_id: SpaceId(1),
            name: paper_name,
            kind: LayoutKind::PaperSpace,
            extents: paper_ext,
            active: false,
        });
        src.tables.blocks.push(BlockDefinition {
            id: BlockId(1),
            name: blk_name,
            base_point: [0.0, 0.0, 0.0],
            local_aabb: blk_aabb,
            space_id: SpaceId(2),
        });

        let line_id = EntityId::new(100).unwrap();
        src.spaces.entry(SpaceId(0)).or_default().push(Entity {
            common: CommonProps::new(line_id, 0, LayerId(1)),
            geometry: EntityGeometry::Line {
                start: [0.0, 0.0, 0.0],
                end: [100.0, 50.0, 0.0],
            },
        });
        src.spaces.entry(SpaceId(2)).or_default().push(Entity {
            common: CommonProps::new(EntityId::new(101).unwrap(), 0, LayerId(0)),
            geometry: EntityGeometry::Circle {
                center: [0.0, 0.0, 0.0],
                radius: 5.0,
                extrusion: None,
            },
        });

        src.extensions.extensions_used.push(ExtensionDecl {
            id: 1,
            name: "test.ext".to_string(),
            version_major: 1,
            version_minor: 0,
        });
        src.extensions.custom_entities.push(CustomEntityEnvelope {
            entity_id: EntityId::new(500).unwrap(),
            extension_id: 1,
            space_id: SpaceId(1),
            layer_id: LayerId(1),
            draw_order: 10,
            aabb: Aabb3::new([1.0, 2.0, 0.0], [3.0, 4.0, 0.0]).unwrap(),
            envelope_transform: IDENTITY_TRANSFORM,
            transform_policy: TransformPolicy::Rigid2D,
            proxy_geometry_ref: None,
            flags: 0,
            refs: vec![
                TypedRef {
                    kind: RefKind::Layer,
                    strength: RefStrength::Hard,
                    target_id: 1,
                },
                TypedRef {
                    kind: RefKind::BlockDef,
                    strength: RefStrength::Hard,
                    target_id: 1,
                },
            ],
            payload_bytes: vec![0xDE, 0xAD, 0xBE, 0xEF],
        });
        src.extensions.records.push(ExtensionRecord {
            record_id: 42,
            extension_id: 1,
            binding: BindingKind::EntityAttached {
                target_id: line_id,
                on_delete: OnDeletePolicy::CascadeDelete,
                target_fingerprint: 0,
                on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
            },
            flags: 0,
            refs: vec![
                TypedRef {
                    kind: RefKind::Layer,
                    strength: RefStrength::Soft,
                    target_id: 1,
                },
                TypedRef {
                    kind: RefKind::Linetype,
                    strength: RefStrength::Soft,
                    target_id: 0,
                },
                TypedRef {
                    kind: RefKind::TextStyle,
                    strength: RefStrength::Soft,
                    target_id: 0,
                },
            ],
            payload_bytes: vec![0x01, 0x02, 0x03],
        });

        // Export sidecar v2 bytes via FFI.
        let src_handle = Box::into_raw(Box::new(CadfDoc::new(src.clone())));
        let mut buf_ptr: *mut CadfByteBuffer = std::ptr::null_mut();
        let st = unsafe { cadf_doc_export_sidecar_bytes(src_handle, &mut buf_ptr) };
        assert_eq!(st, CadfStatus::CadfOk);
        let sidecar_slice = unsafe {
            std::slice::from_raw_parts(
                cadf_byte_buffer_data(buf_ptr),
                cadf_byte_buffer_len(buf_ptr),
            )
        }
        .to_vec();
        unsafe {
            cadf_byte_buffer_free(buf_ptr);
            drop(Box::from_raw(src_handle));
        }

        // Destination document simulating host re-export with:
        // - Permuted numeric IDs: Linetype=10 ("Continuous"), Layer "0"=20, Layer "WALLS"=25,
        //   TextStyle "Standard"=30, ModelSpace=40, PaperSpace "Sheet-1"=41, Block "BOLT"=50 (space=42).
        // - Zeroed block local_aabb and layout extents.
        let mut dst = Document::new();
        dst.metadata.units = Units::Millimeters;
        let d_lt = dst.strings.intern("Continuous").unwrap();
        let d_lt_desc = dst.strings.intern("Solid").unwrap();
        let d_l0 = dst.strings.intern("0").unwrap();
        let d_lwalls = dst.strings.intern("WALLS").unwrap();
        let d_ts = dst.strings.intern("Standard").unwrap();
        let d_font = dst.strings.intern("txt.shx").unwrap();
        let d_model = dst.strings.intern("Model").unwrap();
        let d_paper = dst.strings.intern("Sheet-1").unwrap();
        let d_blk = dst.strings.intern("BOLT").unwrap();

        dst.tables.linetypes.push(Linetype {
            id: LinetypeId(10),
            name: d_lt,
            description: d_lt_desc,
            dashes: Vec::new(),
        });
        dst.tables.layers.push(Layer {
            id: LayerId(20),
            name: d_l0,
            color: Color::Index(7),
            linetype_id: LinetypeId(10),
            lineweight: 25,
            flags: LayerFlags::PLOTTABLE,
        });
        dst.tables.layers.push(Layer {
            id: LayerId(25),
            name: d_lwalls,
            color: Color::Index(1),
            linetype_id: LinetypeId(10),
            lineweight: 35,
            flags: LayerFlags::PLOTTABLE,
        });
        dst.tables.text_styles.push(TextStyle {
            id: TextStyleId(30),
            name: d_ts,
            font: d_font,
            fixed_height: 0.0,
            width_factor: 1.0,
            oblique_angle: 0.0,
        });
        let zero_aabb = Aabb3::new([0.0, 0.0, 0.0], [0.0, 0.0, 0.0]).unwrap();
        dst.tables.layouts.push(Layout {
            space_id: SpaceId(40),
            name: d_model,
            kind: LayoutKind::ModelSpace,
            extents: zero_aabb,
            active: true,
        });
        dst.tables.layouts.push(Layout {
            space_id: SpaceId(41),
            name: d_paper,
            kind: LayoutKind::PaperSpace,
            extents: zero_aabb,
            active: false,
        });
        dst.tables.blocks.push(BlockDefinition {
            id: BlockId(50),
            name: d_blk,
            base_point: [0.0, 0.0, 0.0],
            local_aabb: zero_aabb,
            space_id: SpaceId(42),
        });
        dst.spaces.entry(SpaceId(40)).or_default().push(Entity {
            common: CommonProps::new(line_id, 0, LayerId(25)),
            geometry: EntityGeometry::Line {
                start: [0.0, 0.0, 0.0],
                end: [100.0, 50.0, 0.0],
            },
        });
        dst.spaces.entry(SpaceId(42)).or_default().push(Entity {
            common: CommonProps::new(EntityId::new(101).unwrap(), 0, LayerId(20)),
            geometry: EntityGeometry::Circle {
                center: [0.0, 0.0, 0.0],
                radius: 5.0,
                extrusion: None,
            },
        });

        let dst_handle = Box::into_raw(Box::new(CadfDoc::new(dst)));
        let st = unsafe {
            cadf_doc_import_sidecar_bytes(dst_handle, sidecar_slice.as_ptr(), sidecar_slice.len())
        };
        assert_eq!(st, CadfStatus::CadfOk);
        let dst_final = unsafe { Box::from_raw(dst_handle) }.doc;

        // Verify remapped IDs on CustomEntityEnvelope and ExtensionRecord.
        assert_eq!(
            dst_final.extensions.custom_entities[0].layer_id,
            LayerId(25)
        );
        assert_eq!(
            dst_final.extensions.custom_entities[0].space_id,
            SpaceId(41)
        );
        assert_eq!(
            dst_final.extensions.custom_entities[0].refs[0].target_id,
            25
        );
        assert_eq!(
            dst_final.extensions.custom_entities[0].refs[1].target_id,
            50
        );
        assert_eq!(dst_final.extensions.records[0].refs[0].target_id, 25);
        assert_eq!(dst_final.extensions.records[0].refs[1].target_id, 10);
        assert_eq!(dst_final.extensions.records[0].refs[2].target_id, 30);

        // Verify container validity and 0 semantic diffs.
        let (src_bytes, _) = src
            .encode_to_vec(CodecId::Raw, &SnapshotWriteOptions::default())
            .unwrap();
        let (dst_bytes, _) = dst_final
            .encode_to_vec(CodecId::Raw, &SnapshotWriteOptions::default())
            .unwrap();
        let vrep = verify_container(&SliceSource::new(&dst_bytes), Limits::default());
        assert!(vrep.ok, "verify_container failed: {:?}", vrep.issues);

        let drep = diff_containers_semantic(
            &src_bytes,
            &dst_bytes,
            &Limits::default(),
            &SemanticDiffOptions::default(),
        )
        .unwrap();
        assert!(
            drep.is_empty(),
            "expected 0 semantic diffs, got {:?}",
            drep.entries
        );
    }

    fn build_signed_sidecar(version: u16, body: &[u8]) -> Vec<u8> {
        let checksum = xxh3_64(body);
        let mut out = Vec::with_capacity(16 + body.len());
        out.extend_from_slice(&SIDECAR_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn sidecar_rejects_inflated_wire_counts_without_oom() {
        let empty_ext = encode_extensions_chunk(&cadf::ExtensionStore::default()).unwrap();
        let ext_len = u32::try_from(empty_ext.len()).unwrap();

        // Case 1: blob_count = u32::MAX
        let mut body_blobs = Vec::new();
        body_blobs.extend_from_slice(&ext_len.to_le_bytes());
        body_blobs.extend_from_slice(&empty_ext);
        body_blobs.extend_from_slice(&u32::MAX.to_le_bytes());
        let blob_bytes = build_signed_sidecar(SIDECAR_VERSION, &body_blobs);

        // Case 2: prop_count = u32::MAX
        let mut body_props = Vec::new();
        body_props.extend_from_slice(&ext_len.to_le_bytes());
        body_props.extend_from_slice(&empty_ext);
        body_props.extend_from_slice(&0u32.to_le_bytes()); // blob_count = 0
        body_props.extend_from_slice(&u32::MAX.to_le_bytes()); // prop_count = u32::MAX
        let prop_bytes = build_signed_sidecar(SIDECAR_VERSION, &body_props);

        // Case 3: v2 layer id-name map count = u32::MAX
        let mut body_layers = Vec::new();
        body_layers.extend_from_slice(&ext_len.to_le_bytes());
        body_layers.extend_from_slice(&empty_ext);
        body_layers.extend_from_slice(&0u32.to_le_bytes()); // blob_count
        body_layers.extend_from_slice(&0u32.to_le_bytes()); // prop_count
        body_layers.extend_from_slice(&u32::MAX.to_le_bytes()); // layer map count
        let layer_bytes = build_signed_sidecar(SIDECAR_VERSION, &body_layers);

        // Case 4: v2 space_count = u32::MAX
        let mut body_spaces = Vec::new();
        body_spaces.extend_from_slice(&ext_len.to_le_bytes());
        body_spaces.extend_from_slice(&empty_ext);
        for _ in 0..6 {
            body_spaces.extend_from_slice(&0u32.to_le_bytes());
        }
        body_spaces.extend_from_slice(&u32::MAX.to_le_bytes()); // space_count
        let space_bytes = build_signed_sidecar(SIDECAR_VERSION, &body_spaces);

        for payload in [&blob_bytes, &prop_bytes, &layer_bytes, &space_bytes] {
            let handle = Box::into_raw(Box::new(CadfDoc::new(Document::new())));
            let st =
                unsafe { cadf_doc_import_sidecar_bytes(handle, payload.as_ptr(), payload.len()) };
            assert_eq!(st, CadfStatus::CadfErrFormat);
            unsafe {
                drop(Box::from_raw(handle));
            }
        }
    }
}
