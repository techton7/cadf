//! Deterministic fallback lowering routines for hosts lacking native support
//! for splines, ellipses, hatches, polyline bulges, `MINSERT` grids, or custom entities.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;
use core::f64::consts::TAU;

use cadf::{
    CommonProps, CustomEntityEnvelope, Entity, EntityGeometry, IdGenerator,
    DEFAULT_EXTRUSION_NORMAL,
};

use crate::capabilities::{FallbackPolicy, HostCapabilities, LoweringConfig};
use crate::error::{AdapterDiagnostic, AdapterError, AdapterResult, DiagnosticCode};
use crate::math::{
    abs_f64, atan2_f64, atan_f64, cross3, floor_f64, normalize3, ocs_to_wcs, sin_cos_f64, sqrt_f64,
};

/// Evaluates a B-spline / NURBS curve at parameter `u` using the iterative De Boor algorithm.
fn eval_nurbs_point(
    degree: usize,
    knots: &[f64],
    control_points: &[[f64; 3]],
    weights: &[f64],
    span: usize,
    u: f64,
) -> Option<[f64; 3]> {
    let p = degree;
    if span < p || span >= control_points.len() {
        return None;
    }
    let mut d = Vec::with_capacity(p + 1);
    for j in 0..=p {
        let idx = span - p + j;
        let cp = *control_points.get(idx)?;
        let w = if weights.is_empty() {
            1.0
        } else {
            *weights.get(idx)?
        };
        d.push([cp[0] * w, cp[1] * w, cp[2] * w, w]);
    }
    for r in 1..=p {
        for j in (r..=p).rev() {
            let i = span - p + j;
            let left = *knots.get(i)?;
            let right = *knots.get(i + p + 1 - r)?;
            let denom = right - left;
            let alpha = if abs_f64(denom) <= 1e-15 {
                0.0
            } else {
                (u - left) / denom
            };
            let prev = d[j - 1];
            let cur = d[j];
            d[j] = [
                (1.0 - alpha) * prev[0] + alpha * cur[0],
                (1.0 - alpha) * prev[1] + alpha * cur[1],
                (1.0 - alpha) * prev[2] + alpha * cur[2],
                (1.0 - alpha) * prev[3] + alpha * cur[3],
            ];
        }
    }
    let h = d[p];
    if abs_f64(h[3]) <= 1e-15 || !h[3].is_finite() {
        return None;
    }
    Some([h[0] / h[3], h[1] / h[3], h[2] / h[3]])
}

/// Lowers an [`EntityGeometry::Spline`] entity into a sampled [`EntityGeometry::Polyline3d`].
pub fn lower_spline(entity: &Entity, config: &LoweringConfig) -> AdapterResult<Entity> {
    config.validate()?;
    let EntityGeometry::Spline {
        degree,
        knots,
        control_points,
        weights,
        closed,
    } = &entity.geometry
    else {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "lower_spline requires EntityGeometry::Spline",
        });
    };

    let p = usize::from(*degree);
    let n = control_points.len();
    if p == 0 || n <= p || knots.len() < n + p + 1 {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "invalid spline degree, control point count, or knot vector length",
        });
    }

    let mut vertices = Vec::new();
    let samples = config.spline_samples_per_span;

    for span in p..n {
        let u0 = knots[span];
        let u1 = knots[span + 1];
        if abs_f64(u1 - u0) <= 1e-15 {
            continue;
        }
        let start_step = if vertices.is_empty() { 0 } else { 1 };
        for step in start_step..=samples {
            let t = (step as f64) / (samples as f64);
            let u = u0 + (u1 - u0) * t;
            if let Some(pt) = eval_nurbs_point(p, knots, control_points, weights, span, u) {
                vertices.push(pt);
            }
        }
    }

    if vertices.is_empty() {
        vertices.extend_from_slice(control_points);
    }

    Ok(Entity {
        common: entity.common.clone(),
        geometry: EntityGeometry::Polyline3d {
            vertices,
            closed: *closed,
        },
    })
}

/// Lowers an [`EntityGeometry::Ellipse`] entity into a sampled [`EntityGeometry::Polyline3d`].
pub fn lower_ellipse(entity: &Entity, config: &LoweringConfig) -> AdapterResult<Entity> {
    config.validate()?;
    let EntityGeometry::Ellipse {
        center,
        major_axis,
        minor_ratio,
        start_param,
        end_param,
        extrusion,
    } = &entity.geometry
    else {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "lower_ellipse requires EntityGeometry::Ellipse",
        });
    };

    let major_len = sqrt_f64(
        major_axis[0] * major_axis[0]
            + major_axis[1] * major_axis[1]
            + major_axis[2] * major_axis[2],
    );
    if major_len <= 0.0 || !major_len.is_finite() {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "ellipse major_axis must be non-zero",
        });
    }

    let normal = normalize3(extrusion.unwrap_or(DEFAULT_EXTRUSION_NORMAL));
    let minor_dir = normalize3(cross3(normal, *major_axis));
    let minor_len = major_len * *minor_ratio;
    let minor_axis = [
        minor_dir[0] * minor_len,
        minor_dir[1] * minor_len,
        minor_dir[2] * minor_len,
    ];

    let mut sweep = *end_param - *start_param;
    if sweep <= 0.0 {
        sweep += TAU;
    }
    let closed = abs_f64(sweep - TAU) <= 1e-9;

    let by_angle = ceil_usize(sweep / config.max_angle_step);
    let max_radius = if major_len > minor_len {
        major_len
    } else {
        minor_len
    };
    let by_chord = if max_radius > config.chord_tolerance {
        let ratio = 1.0 - config.chord_tolerance / max_radius;
        // Approximate half-angle from chord sagitta: sin(theta/2) ~= sqrt(2 * tol / R)
        let sin_half = sqrt_f64((1.0 - ratio) * 2.0);
        let step = if sin_half > 0.0 {
            2.0 * atan_f64(sin_half)
        } else {
            config.max_angle_step
        };
        if step > 0.0 {
            ceil_usize(sweep / step)
        } else {
            config.max_segments
        }
    } else {
        config.min_segments
    };

    let segments = by_angle
        .max(by_chord)
        .clamp(config.min_segments, config.max_segments);

    let count = if closed { segments } else { segments + 1 };
    let mut vertices = Vec::with_capacity(count);
    for i in 0..count {
        let t = *start_param + sweep * (i as f64) / (segments as f64);
        let (sin_t, cos_t) = sin_cos_f64(t);
        vertices.push([
            center[0] + major_axis[0] * cos_t + minor_axis[0] * sin_t,
            center[1] + major_axis[1] * cos_t + minor_axis[1] * sin_t,
            center[2] + major_axis[2] * cos_t + minor_axis[2] * sin_t,
        ]);
    }

    Ok(Entity {
        common: entity.common.clone(),
        geometry: EntityGeometry::Polyline3d { vertices, closed },
    })
}

/// Lowers an [`EntityGeometry::Hatch`] into closed boundary contour [`EntityGeometry::LwPolyline`]
/// entities (one per hatch loop).
pub fn lower_hatch(
    entity: &Entity,
    config: &LoweringConfig,
    subdivide_bulges: bool,
    id_gen: &mut IdGenerator,
) -> AdapterResult<Vec<Entity>> {
    config.validate()?;
    let EntityGeometry::Hatch {
        loops,
        elevation,
        extrusion,
        ..
    } = &entity.geometry
    else {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "lower_hatch requires EntityGeometry::Hatch",
        });
    };

    let mut out = Vec::with_capacity(loops.len());
    for (idx, hloop) in loops.iter().enumerate() {
        let mut common = entity.common.clone();
        if idx > 0 {
            common.entity_id = id_gen.next_id();
        }
        let poly = Entity {
            common,
            geometry: EntityGeometry::LwPolyline {
                vertices: hloop.vertices.clone(),
                bulges: hloop.bulges.clone(),
                widths: Vec::new(),
                closed: true,
                elevation: *elevation,
                extrusion: *extrusion,
            },
        };
        if subdivide_bulges && !hloop.bulges.is_empty() {
            out.push(lower_lwpolyline_bulges(&poly, config)?);
        } else {
            out.push(poly);
        }
    }
    Ok(out)
}

/// Subdivides all non-zero bulge arc segments in an [`EntityGeometry::LwPolyline`] into
/// chord-bounded planar straight segments.
pub fn lower_lwpolyline_bulges(entity: &Entity, config: &LoweringConfig) -> AdapterResult<Entity> {
    config.validate()?;
    let EntityGeometry::LwPolyline {
        vertices,
        bulges,
        closed,
        elevation,
        extrusion,
        ..
    } = &entity.geometry
    else {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "lower_lwpolyline_bulges requires EntityGeometry::LwPolyline",
        });
    };

    if vertices.len() < 2 || bulges.is_empty() {
        return Ok(Entity {
            common: entity.common.clone(),
            geometry: EntityGeometry::LwPolyline {
                vertices: vertices.clone(),
                bulges: Vec::new(),
                widths: Vec::new(),
                closed: *closed,
                elevation: *elevation,
                extrusion: *extrusion,
            },
        });
    }

    let bulge_map: BTreeMap<usize, f64> =
        bulges.iter().map(|&(idx, b)| (idx as usize, b)).collect();

    let seg_count = if *closed {
        vertices.len()
    } else {
        vertices.len() - 1
    };

    let mut out_verts = Vec::with_capacity(vertices.len() * 2);
    for i in 0..seg_count {
        let p0 = vertices[i];
        let p1 = vertices[(i + 1) % vertices.len()];
        out_verts.push(p0);

        let b = bulge_map.get(&i).copied().unwrap_or(0.0);
        if abs_f64(b) <= 1e-12 {
            continue;
        }

        let dx = p1[0] - p0[0];
        let dy = p1[1] - p0[1];
        let chord = sqrt_f64(dx * dx + dy * dy);
        if chord <= 1e-15 {
            continue;
        }

        let sweep = 4.0 * atan_f64(b);
        let abs_sweep = abs_f64(sweep);
        let half_sweep = abs_sweep * 0.5;
        let (sin_half, _) = sin_cos_f64(half_sweep);
        if abs_f64(sin_half) <= 1e-15 {
            continue;
        }
        let radius = chord / (2.0 * abs_f64(sin_half));
        let sagitta_to_center = (1.0 - b * b) / (2.0 * b);
        let mid_x = 0.5 * (p0[0] + p1[0]);
        let mid_y = 0.5 * (p0[1] + p1[1]);
        // Perpendicular left normal to chord: (-dy, dx) / 2 * sagitta_to_center
        let cx = mid_x - 0.5 * dy * sagitta_to_center;
        let cy = mid_y + 0.5 * dx * sagitta_to_center;
        let start_angle = atan2_f64(p0[1] - cy, p0[0] - cx);

        let by_angle = ceil_usize(abs_sweep / config.max_angle_step);
        let by_chord = if radius > config.chord_tolerance {
            let sin_q = sqrt_f64(2.0 * config.chord_tolerance / radius);
            let step = if sin_q > 0.0 {
                2.0 * atan_f64(sin_q)
            } else {
                config.max_angle_step
            };
            if step > 0.0 {
                ceil_usize(abs_sweep / step)
            } else {
                config.max_segments
            }
        } else {
            config.min_segments
        };
        let steps = by_angle
            .max(by_chord)
            .clamp(config.min_segments, config.max_segments);

        for s in 1..steps {
            let angle = start_angle + sweep * (s as f64) / (steps as f64);
            let (sa, ca) = sin_cos_f64(angle);
            out_verts.push([cx + radius * ca, cy + radius * sa]);
        }
    }
    if !*closed {
        if let Some(&last) = vertices.last() {
            out_verts.push(last);
        }
    }

    Ok(Entity {
        common: entity.common.clone(),
        geometry: EntityGeometry::LwPolyline {
            vertices: out_verts,
            bulges: Vec::new(),
            widths: Vec::new(),
            closed: *closed,
            elevation: *elevation,
            extrusion: *extrusion,
        },
    })
}

/// Expands a `BlockInsert` `MINSERT` grid (`rows > 1 || cols > 1`) into individual
/// `BlockInsert` instances (`rows = 1, cols = 1`).
pub fn expand_minsert(entity: &Entity, id_gen: &mut IdGenerator) -> AdapterResult<Vec<Entity>> {
    let EntityGeometry::BlockInsert {
        block_id,
        position,
        scale,
        rotation,
        rows,
        cols,
        row_spacing,
        col_spacing,
        extrusion,
    } = &entity.geometry
    else {
        return Err(AdapterError::InvalidGeometry {
            entity_id: Some(entity.common.entity_id),
            reason: "expand_minsert requires EntityGeometry::BlockInsert",
        });
    };

    let r_cnt = usize::from((*rows).max(1));
    let c_cnt = usize::from((*cols).max(1));
    let total = r_cnt.saturating_mul(c_cnt);
    let (sin_r, cos_r) = sin_cos_f64(*rotation);

    let mut out = Vec::with_capacity(total);
    let mut first = true;
    for r in 0..r_cnt {
        for c in 0..c_cnt {
            let lx = (c as f64) * *col_spacing;
            let ly = (r as f64) * *row_spacing;
            let rx = lx * cos_r - ly * sin_r;
            let ry = lx * sin_r + ly * cos_r;
            let world_offset = match extrusion {
                Some(n) => ocs_to_wcs([rx, ry, 0.0], *n),
                None => [rx, ry, 0.0],
            };
            let mut common = entity.common.clone();
            if !first {
                common.entity_id = id_gen.next_id();
            }
            first = false;
            out.push(Entity {
                common,
                geometry: EntityGeometry::BlockInsert {
                    block_id: *block_id,
                    position: [
                        position[0] + world_offset[0],
                        position[1] + world_offset[1],
                        position[2] + world_offset[2],
                    ],
                    scale: *scale,
                    rotation: *rotation,
                    rows: 1,
                    cols: 1,
                    row_spacing: 0.0,
                    col_spacing: 0.0,
                    extrusion: *extrusion,
                },
            });
        }
    }
    Ok(out)
}

/// Lowers a [`CustomEntityEnvelope`] to core proxy entities when the host lacks
/// `CustomEntityPort` support.
///
/// If `proxy_entities` is non-empty, returns cloned proxy entities with deterministic IDs.
/// Otherwise synthesizes a closed 3D bounding-box wireframe `Polyline3d` from `envelope.aabb`.
#[must_use]
pub fn lower_custom_entity_to_proxy(
    envelope: &CustomEntityEnvelope,
    proxy_entities: &[Entity],
    id_gen: &mut IdGenerator,
) -> Vec<Entity> {
    if !proxy_entities.is_empty() {
        return proxy_entities
            .iter()
            .enumerate()
            .map(|(i, ent)| {
                let mut cloned = ent.clone();
                if i > 0 {
                    cloned.common.entity_id = id_gen.next_id();
                }
                cloned
            })
            .collect();
    }

    let min = envelope.aabb.min;
    let max = envelope.aabb.max;
    let vertices = vec![
        [min[0], min[1], min[2]],
        [max[0], min[1], min[2]],
        [max[0], max[1], min[2]],
        [min[0], max[1], min[2]],
        [min[0], min[1], max[2]],
        [max[0], min[1], max[2]],
        [max[0], max[1], max[2]],
        [min[0], max[1], max[2]],
    ];
    vec![Entity {
        common: CommonProps::new(envelope.entity_id, envelope.draw_order, envelope.layer_id),
        geometry: EntityGeometry::Polyline3d {
            vertices,
            closed: true,
        },
    }]
}

/// Applies capability-driven fallback lowering to a single `Entity`, respecting
/// [`HostCapabilities::fallback_policy`] and appending any warnings to `diagnostics`.
pub fn apply_fallbacks_for_entity(
    entity: &Entity,
    caps: &HostCapabilities,
    id_gen: &mut IdGenerator,
    diagnostics: &mut Vec<AdapterDiagnostic>,
) -> AdapterResult<Vec<Entity>> {
    match &entity.geometry {
        EntityGeometry::Spline { .. } if !caps.supports_spline => {
            if caps.fallback_policy == FallbackPolicy::StrictReject {
                return Err(AdapterError::UnsupportedFeature {
                    feature: "Spline",
                    entity_id: Some(entity.common.entity_id),
                });
            }
            let lowered = lower_spline(entity, &caps.lowering)?;
            diagnostics.push(AdapterDiagnostic::warning(
                DiagnosticCode::SplineLowered,
                Some(entity.common.entity_id),
                "Spline lowered to sampled Polyline3d".to_string(),
            ));
            Ok(vec![lowered])
        }
        EntityGeometry::Ellipse { .. } if !caps.supports_ellipse => {
            if caps.fallback_policy == FallbackPolicy::StrictReject {
                return Err(AdapterError::UnsupportedFeature {
                    feature: "Ellipse",
                    entity_id: Some(entity.common.entity_id),
                });
            }
            let lowered = lower_ellipse(entity, &caps.lowering)?;
            diagnostics.push(AdapterDiagnostic::warning(
                DiagnosticCode::EllipseLowered,
                Some(entity.common.entity_id),
                "Ellipse lowered to sampled Polyline3d".to_string(),
            ));
            Ok(vec![lowered])
        }
        EntityGeometry::Hatch { .. } if !caps.supports_hatch => {
            if caps.fallback_policy == FallbackPolicy::StrictReject {
                return Err(AdapterError::UnsupportedFeature {
                    feature: "Hatch",
                    entity_id: Some(entity.common.entity_id),
                });
            }
            let lowered = lower_hatch(
                entity,
                &caps.lowering,
                !caps.supports_lwpolyline_bulge,
                id_gen,
            )?;
            diagnostics.push(AdapterDiagnostic::warning(
                DiagnosticCode::HatchLowered,
                Some(entity.common.entity_id),
                format!("Hatch lowered to {} boundary contour(s)", lowered.len()),
            ));
            Ok(lowered)
        }
        EntityGeometry::LwPolyline { bulges, .. }
            if !caps.supports_lwpolyline_bulge
                && bulges.iter().any(|&(_, b)| abs_f64(b) > 1e-12) =>
        {
            if caps.fallback_policy == FallbackPolicy::StrictReject {
                return Err(AdapterError::UnsupportedFeature {
                    feature: "LwPolyline.bulge",
                    entity_id: Some(entity.common.entity_id),
                });
            }
            let lowered = lower_lwpolyline_bulges(entity, &caps.lowering)?;
            diagnostics.push(AdapterDiagnostic::warning(
                DiagnosticCode::BulgeSubdivided,
                Some(entity.common.entity_id),
                "LwPolyline bulge arcs subdivided into straight segments".to_string(),
            ));
            Ok(vec![lowered])
        }
        EntityGeometry::BlockInsert { rows, cols, .. }
            if !caps.supports_minsert && (*rows > 1 || *cols > 1) =>
        {
            if caps.fallback_policy == FallbackPolicy::StrictReject {
                return Err(AdapterError::UnsupportedFeature {
                    feature: "BlockInsert.MINSERT",
                    entity_id: Some(entity.common.entity_id),
                });
            }
            let expanded = expand_minsert(entity, id_gen)?;
            diagnostics.push(AdapterDiagnostic::warning(
                DiagnosticCode::MinsertExpanded,
                Some(entity.common.entity_id),
                format!(
                    "MINSERT {}x{} expanded into {} individual inserts",
                    rows,
                    cols,
                    expanded.len()
                ),
            ));
            Ok(expanded)
        }
        _ => Ok(vec![entity.clone()]),
    }
}

fn ceil_usize(x: f64) -> usize {
    if !x.is_finite() || x <= 0.0 {
        return 0;
    }
    let f = floor_f64(x);
    let c = if x > f { f + 1.0 } else { f };
    if c >= (usize::MAX as f64) {
        usize::MAX
    } else {
        c as usize
    }
}
