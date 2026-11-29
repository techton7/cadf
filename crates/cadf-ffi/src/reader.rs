//! Cursor-based per-space SoA reader yielding `CadfReadBatchView` in strict `(draw_order, entity_id)` order.

use std::ffi::c_void;

use cadf::{EntityGeometry, SpaceId, StringPool};

use crate::error::{CadfStatus, FfiError};
use crate::handles::{CadfDoc, CadfSpaceReader};
use crate::types::{
    CadfArcBatch, CadfBlockInsertBatch, CadfBulgeEntry, CadfCircleBatch, CadfCommonProps,
    CadfEllipseBatch, CadfHatchBatch, CadfLineBatch, CadfLwPolylineBatch, CadfMTextBatch,
    CadfPointBatch, CadfPolyline3dBatch, CadfReadBatchView, CadfSplineBatch, CadfStrView,
    CadfTextBatch, CadfWidthEntry, CADF_ENTITY_KIND_ARC, CADF_ENTITY_KIND_BLOCK_INSERT,
    CADF_ENTITY_KIND_CIRCLE, CADF_ENTITY_KIND_ELLIPSE, CADF_ENTITY_KIND_HATCH,
    CADF_ENTITY_KIND_LINE, CADF_ENTITY_KIND_LWPOLYLINE, CADF_ENTITY_KIND_MTEXT,
    CADF_ENTITY_KIND_POINT, CADF_ENTITY_KIND_POLYLINE3D, CADF_ENTITY_KIND_SPLINE,
    CADF_ENTITY_KIND_TEXT,
};

/// Owns all heap vectors backing a `CadfReadBatchView`.
struct BatchBacking {
    order_kinds: Vec<u8>,
    order_indices: Vec<u32>,
    strings: StringPool,

    // Point
    pt_common: Vec<CadfCommonProps>,
    pt_pos: Vec<[f64; 3]>,

    // Line
    ln_common: Vec<CadfCommonProps>,
    ln_start: Vec<[f64; 3]>,
    ln_end: Vec<[f64; 3]>,

    // Circle
    ci_common: Vec<CadfCommonProps>,
    ci_center: Vec<[f64; 3]>,
    ci_radius: Vec<f64>,
    ci_has_ext: Vec<bool>,
    ci_ext: Vec<[f64; 3]>,

    // Arc
    ar_common: Vec<CadfCommonProps>,
    ar_center: Vec<[f64; 3]>,
    ar_radius: Vec<f64>,
    ar_start: Vec<f64>,
    ar_end: Vec<f64>,
    ar_has_ext: Vec<bool>,
    ar_ext: Vec<[f64; 3]>,

    // Ellipse
    el_common: Vec<CadfCommonProps>,
    el_center: Vec<[f64; 3]>,
    el_major: Vec<[f64; 3]>,
    el_ratio: Vec<f64>,
    el_start: Vec<f64>,
    el_end: Vec<f64>,
    el_has_ext: Vec<bool>,
    el_ext: Vec<[f64; 3]>,

    // Polyline3d
    pl_common: Vec<CadfCommonProps>,
    pl_closed: Vec<bool>,
    pl_voffs: Vec<u32>,
    pl_verts: Vec<[f64; 3]>,

    // LwPolyline
    lw_common: Vec<CadfCommonProps>,
    lw_closed: Vec<bool>,
    lw_elev: Vec<f64>,
    lw_has_ext: Vec<bool>,
    lw_ext: Vec<[f64; 3]>,
    lw_voffs: Vec<u32>,
    lw_verts: Vec<[f64; 2]>,
    lw_boffs: Vec<u32>,
    lw_bulges: Vec<CadfBulgeEntry>,
    lw_woffs: Vec<u32>,
    lw_widths: Vec<CadfWidthEntry>,

    // Spline
    sp_common: Vec<CadfCommonProps>,
    sp_degree: Vec<u16>,
    sp_closed: Vec<bool>,
    sp_koffs: Vec<u32>,
    sp_knots: Vec<f64>,
    sp_cpoffs: Vec<u32>,
    sp_cps: Vec<[f64; 3]>,
    sp_woffs: Vec<u32>,
    sp_weights: Vec<f64>,

    // Hatch
    ha_common: Vec<CadfCommonProps>,
    ha_pattern_views: Vec<CadfStrView>,
    ha_solid: Vec<bool>,
    ha_angle: Vec<f64>,
    ha_scale: Vec<f64>,
    ha_elev: Vec<f64>,
    ha_has_ext: Vec<bool>,
    ha_ext: Vec<[f64; 3]>,
    ha_loop_offs: Vec<u32>,
    ha_lv_offs: Vec<u32>,
    ha_lverts: Vec<[f64; 2]>,
    ha_lb_offs: Vec<u32>,
    ha_lbulges: Vec<CadfBulgeEntry>,

    // Text
    tx_common: Vec<CadfCommonProps>,
    tx_pos: Vec<[f64; 3]>,
    tx_has_align: Vec<bool>,
    tx_align: Vec<[f64; 3]>,
    tx_height: Vec<f64>,
    tx_rot: Vec<f64>,
    tx_views: Vec<CadfStrView>,
    tx_style: Vec<u32>,
    tx_halign: Vec<u8>,
    tx_valign: Vec<u8>,
    tx_has_ext: Vec<bool>,
    tx_ext: Vec<[f64; 3]>,

    // MText
    mt_common: Vec<CadfCommonProps>,
    mt_pos: Vec<[f64; 3]>,
    mt_width: Vec<f64>,
    mt_height: Vec<f64>,
    mt_rot: Vec<f64>,
    mt_views: Vec<CadfStrView>,
    mt_style: Vec<u32>,
    mt_attach: Vec<u8>,
    mt_has_ext: Vec<bool>,
    mt_ext: Vec<[f64; 3]>,

    // BlockInsert
    bi_common: Vec<CadfCommonProps>,
    bi_block_id: Vec<u32>,
    bi_pos: Vec<[f64; 3]>,
    bi_scale: Vec<[f64; 3]>,
    bi_rot: Vec<f64>,
    bi_rows: Vec<u16>,
    bi_cols: Vec<u16>,
    bi_row_sp: Vec<f64>,
    bi_col_sp: Vec<f64>,
    bi_has_ext: Vec<bool>,
    bi_ext: Vec<[f64; 3]>,
}

fn ptr_or_null<T>(v: &[T]) -> *const T {
    if v.is_empty() {
        std::ptr::null()
    } else {
        v.as_ptr()
    }
}

/// Begins a cursor-based read over `space_id` yielding entities sorted strictly by
/// `(draw_order, entity_id)` in batches of at most `max_batch_entities`.
///
/// Passing `max_batch_entities == 0` uses a default batch size of `4096`.
/// The caller owns `*out_reader` and must free it with `cadf_space_reader_free`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_read_space_begin(
    doc: *const CadfDoc,
    space_id: u32,
    max_batch_entities: usize,
    out_reader: *mut *mut CadfSpaceReader,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if out_reader.is_null() {
            return Err(FfiError::null_ptr("out_reader"));
        }
        // SAFETY: `doc` is non-null.
        let inner = unsafe { &(*doc).doc };
        let sid = SpaceId(space_id);
        let mut entities = inner.spaces.get(&sid).cloned().unwrap_or_default();
        entities.sort_unstable_by_key(|e| (e.common.draw_order, e.common.entity_id));
        let batch_size = if max_batch_entities == 0 {
            4096
        } else {
            max_batch_entities
        };
        let reader = Box::new(CadfSpaceReader {
            space_id: sid,
            entities,
            strings: inner.strings.clone(),
            cursor: 0,
            max_batch_entities: batch_size,
        });
        // SAFETY: `out_reader` is non-null.
        unsafe {
            *out_reader = Box::into_raw(reader);
        }
        Ok(())
    })
}

/// Returns the `SpaceId` associated with `reader` (or `0` if `NULL`).
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_space_reader_space_id(reader: *const CadfSpaceReader) -> u32 {
    crate::ffi_guard_value!(0, {
        if reader.is_null() {
            return 0;
        }
        // SAFETY: `reader` is non-null.
        unsafe { (*reader).space_id.0 }
    })
}

/// Advances `reader` and yields the next `CadfReadBatchView` via `*out_batch`.
///
/// When no entities remain, sets `*out_batch = NULL` and returns `CADF_OK`.
/// Non-NULL batches MUST be freed with `cadf_read_batch_free`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_space_reader_next_batch(
    reader: *mut CadfSpaceReader,
    out_batch: *mut *mut CadfReadBatchView,
) -> CadfStatus {
    crate::ffi_guard!({
        if reader.is_null() {
            return Err(FfiError::null_ptr("reader"));
        }
        if out_batch.is_null() {
            return Err(FfiError::null_ptr("out_batch"));
        }
        // SAFETY: `reader` is non-null.
        let r = unsafe { &mut *reader };
        if r.cursor >= r.entities.len() {
            // SAFETY: `out_batch` is non-null.
            unsafe {
                *out_batch = std::ptr::null_mut();
            }
            return Ok(());
        }

        let end = (r.cursor + r.max_batch_entities).min(r.entities.len());
        let slice = &r.entities[r.cursor..end];
        r.cursor = end;

        let mut backing = Box::new(BatchBacking {
            order_kinds: Vec::with_capacity(slice.len()),
            order_indices: Vec::with_capacity(slice.len()),
            strings: r.strings.clone(),
            pt_common: Vec::new(),
            pt_pos: Vec::new(),
            ln_common: Vec::new(),
            ln_start: Vec::new(),
            ln_end: Vec::new(),
            ci_common: Vec::new(),
            ci_center: Vec::new(),
            ci_radius: Vec::new(),
            ci_has_ext: Vec::new(),
            ci_ext: Vec::new(),
            ar_common: Vec::new(),
            ar_center: Vec::new(),
            ar_radius: Vec::new(),
            ar_start: Vec::new(),
            ar_end: Vec::new(),
            ar_has_ext: Vec::new(),
            ar_ext: Vec::new(),
            el_common: Vec::new(),
            el_center: Vec::new(),
            el_major: Vec::new(),
            el_ratio: Vec::new(),
            el_start: Vec::new(),
            el_end: Vec::new(),
            el_has_ext: Vec::new(),
            el_ext: Vec::new(),
            pl_common: Vec::new(),
            pl_closed: Vec::new(),
            pl_voffs: vec![0],
            pl_verts: Vec::new(),
            lw_common: Vec::new(),
            lw_closed: Vec::new(),
            lw_elev: Vec::new(),
            lw_has_ext: Vec::new(),
            lw_ext: Vec::new(),
            lw_voffs: vec![0],
            lw_verts: Vec::new(),
            lw_boffs: vec![0],
            lw_bulges: Vec::new(),
            lw_woffs: vec![0],
            lw_widths: Vec::new(),
            sp_common: Vec::new(),
            sp_degree: Vec::new(),
            sp_closed: Vec::new(),
            sp_koffs: vec![0],
            sp_knots: Vec::new(),
            sp_cpoffs: vec![0],
            sp_cps: Vec::new(),
            sp_woffs: vec![0],
            sp_weights: Vec::new(),
            ha_common: Vec::new(),
            ha_pattern_views: Vec::new(),
            ha_solid: Vec::new(),
            ha_angle: Vec::new(),
            ha_scale: Vec::new(),
            ha_elev: Vec::new(),
            ha_has_ext: Vec::new(),
            ha_ext: Vec::new(),
            ha_loop_offs: vec![0],
            ha_lv_offs: vec![0],
            ha_lverts: Vec::new(),
            ha_lb_offs: vec![0],
            ha_lbulges: Vec::new(),
            tx_common: Vec::new(),
            tx_pos: Vec::new(),
            tx_has_align: Vec::new(),
            tx_align: Vec::new(),
            tx_height: Vec::new(),
            tx_rot: Vec::new(),
            tx_views: Vec::new(),
            tx_style: Vec::new(),
            tx_halign: Vec::new(),
            tx_valign: Vec::new(),
            tx_has_ext: Vec::new(),
            tx_ext: Vec::new(),
            mt_common: Vec::new(),
            mt_pos: Vec::new(),
            mt_width: Vec::new(),
            mt_height: Vec::new(),
            mt_rot: Vec::new(),
            mt_views: Vec::new(),
            mt_style: Vec::new(),
            mt_attach: Vec::new(),
            mt_has_ext: Vec::new(),
            mt_ext: Vec::new(),
            bi_common: Vec::new(),
            bi_block_id: Vec::new(),
            bi_pos: Vec::new(),
            bi_scale: Vec::new(),
            bi_rot: Vec::new(),
            bi_rows: Vec::new(),
            bi_cols: Vec::new(),
            bi_row_sp: Vec::new(),
            bi_col_sp: Vec::new(),
            bi_has_ext: Vec::new(),
            bi_ext: Vec::new(),
        });

        let mut ha_pat_ids = Vec::new();
        let mut tx_str_ids = Vec::new();
        let mut mt_str_ids = Vec::new();

        for ent in slice {
            let common = CadfCommonProps::from_cadf(&ent.common);
            match &ent.geometry {
                EntityGeometry::Point(p) => {
                    let idx = backing.pt_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_POINT);
                    backing.order_indices.push(idx);
                    backing.pt_common.push(common);
                    backing.pt_pos.push(*p);
                }
                EntityGeometry::Line { start, end } => {
                    let idx = backing.ln_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_LINE);
                    backing.order_indices.push(idx);
                    backing.ln_common.push(common);
                    backing.ln_start.push(*start);
                    backing.ln_end.push(*end);
                }
                EntityGeometry::Circle {
                    center,
                    radius,
                    extrusion,
                } => {
                    let idx = backing.ci_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_CIRCLE);
                    backing.order_indices.push(idx);
                    backing.ci_common.push(common);
                    backing.ci_center.push(*center);
                    backing.ci_radius.push(*radius);
                    backing.ci_has_ext.push(extrusion.is_some());
                    backing.ci_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                }
                EntityGeometry::Arc {
                    center,
                    radius,
                    start_angle,
                    end_angle,
                    extrusion,
                } => {
                    let idx = backing.ar_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_ARC);
                    backing.order_indices.push(idx);
                    backing.ar_common.push(common);
                    backing.ar_center.push(*center);
                    backing.ar_radius.push(*radius);
                    backing.ar_start.push(*start_angle);
                    backing.ar_end.push(*end_angle);
                    backing.ar_has_ext.push(extrusion.is_some());
                    backing.ar_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                }
                EntityGeometry::Ellipse {
                    center,
                    major_axis,
                    minor_ratio,
                    start_param,
                    end_param,
                    extrusion,
                } => {
                    let idx = backing.el_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_ELLIPSE);
                    backing.order_indices.push(idx);
                    backing.el_common.push(common);
                    backing.el_center.push(*center);
                    backing.el_major.push(*major_axis);
                    backing.el_ratio.push(*minor_ratio);
                    backing.el_start.push(*start_param);
                    backing.el_end.push(*end_param);
                    backing.el_has_ext.push(extrusion.is_some());
                    backing.el_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                }
                EntityGeometry::Polyline3d { vertices, closed } => {
                    let idx = backing.pl_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_POLYLINE3D);
                    backing.order_indices.push(idx);
                    backing.pl_common.push(common);
                    backing.pl_closed.push(*closed);
                    backing.pl_verts.extend_from_slice(vertices);
                    backing.pl_voffs.push(backing.pl_verts.len() as u32);
                }
                EntityGeometry::LwPolyline {
                    vertices,
                    bulges,
                    widths,
                    closed,
                    elevation,
                    extrusion,
                } => {
                    let idx = backing.lw_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_LWPOLYLINE);
                    backing.order_indices.push(idx);
                    backing.lw_common.push(common);
                    backing.lw_closed.push(*closed);
                    backing.lw_elev.push(*elevation);
                    backing.lw_has_ext.push(extrusion.is_some());
                    backing.lw_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                    backing.lw_verts.extend_from_slice(vertices);
                    backing.lw_voffs.push(backing.lw_verts.len() as u32);
                    for &(vi, b) in bulges {
                        backing.lw_bulges.push(CadfBulgeEntry {
                            vertex_index: vi,
                            bulge: b,
                        });
                    }
                    backing.lw_boffs.push(backing.lw_bulges.len() as u32);
                    for &(vi, sw, ew) in widths {
                        backing.lw_widths.push(CadfWidthEntry {
                            vertex_index: vi,
                            start_width: sw,
                            end_width: ew,
                        });
                    }
                    backing.lw_woffs.push(backing.lw_widths.len() as u32);
                }
                EntityGeometry::Spline {
                    degree,
                    knots,
                    control_points,
                    weights,
                    closed,
                } => {
                    let idx = backing.sp_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_SPLINE);
                    backing.order_indices.push(idx);
                    backing.sp_common.push(common);
                    backing.sp_degree.push(*degree);
                    backing.sp_closed.push(*closed);
                    backing.sp_knots.extend_from_slice(knots);
                    backing.sp_koffs.push(backing.sp_knots.len() as u32);
                    backing.sp_cps.extend_from_slice(control_points);
                    backing.sp_cpoffs.push(backing.sp_cps.len() as u32);
                    backing.sp_weights.extend_from_slice(weights);
                    backing.sp_woffs.push(backing.sp_weights.len() as u32);
                }
                EntityGeometry::Hatch {
                    loops,
                    pattern_name,
                    solid,
                    angle,
                    scale,
                    elevation,
                    extrusion,
                } => {
                    let idx = backing.ha_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_HATCH);
                    backing.order_indices.push(idx);
                    backing.ha_common.push(common);
                    ha_pat_ids.push(*pattern_name);
                    backing.ha_solid.push(*solid);
                    backing.ha_angle.push(*angle);
                    backing.ha_scale.push(*scale);
                    backing.ha_elev.push(*elevation);
                    backing.ha_has_ext.push(extrusion.is_some());
                    backing.ha_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                    for lp in loops {
                        backing.ha_lverts.extend_from_slice(&lp.vertices);
                        backing.ha_lv_offs.push(backing.ha_lverts.len() as u32);
                        for &(vi, b) in &lp.bulges {
                            backing.ha_lbulges.push(CadfBulgeEntry {
                                vertex_index: vi,
                                bulge: b,
                            });
                        }
                        backing.ha_lb_offs.push(backing.ha_lbulges.len() as u32);
                    }
                    backing
                        .ha_loop_offs
                        .push((backing.ha_lv_offs.len() - 1) as u32);
                }
                EntityGeometry::Text {
                    position,
                    align_point,
                    height,
                    rotation,
                    text,
                    style_id,
                    h_align,
                    v_align,
                    extrusion,
                } => {
                    let idx = backing.tx_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_TEXT);
                    backing.order_indices.push(idx);
                    backing.tx_common.push(common);
                    backing.tx_pos.push(*position);
                    backing.tx_has_align.push(align_point.is_some());
                    backing
                        .tx_align
                        .push(align_point.unwrap_or([0.0, 0.0, 0.0]));
                    backing.tx_height.push(*height);
                    backing.tx_rot.push(*rotation);
                    tx_str_ids.push(*text);
                    backing.tx_style.push(style_id.0);
                    backing.tx_halign.push(*h_align);
                    backing.tx_valign.push(*v_align);
                    backing.tx_has_ext.push(extrusion.is_some());
                    backing.tx_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                }
                EntityGeometry::MText {
                    position,
                    width,
                    height,
                    rotation,
                    text,
                    style_id,
                    attachment,
                    extrusion,
                } => {
                    let idx = backing.mt_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_MTEXT);
                    backing.order_indices.push(idx);
                    backing.mt_common.push(common);
                    backing.mt_pos.push(*position);
                    backing.mt_width.push(*width);
                    backing.mt_height.push(*height);
                    backing.mt_rot.push(*rotation);
                    mt_str_ids.push(*text);
                    backing.mt_style.push(style_id.0);
                    backing.mt_attach.push(*attachment);
                    backing.mt_has_ext.push(extrusion.is_some());
                    backing.mt_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                }
                EntityGeometry::BlockInsert {
                    block_id,
                    position,
                    scale,
                    rotation,
                    rows,
                    cols,
                    row_spacing,
                    col_spacing,
                    extrusion,
                } => {
                    let idx = backing.bi_common.len() as u32;
                    backing.order_kinds.push(CADF_ENTITY_KIND_BLOCK_INSERT);
                    backing.order_indices.push(idx);
                    backing.bi_common.push(common);
                    backing.bi_block_id.push(block_id.0);
                    backing.bi_pos.push(*position);
                    backing.bi_scale.push(*scale);
                    backing.bi_rot.push(*rotation);
                    backing.bi_rows.push(*rows);
                    backing.bi_cols.push(*cols);
                    backing.bi_row_sp.push(*row_spacing);
                    backing.bi_col_sp.push(*col_spacing);
                    backing.bi_has_ext.push(extrusion.is_some());
                    backing.bi_ext.push(extrusion.unwrap_or([0.0, 0.0, 1.0]));
                }
            }
        }

        // Populate borrowed CadfStrViews pointing into `backing.strings` (immutable once boxed).
        for sid in ha_pat_ids {
            let s = backing.strings.get(sid).unwrap_or("");
            backing.ha_pattern_views.push(CadfStrView::from_str(s));
        }
        for sid in tx_str_ids {
            let s = backing.strings.get(sid).unwrap_or("");
            backing.tx_views.push(CadfStrView::from_str(s));
        }
        for sid in mt_str_ids {
            let s = backing.strings.get(sid).unwrap_or("");
            backing.mt_views.push(CadfStrView::from_str(s));
        }

        let total_loops = backing.ha_lv_offs.len().saturating_sub(1);
        let view = Box::new(CadfReadBatchView {
            total_count: backing.order_kinds.len(),
            order_kinds: ptr_or_null(&backing.order_kinds),
            order_indices: ptr_or_null(&backing.order_indices),
            points: CadfPointBatch {
                count: backing.pt_common.len(),
                common: ptr_or_null(&backing.pt_common),
                positions: ptr_or_null(&backing.pt_pos),
            },
            lines: CadfLineBatch {
                count: backing.ln_common.len(),
                common: ptr_or_null(&backing.ln_common),
                starts: ptr_or_null(&backing.ln_start),
                ends: ptr_or_null(&backing.ln_end),
            },
            circles: CadfCircleBatch {
                count: backing.ci_common.len(),
                common: ptr_or_null(&backing.ci_common),
                centers: ptr_or_null(&backing.ci_center),
                radii: ptr_or_null(&backing.ci_radius),
                has_extrusion: ptr_or_null(&backing.ci_has_ext),
                extrusions: ptr_or_null(&backing.ci_ext),
            },
            arcs: CadfArcBatch {
                count: backing.ar_common.len(),
                common: ptr_or_null(&backing.ar_common),
                centers: ptr_or_null(&backing.ar_center),
                radii: ptr_or_null(&backing.ar_radius),
                start_angles: ptr_or_null(&backing.ar_start),
                end_angles: ptr_or_null(&backing.ar_end),
                has_extrusion: ptr_or_null(&backing.ar_has_ext),
                extrusions: ptr_or_null(&backing.ar_ext),
            },
            ellipses: CadfEllipseBatch {
                count: backing.el_common.len(),
                common: ptr_or_null(&backing.el_common),
                centers: ptr_or_null(&backing.el_center),
                major_axes: ptr_or_null(&backing.el_major),
                minor_ratios: ptr_or_null(&backing.el_ratio),
                start_params: ptr_or_null(&backing.el_start),
                end_params: ptr_or_null(&backing.el_end),
                has_extrusion: ptr_or_null(&backing.el_has_ext),
                extrusions: ptr_or_null(&backing.el_ext),
            },
            polylines3d: CadfPolyline3dBatch {
                count: backing.pl_common.len(),
                common: ptr_or_null(&backing.pl_common),
                closed: ptr_or_null(&backing.pl_closed),
                vertex_offsets: ptr_or_null(&backing.pl_voffs),
                vertices: ptr_or_null(&backing.pl_verts),
                vertices_len: backing.pl_verts.len(),
            },
            lwpolylines: CadfLwPolylineBatch {
                count: backing.lw_common.len(),
                common: ptr_or_null(&backing.lw_common),
                closed: ptr_or_null(&backing.lw_closed),
                elevations: ptr_or_null(&backing.lw_elev),
                has_extrusion: ptr_or_null(&backing.lw_has_ext),
                extrusions: ptr_or_null(&backing.lw_ext),
                vertex_offsets: ptr_or_null(&backing.lw_voffs),
                vertices: ptr_or_null(&backing.lw_verts),
                vertices_len: backing.lw_verts.len(),
                bulge_offsets: ptr_or_null(&backing.lw_boffs),
                bulges: ptr_or_null(&backing.lw_bulges),
                bulges_len: backing.lw_bulges.len(),
                width_offsets: ptr_or_null(&backing.lw_woffs),
                widths: ptr_or_null(&backing.lw_widths),
                widths_len: backing.lw_widths.len(),
            },
            splines: CadfSplineBatch {
                count: backing.sp_common.len(),
                common: ptr_or_null(&backing.sp_common),
                degrees: ptr_or_null(&backing.sp_degree),
                closed: ptr_or_null(&backing.sp_closed),
                knot_offsets: ptr_or_null(&backing.sp_koffs),
                knots: ptr_or_null(&backing.sp_knots),
                knots_len: backing.sp_knots.len(),
                control_point_offsets: ptr_or_null(&backing.sp_cpoffs),
                control_points: ptr_or_null(&backing.sp_cps),
                control_points_len: backing.sp_cps.len(),
                weight_offsets: ptr_or_null(&backing.sp_woffs),
                weights: ptr_or_null(&backing.sp_weights),
                weights_len: backing.sp_weights.len(),
            },
            hatches: CadfHatchBatch {
                count: backing.ha_common.len(),
                common: ptr_or_null(&backing.ha_common),
                pattern_names: ptr_or_null(&backing.ha_pattern_views),
                solid: ptr_or_null(&backing.ha_solid),
                angles: ptr_or_null(&backing.ha_angle),
                scales: ptr_or_null(&backing.ha_scale),
                elevations: ptr_or_null(&backing.ha_elev),
                has_extrusion: ptr_or_null(&backing.ha_has_ext),
                extrusions: ptr_or_null(&backing.ha_ext),
                loop_offsets: ptr_or_null(&backing.ha_loop_offs),
                total_loops,
                loop_vertex_offsets: ptr_or_null(&backing.ha_lv_offs),
                loop_vertices: ptr_or_null(&backing.ha_lverts),
                loop_vertices_len: backing.ha_lverts.len(),
                loop_bulge_offsets: ptr_or_null(&backing.ha_lb_offs),
                loop_bulges: ptr_or_null(&backing.ha_lbulges),
                loop_bulges_len: backing.ha_lbulges.len(),
            },
            texts: CadfTextBatch {
                count: backing.tx_common.len(),
                common: ptr_or_null(&backing.tx_common),
                positions: ptr_or_null(&backing.tx_pos),
                has_align_point: ptr_or_null(&backing.tx_has_align),
                align_points: ptr_or_null(&backing.tx_align),
                heights: ptr_or_null(&backing.tx_height),
                rotations: ptr_or_null(&backing.tx_rot),
                texts: ptr_or_null(&backing.tx_views),
                style_ids: ptr_or_null(&backing.tx_style),
                h_aligns: ptr_or_null(&backing.tx_halign),
                v_aligns: ptr_or_null(&backing.tx_valign),
                has_extrusion: ptr_or_null(&backing.tx_has_ext),
                extrusions: ptr_or_null(&backing.tx_ext),
            },
            mtexts: CadfMTextBatch {
                count: backing.mt_common.len(),
                common: ptr_or_null(&backing.mt_common),
                positions: ptr_or_null(&backing.mt_pos),
                widths: ptr_or_null(&backing.mt_width),
                heights: ptr_or_null(&backing.mt_height),
                rotations: ptr_or_null(&backing.mt_rot),
                texts: ptr_or_null(&backing.mt_views),
                style_ids: ptr_or_null(&backing.mt_style),
                attachments: ptr_or_null(&backing.mt_attach),
                has_extrusion: ptr_or_null(&backing.mt_has_ext),
                extrusions: ptr_or_null(&backing.mt_ext),
            },
            block_inserts: CadfBlockInsertBatch {
                count: backing.bi_common.len(),
                common: ptr_or_null(&backing.bi_common),
                block_ids: ptr_or_null(&backing.bi_block_id),
                positions: ptr_or_null(&backing.bi_pos),
                scales: ptr_or_null(&backing.bi_scale),
                rotations: ptr_or_null(&backing.bi_rot),
                rows: ptr_or_null(&backing.bi_rows),
                cols: ptr_or_null(&backing.bi_cols),
                row_spacings: ptr_or_null(&backing.bi_row_sp),
                col_spacings: ptr_or_null(&backing.bi_col_sp),
                has_extrusion: ptr_or_null(&backing.bi_has_ext),
                extrusions: ptr_or_null(&backing.bi_ext),
            },
            _backing: Box::into_raw(backing) as *mut c_void,
        });

        // SAFETY: `out_batch` is non-null.
        unsafe {
            *out_batch = Box::into_raw(view);
        }
        Ok(())
    })
}

/// Frees a `CadfReadBatchView` returned by `cadf_space_reader_next_batch`.
/// Passing `NULL` is a safe no-op.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_read_batch_free(batch: *mut CadfReadBatchView) {
    crate::ffi_guard_value!((), {
        if !batch.is_null() {
            // SAFETY: `batch` and `_backing` were allocated via `Box::into_raw` in this module.
            unsafe {
                let view = Box::from_raw(batch);
                if !view._backing.is_null() {
                    drop(Box::from_raw(view._backing as *mut BatchBacking));
                }
            }
        }
    });
}
