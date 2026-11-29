//! Batch SoA push functions for all 12 core CADF v0.1 entity kinds plus `CustomEntityEnvelope`.

use cadf::{
    BlockId, CustomEntityEnvelope, Entity, EntityGeometry, EntityId, HatchLoop, LayerId, SpaceId,
    TextStyleId,
};

use crate::error::{CadfStatus, FfiError, FfiResult};
use crate::handles::CadfDoc;
use crate::types::{
    parse_transform_policy, read_extrusions, read_slice, CadfArcBatch, CadfBlockInsertBatch,
    CadfCircleBatch, CadfCustomEntityInfo, CadfEllipseBatch, CadfHatchBatch, CadfLineBatch,
    CadfLwPolylineBatch, CadfMTextBatch, CadfPointBatch, CadfPolyline3dBatch, CadfSplineBatch,
    CadfTextBatch,
};

fn validate_csr_offsets(
    offsets: &[u32],
    count: usize,
    total_len: usize,
    name: &str,
) -> FfiResult<()> {
    if offsets.len() != count + 1 {
        return Err(FfiError::invalid_arg(format!(
            "{name} length must be count + 1"
        )));
    }
    if offsets[0] != 0 {
        return Err(FfiError::invalid_arg(format!("{name}[0] must be 0")));
    }
    let mut prev = 0u32;
    for &off in &offsets[1..] {
        if off < prev {
            return Err(FfiError::invalid_arg(format!(
                "{name} must be monotonically non-decreasing"
            )));
        }
        prev = off;
    }
    if (prev as usize) > total_len {
        return Err(FfiError::invalid_arg(format!(
            "{name} final offset ({prev}) exceeds buffer length ({total_len})"
        )));
    }
    Ok(())
}

/// Pushes a SoA batch of `Point` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_points(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfPointBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let positions = unsafe { read_slice(b.positions, b.count, "batch.positions")? };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Point(positions[i]),
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of `Line` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_lines(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfLineBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let starts = unsafe { read_slice(b.starts, b.count, "batch.starts")? };
        let ends = unsafe { read_slice(b.ends, b.count, "batch.ends")? };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Line {
                    start: starts[i],
                    end: ends[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of `Circle` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_circles(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfCircleBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let centers = unsafe { read_slice(b.centers, b.count, "batch.centers")? };
        let radii = unsafe { read_slice(b.radii, b.count, "batch.radii")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Circle {
                    center: centers[i],
                    radius: radii[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of `Arc` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_arcs(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfArcBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let centers = unsafe { read_slice(b.centers, b.count, "batch.centers")? };
        let radii = unsafe { read_slice(b.radii, b.count, "batch.radii")? };
        let start_angles = unsafe { read_slice(b.start_angles, b.count, "batch.start_angles")? };
        let end_angles = unsafe { read_slice(b.end_angles, b.count, "batch.end_angles")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Arc {
                    center: centers[i],
                    radius: radii[i],
                    start_angle: start_angles[i],
                    end_angle: end_angles[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of `Ellipse` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_ellipses(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfEllipseBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let centers = unsafe { read_slice(b.centers, b.count, "batch.centers")? };
        let major_axes = unsafe { read_slice(b.major_axes, b.count, "batch.major_axes")? };
        let minor_ratios = unsafe { read_slice(b.minor_ratios, b.count, "batch.minor_ratios")? };
        let start_params = unsafe { read_slice(b.start_params, b.count, "batch.start_params")? };
        let end_params = unsafe { read_slice(b.end_params, b.count, "batch.end_params")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Ellipse {
                    center: centers[i],
                    major_axis: major_axes[i],
                    minor_ratio: minor_ratios[i],
                    start_param: start_params[i],
                    end_param: end_params[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of 3D `Polyline3d` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_polylines(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfPolyline3dBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees array lengths match CSR descriptors.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let closed = unsafe { read_slice(b.closed, b.count, "batch.closed")? };
        let v_offs = unsafe { read_slice(b.vertex_offsets, b.count + 1, "batch.vertex_offsets")? };
        let verts = unsafe { read_slice(b.vertices, b.vertices_len, "batch.vertices")? };
        validate_csr_offsets(v_offs, b.count, verts.len(), "batch.vertex_offsets")?;

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let s = v_offs[i] as usize;
            let e = v_offs[i + 1] as usize;
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Polyline3d {
                    vertices: verts[s..e].to_vec(),
                    closed: closed[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of 2D `LwPolyline` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_lwpolylines(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfLwPolylineBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees array lengths match CSR descriptors.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let closed = unsafe { read_slice(b.closed, b.count, "batch.closed")? };
        let elevations = unsafe { read_slice(b.elevations, b.count, "batch.elevations")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };
        let v_offs = unsafe { read_slice(b.vertex_offsets, b.count + 1, "batch.vertex_offsets")? };
        let verts = unsafe { read_slice(b.vertices, b.vertices_len, "batch.vertices")? };
        validate_csr_offsets(v_offs, b.count, verts.len(), "batch.vertex_offsets")?;

        let (b_offs, bulges) = if b.bulge_offsets.is_null() {
            (None, &[][..])
        } else {
            // SAFETY: non-null per check above.
            let offs = unsafe { read_slice(b.bulge_offsets, b.count + 1, "batch.bulge_offsets")? };
            let vals = unsafe { read_slice(b.bulges, b.bulges_len, "batch.bulges")? };
            validate_csr_offsets(offs, b.count, vals.len(), "batch.bulge_offsets")?;
            (Some(offs), vals)
        };

        let (w_offs, widths) = if b.width_offsets.is_null() {
            (None, &[][..])
        } else {
            // SAFETY: non-null per check above.
            let offs = unsafe { read_slice(b.width_offsets, b.count + 1, "batch.width_offsets")? };
            let vals = unsafe { read_slice(b.widths, b.widths_len, "batch.widths")? };
            validate_csr_offsets(offs, b.count, vals.len(), "batch.width_offsets")?;
            (Some(offs), vals)
        };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let vs = v_offs[i] as usize;
            let ve = v_offs[i + 1] as usize;
            let ent_bulges = if let Some(offs) = b_offs {
                let bs = offs[i] as usize;
                let be = offs[i + 1] as usize;
                bulges[bs..be]
                    .iter()
                    .map(|entry| (entry.vertex_index, entry.bulge))
                    .collect()
            } else {
                Vec::new()
            };
            let ent_widths = if let Some(offs) = w_offs {
                let ws = offs[i] as usize;
                let we = offs[i + 1] as usize;
                widths[ws..we]
                    .iter()
                    .map(|entry| (entry.vertex_index, entry.start_width, entry.end_width))
                    .collect()
            } else {
                Vec::new()
            };
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::LwPolyline {
                    vertices: verts[vs..ve].to_vec(),
                    bulges: ent_bulges,
                    widths: ent_widths,
                    closed: closed[i],
                    elevation: elevations[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of `Spline` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_splines(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfSplineBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees array lengths match CSR descriptors.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let degrees = unsafe { read_slice(b.degrees, b.count, "batch.degrees")? };
        let closed = unsafe { read_slice(b.closed, b.count, "batch.closed")? };
        let k_offs = unsafe { read_slice(b.knot_offsets, b.count + 1, "batch.knot_offsets")? };
        let knots = unsafe { read_slice(b.knots, b.knots_len, "batch.knots")? };
        validate_csr_offsets(k_offs, b.count, knots.len(), "batch.knot_offsets")?;

        let cp_offs = unsafe {
            read_slice(
                b.control_point_offsets,
                b.count + 1,
                "batch.control_point_offsets",
            )?
        };
        let cps = unsafe {
            read_slice(
                b.control_points,
                b.control_points_len,
                "batch.control_points",
            )?
        };
        validate_csr_offsets(cp_offs, b.count, cps.len(), "batch.control_point_offsets")?;

        let (w_offs, weights) = if b.weight_offsets.is_null() {
            (None, &[][..])
        } else {
            // SAFETY: non-null per check above.
            let offs =
                unsafe { read_slice(b.weight_offsets, b.count + 1, "batch.weight_offsets")? };
            let vals = unsafe { read_slice(b.weights, b.weights_len, "batch.weights")? };
            validate_csr_offsets(offs, b.count, vals.len(), "batch.weight_offsets")?;
            (Some(offs), vals)
        };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let ks = k_offs[i] as usize;
            let ke = k_offs[i + 1] as usize;
            let cs = cp_offs[i] as usize;
            let ce = cp_offs[i + 1] as usize;
            let ent_weights = if let Some(offs) = w_offs {
                let ws = offs[i] as usize;
                let we = offs[i + 1] as usize;
                weights[ws..we].to_vec()
            } else {
                Vec::new()
            };
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Spline {
                    degree: degrees[i],
                    knots: knots[ks..ke].to_vec(),
                    control_points: cps[cs..ce].to_vec(),
                    weights: ent_weights,
                    closed: closed[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a SoA batch of `Hatch` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_hatches(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfHatchBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees array lengths match CSR descriptors.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let pattern_names = unsafe { read_slice(b.pattern_names, b.count, "batch.pattern_names")? };
        let solid = unsafe { read_slice(b.solid, b.count, "batch.solid")? };
        let angles = unsafe { read_slice(b.angles, b.count, "batch.angles")? };
        let scales = unsafe { read_slice(b.scales, b.count, "batch.scales")? };
        let elevations = unsafe { read_slice(b.elevations, b.count, "batch.elevations")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        let loop_offs = unsafe { read_slice(b.loop_offsets, b.count + 1, "batch.loop_offsets")? };
        validate_csr_offsets(loop_offs, b.count, b.total_loops, "batch.loop_offsets")?;

        let lv_offs = unsafe {
            read_slice(
                b.loop_vertex_offsets,
                b.total_loops + 1,
                "batch.loop_vertex_offsets",
            )?
        };
        let lverts =
            unsafe { read_slice(b.loop_vertices, b.loop_vertices_len, "batch.loop_vertices")? };
        validate_csr_offsets(
            lv_offs,
            b.total_loops,
            lverts.len(),
            "batch.loop_vertex_offsets",
        )?;

        let (lb_offs, lbulges) = if b.loop_bulge_offsets.is_null() {
            (None, &[][..])
        } else {
            // SAFETY: non-null per check above.
            let offs = unsafe {
                read_slice(
                    b.loop_bulge_offsets,
                    b.total_loops + 1,
                    "batch.loop_bulge_offsets",
                )?
            };
            let vals =
                unsafe { read_slice(b.loop_bulges, b.loop_bulges_len, "batch.loop_bulges")? };
            validate_csr_offsets(offs, b.total_loops, vals.len(), "batch.loop_bulge_offsets")?;
            (Some(offs), vals)
        };

        // SAFETY: `doc` is non-null.
        let inner = unsafe { &mut (*doc).doc };
        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            // SAFETY: validated inside `as_str`.
            let pat_str = unsafe { pattern_names[i].as_str("hatch.pattern_name")? };
            let pattern_name = inner.strings.intern(pat_str).map_err(FfiError::from)?;
            let ls = loop_offs[i] as usize;
            let le = loop_offs[i + 1] as usize;
            let mut loops = Vec::with_capacity(le - ls);
            for li in ls..le {
                let vs = lv_offs[li] as usize;
                let ve = lv_offs[li + 1] as usize;
                let bulges = if let Some(offs) = lb_offs {
                    let bs = offs[li] as usize;
                    let be = offs[li + 1] as usize;
                    lbulges[bs..be]
                        .iter()
                        .map(|entry| (entry.vertex_index, entry.bulge))
                        .collect()
                } else {
                    Vec::new()
                };
                loops.push(HatchLoop {
                    vertices: lverts[vs..ve].to_vec(),
                    bulges,
                });
            }
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Hatch {
                    loops,
                    pattern_name,
                    solid: solid[i],
                    angle: angles[i],
                    scale: scales[i],
                    elevation: elevations[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        inner
            .spaces
            .entry(SpaceId(space_id))
            .or_default()
            .extend(built);
        Ok(())
    })
}

/// Pushes a SoA batch of single-line `Text` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_texts(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfTextBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let positions = unsafe { read_slice(b.positions, b.count, "batch.positions")? };
        let heights = unsafe { read_slice(b.heights, b.count, "batch.heights")? };
        let rotations = unsafe { read_slice(b.rotations, b.count, "batch.rotations")? };
        let texts = unsafe { read_slice(b.texts, b.count, "batch.texts")? };
        let style_ids = unsafe { read_slice(b.style_ids, b.count, "batch.style_ids")? };
        let h_aligns = unsafe { read_slice(b.h_aligns, b.count, "batch.h_aligns")? };
        let v_aligns = unsafe { read_slice(b.v_aligns, b.count, "batch.v_aligns")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        let (has_align, align_pts) = if b.has_align_point.is_null() {
            (None, &[][..])
        } else {
            // SAFETY: non-null per check above.
            let flags = unsafe { read_slice(b.has_align_point, b.count, "batch.has_align_point")? };
            let pts = unsafe { read_slice(b.align_points, b.count, "batch.align_points")? };
            (Some(flags), pts)
        };

        // SAFETY: `doc` is non-null.
        let inner = unsafe { &mut (*doc).doc };
        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            // SAFETY: validated inside `as_str`.
            let text_s = unsafe { texts[i].as_str("text.text")? };
            let text_id = inner.strings.intern(text_s).map_err(FfiError::from)?;
            let align_point = has_align.and_then(|flags| flags[i].then_some(align_pts[i]));
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::Text {
                    position: positions[i],
                    align_point,
                    height: heights[i],
                    rotation: rotations[i],
                    text: text_id,
                    style_id: TextStyleId(style_ids[i]),
                    h_align: h_aligns[i],
                    v_align: v_aligns[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        inner
            .spaces
            .entry(SpaceId(space_id))
            .or_default()
            .extend(built);
        Ok(())
    })
}

/// Pushes a SoA batch of multi-line `MText` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_mtexts(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfMTextBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let positions = unsafe { read_slice(b.positions, b.count, "batch.positions")? };
        let widths = unsafe { read_slice(b.widths, b.count, "batch.widths")? };
        let heights = unsafe { read_slice(b.heights, b.count, "batch.heights")? };
        let rotations = unsafe { read_slice(b.rotations, b.count, "batch.rotations")? };
        let texts = unsafe { read_slice(b.texts, b.count, "batch.texts")? };
        let style_ids = unsafe { read_slice(b.style_ids, b.count, "batch.style_ids")? };
        let attachments = unsafe { read_slice(b.attachments, b.count, "batch.attachments")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        // SAFETY: `doc` is non-null.
        let inner = unsafe { &mut (*doc).doc };
        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            // SAFETY: validated inside `as_str`.
            let text_s = unsafe { texts[i].as_str("mtext.text")? };
            let text_id = inner.strings.intern(text_s).map_err(FfiError::from)?;
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::MText {
                    position: positions[i],
                    width: widths[i],
                    height: heights[i],
                    rotation: rotations[i],
                    text: text_id,
                    style_id: TextStyleId(style_ids[i]),
                    attachment: attachments[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        inner
            .spaces
            .entry(SpaceId(space_id))
            .or_default()
            .extend(built);
        Ok(())
    })
}

/// Pushes a SoA batch of `BlockInsert` / `MINSERT` entities into `space_id`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_block_inserts(
    doc: *mut CadfDoc,
    space_id: u32,
    batch: *const CadfBlockInsertBatch,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if batch.is_null() {
            return Err(FfiError::null_ptr("batch"));
        }
        // SAFETY: `batch` is non-null.
        let b = unsafe { *batch };
        if b.count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees arrays have length `b.count`.
        let commons = unsafe { read_slice(b.common, b.count, "batch.common")? };
        let block_ids = unsafe { read_slice(b.block_ids, b.count, "batch.block_ids")? };
        let positions = unsafe { read_slice(b.positions, b.count, "batch.positions")? };
        let scales = unsafe { read_slice(b.scales, b.count, "batch.scales")? };
        let rotations = unsafe { read_slice(b.rotations, b.count, "batch.rotations")? };
        let rows = unsafe { read_slice(b.rows, b.count, "batch.rows")? };
        let cols = unsafe { read_slice(b.cols, b.count, "batch.cols")? };
        let row_spacings = unsafe { read_slice(b.row_spacings, b.count, "batch.row_spacings")? };
        let col_spacings = unsafe { read_slice(b.col_spacings, b.count, "batch.col_spacings")? };
        let extrusions = unsafe { read_extrusions(b.has_extrusion, b.extrusions, b.count)? };

        let mut built = Vec::with_capacity(b.count);
        for i in 0..b.count {
            let entity = Entity {
                common: commons[i].to_cadf()?,
                geometry: EntityGeometry::BlockInsert {
                    block_id: BlockId(block_ids[i]),
                    position: positions[i],
                    scale: scales[i],
                    rotation: rotations[i],
                    rows: rows[i],
                    cols: cols[i],
                    row_spacing: row_spacings[i],
                    col_spacing: col_spacings[i],
                    extrusion: extrusions[i],
                },
            };
            entity.validate().map_err(FfiError::from)?;
            built.push(entity);
        }
        // SAFETY: `doc` is non-null.
        unsafe {
            (*doc)
                .doc
                .spaces
                .entry(SpaceId(space_id))
                .or_default()
                .extend(built)
        };
        Ok(())
    })
}

/// Pushes a batch of `CustomEntityEnvelope` entries into `doc.extensions.custom_entities`.
///
/// # Safety
/// All non-NULL pointer arguments must be valid and properly aligned for their documented types and lengths.
#[no_mangle]
pub unsafe extern "C" fn cadf_doc_push_custom_entities(
    doc: *mut CadfDoc,
    items: *const CadfCustomEntityInfo,
    count: usize,
) -> CadfStatus {
    crate::ffi_guard!({
        if doc.is_null() {
            return Err(FfiError::null_ptr("doc"));
        }
        if count == 0 {
            return Ok(());
        }
        // SAFETY: caller guarantees `items` has `count` valid elements.
        let slice = unsafe { read_slice(items, count, "items")? };
        let mut built = Vec::with_capacity(count);
        for item in slice {
            let entity_id = EntityId::new(item.entity_id).map_err(FfiError::from)?;
            let aabb = item.aabb.to_cadf()?;
            let transform_policy = parse_transform_policy(item.transform_policy)?;
            // SAFETY: validated inside `read_slice`.
            let raw_refs = unsafe { read_slice(item.refs_ptr, item.refs_len, "custom.refs")? };
            let mut refs = Vec::with_capacity(raw_refs.len());
            for r in raw_refs {
                refs.push(r.to_cadf()?);
            }
            // SAFETY: validated inside `read_slice`.
            let payload_bytes = unsafe {
                read_slice(item.payload.ptr, item.payload.len, "custom.payload")?.to_vec()
            };
            let env = CustomEntityEnvelope {
                entity_id,
                extension_id: item.extension_id,
                space_id: SpaceId(item.space_id),
                layer_id: LayerId(item.layer_id),
                draw_order: item.draw_order,
                aabb,
                envelope_transform: item.envelope_transform,
                transform_policy,
                proxy_geometry_ref: item
                    .has_proxy_geometry_ref
                    .then_some(item.proxy_geometry_ref),
                flags: item.flags,
                refs,
                payload_bytes,
            };
            env.validate().map_err(FfiError::from)?;
            built.push(env);
        }
        // SAFETY: `doc` is non-null.
        unsafe { (*doc).doc.extensions.custom_entities.extend(built) };
        Ok(())
    })
}
