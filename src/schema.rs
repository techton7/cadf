//! Persistent entity identifiers, bounding boxes, and 2D/3D SoA entity schema for CADF v0.1.
//!
//! Implements all 12 core v0.1 entity kinds with a strict 2D planar vs. 3D coordinate pool split
//! so planar entities (`LwPolyline`, `Hatch`) incur zero `z` coordinate column overhead, while
//! all `f64` coordinates are stored in contiguous SoA arrays (`xs`, `ys`, `zs`) for optimal
//! `ByteStreamSplit` compression and bit-exact IEEE-754 preservation.

use alloc::vec::Vec;

use crate::codec::{byte_stream_split_f64, byte_stream_unsplit_f64};
use crate::error::{Error, Result};
use crate::hash::xxh3_64;
use crate::limits::{
    checked_mul_usize, try_u64_to_usize, try_vec_with_capacity, Limits, WorkBudget,
};
use crate::tables::{
    validate_finite_f64, validate_finite_point2, validate_finite_point3, BlockId, Color,
    CoreTables, LayerId, LinetypeId, StringId, StringPool, TextStyleId,
};

/// Four-byte magic prefix for an encoded SoA entity tile payload.
pub const ENTITY_TILE_MAGIC: [u8; 4] = *b"CTIL";

/// Wire schema version for v0.1 SoA entity tiles.
pub const ENTITY_TILE_VERSION: u16 = 1;

/// Maximum permitted B-spline degree in CADF v0.1 (`1..=64`).
pub const MAX_SPLINE_DEGREE: u16 = 64;

/// Default extrusion normal `(0.0, 0.0, 1.0)` omitted from sparse sidecar columns.
pub const DEFAULT_EXTRUSION_NORMAL: [f64; 3] = [0.0, 0.0, 1.0];

/// Common entity flag: entity is visible.
pub const ENTITY_FLAG_VISIBLE: u16 = 1 << 0;

/// Common entity flag: entity inherits unspecified properties from its layer.
pub const ENTITY_FLAG_BY_LAYER: u16 = 1 << 1;

/// Common entity flag: entity inherits unspecified properties from its enclosing block.
pub const ENTITY_FLAG_BY_BLOCK: u16 = 1 << 2;

/// Maximum entities allowed in a single decoded tile payload.
const MAX_TILE_ENTITIES: usize = 1_000_000;

/// Maximum total 2D or 3D vertices allowed in a single decoded tile payload.
const MAX_TILE_VERTICES: usize = 16_000_000;

/// Maximum loops allowed on a single `Hatch` entity.
const MAX_HATCH_LOOPS: usize = 65_536;

/// Maximum knots allowed on a single `Spline` entity.
const MAX_SPLINE_KNOTS: usize = 1_000_000;

/// Persistent nonzero 64-bit entity identifier (`AcDbHandle`-compatible).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityId(pub u64);

impl EntityId {
    /// Creates a validated nonzero [`EntityId`], rejecting `0`.
    pub const fn new(raw: u64) -> Result<Self> {
        if raw == 0 {
            return Err(Error::InvalidData("entity_id must be non-zero"));
        }
        Ok(Self(raw))
    }

    /// Returns the raw `u64` identifier.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Deterministic `splitmix64` generator producing nonzero [`EntityId`] values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdGenerator {
    state: u64,
}

impl IdGenerator {
    /// Creates a new deterministic [`IdGenerator`] seeded with `seed`.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// Generates the next nonzero [`EntityId`], skipping `0`.
    pub fn next_id(&mut self) -> EntityId {
        loop {
            self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            if z != 0 {
                return EntityId(z);
            }
        }
    }
}

/// Three-dimensional axis-aligned bounding box in world `f64` coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb3 {
    /// Minimum corner `[min_x, min_y, min_z]`.
    pub min: [f64; 3],
    /// Maximum corner `[max_x, max_y, max_z]`.
    pub max: [f64; 3],
}

impl Aabb3 {
    /// Constructs a validated [`Aabb3`], rejecting non-finite coordinates or inverted bounds.
    pub fn new(min: [f64; 3], max: [f64; 3]) -> Result<Self> {
        let aabb = Self { min, max };
        aabb.validate()?;
        Ok(aabb)
    }

    /// Validates that all coordinates are finite and `min[i] <= max[i]` on every axis.
    pub fn validate(&self) -> Result<()> {
        validate_finite_point3(self.min, "aabb.min")?;
        validate_finite_point3(self.max, "aabb.max")?;
        if self.min[0] > self.max[0] || self.min[1] > self.max[1] || self.min[2] > self.max[2] {
            return Err(Error::InvalidData("aabb min exceeds max"));
        }
        Ok(())
    }

    /// Creates a degenerate [`Aabb3`] enclosing a single point.
    pub fn from_point(point: [f64; 3]) -> Result<Self> {
        validate_finite_point3(point, "aabb.point")?;
        Ok(Self {
            min: point,
            max: point,
        })
    }

    /// Creates the tightest [`Aabb3`] enclosing a non-empty slice of 3D points.
    pub fn from_points(points: &[[f64; 3]]) -> Result<Self> {
        let first = *points
            .first()
            .ok_or(Error::InvalidData("aabb requires at least one point"))?;
        validate_finite_point3(first, "aabb.point")?;
        let mut min = first;
        let mut max = first;
        for &p in &points[1..] {
            validate_finite_point3(p, "aabb.point")?;
            if p[0] < min[0] {
                min[0] = p[0];
            }
            if p[1] < min[1] {
                min[1] = p[1];
            }
            if p[2] < min[2] {
                min[2] = p[2];
            }
            if p[0] > max[0] {
                max[0] = p[0];
            }
            if p[1] > max[1] {
                max[1] = p[1];
            }
            if p[2] > max[2] {
                max[2] = p[2];
            }
        }
        Ok(Self { min, max })
    }

    /// Returns `true` if `self` and `other` overlap on all three axes (inclusive).
    #[must_use]
    pub fn intersects(&self, other: &Self) -> bool {
        self.min[0] <= other.max[0]
            && self.max[0] >= other.min[0]
            && self.min[1] <= other.max[1]
            && self.max[1] >= other.min[1]
            && self.min[2] <= other.max[2]
            && self.max[2] >= other.min[2]
    }

    /// Returns the smallest [`Aabb3`] enclosing both `self` and `other`.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        Self {
            min: [
                min_f64(self.min[0], other.min[0]),
                min_f64(self.min[1], other.min[1]),
                min_f64(self.min[2], other.min[2]),
            ],
            max: [
                max_f64(self.max[0], other.max[0]),
                max_f64(self.max[1], other.max[1]),
                max_f64(self.max[2], other.max[2]),
            ],
        }
    }

    /// Returns `[dx, dy, dz]` side lengths of the bounding box.
    #[must_use]
    pub fn extent(&self) -> [f64; 3] {
        [
            self.max[0] - self.min[0],
            self.max[1] - self.min[1],
            self.max[2] - self.min[2],
        ]
    }

    /// Returns the Euclidean diagonal length of this bounding box.
    #[must_use]
    pub fn diagonal(&self) -> f64 {
        let [dx, dy, dz] = self.extent();
        let sum_sq = dx * dx + dy * dy + dz * dz;
        if sum_sq.is_finite() {
            sqrt_f64(sum_sq)
        } else {
            // Avoid overflow for very large coordinates by scaling by max extent.
            let m = max_f64(abs_f64(dx), max_f64(abs_f64(dy), abs_f64(dz)));
            if m == 0.0 || !m.is_finite() {
                return m;
            }
            let sx = dx / m;
            let sy = dy / m;
            let sz = dz / m;
            m * sqrt_f64(sx * sx + sy * sy + sz * sz)
        }
    }

    /// Returns the midpoint `[cx, cy, cz]` computed without overflow on large coordinates.
    #[must_use]
    pub fn centroid(&self) -> [f64; 3] {
        [
            self.min[0] + (self.max[0] - self.min[0]) * 0.5,
            self.min[1] + (self.max[1] - self.min[1]) * 0.5,
            self.min[2] + (self.max[2] - self.min[2]) * 0.5,
        ]
    }
}

/// Common per-entity properties plus sparse optional overrides.
///
/// Optional overrides (`None` for default ByLayer behavior) are stored in sparse sidecar
/// columns during tile encoding so they incur zero per-entity bytes when unset.
#[derive(Debug, Clone, PartialEq)]
pub struct CommonProps {
    /// Persistent nonzero entity identifier.
    pub entity_id: EntityId,
    /// Painter's draw order (`ACAD_SORTENTS`).
    pub draw_order: u32,
    /// Owning layer identifier.
    pub layer_id: LayerId,
    /// Bitflags (`ENTITY_FLAG_VISIBLE`, `ENTITY_FLAG_BY_LAYER`, `ENTITY_FLAG_BY_BLOCK`).
    pub flags: u16,
    /// Sparse per-entity color override (`None` = inherit ByLayer).
    pub color: Option<Color>,
    /// Sparse per-entity linetype override (`None` = inherit ByLayer).
    pub linetype_id: Option<LinetypeId>,
    /// Sparse per-entity lineweight override (`None` = inherit ByLayer).
    pub lineweight: Option<i16>,
    /// Sparse per-entity linetype scale override (`None` = default `1.0`).
    pub ltscale: Option<f64>,
    /// Sparse per-entity transparency override (`0..=255`, `None` = opaque / ByLayer).
    pub transparency: Option<u8>,
}

impl CommonProps {
    /// Creates default visible ByLayer [`CommonProps`] with all sparse overrides unset.
    #[must_use]
    pub const fn new(entity_id: EntityId, draw_order: u32, layer_id: LayerId) -> Self {
        Self {
            entity_id,
            draw_order,
            layer_id,
            flags: ENTITY_FLAG_VISIBLE | ENTITY_FLAG_BY_LAYER,
            color: None,
            linetype_id: None,
            lineweight: None,
            ltscale: None,
            transparency: None,
        }
    }

    /// Validates common property invariants.
    pub fn validate(&self) -> Result<()> {
        let _ = EntityId::new(self.entity_id.0)?;
        if let Some(ltscale) = self.ltscale {
            validate_finite_f64(ltscale, "common.ltscale")?;
            if ltscale <= 0.0 {
                return Err(Error::InvalidData("common.ltscale must be > 0"));
            }
        }
        Ok(())
    }
}

/// Wire tag identifying one of the 12 core v0.1 entity kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityKind {
    /// 2D lightweight polyline (`1`).
    LwPolyline,
    /// 2D planar hatch (`2`).
    Hatch,
    /// 3D point (`3`).
    Point,
    /// 3D line segment (`4`).
    Line,
    /// 3D circle (`5`).
    Circle,
    /// 3D circular arc (`6`).
    Arc,
    /// 3D ellipse (`7`).
    Ellipse,
    /// 3D polyline (`8`).
    Polyline3d,
    /// 3D NURBS/B-spline (`9`).
    Spline,
    /// Single-line text (`10`).
    Text,
    /// Multi-line text (`11`).
    MText,
    /// Block insertion / MINSERT (`12`).
    BlockInsert,
}

impl EntityKind {
    /// Converts this [`EntityKind`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::LwPolyline => 1,
            Self::Hatch => 2,
            Self::Point => 3,
            Self::Line => 4,
            Self::Circle => 5,
            Self::Arc => 6,
            Self::Ellipse => 7,
            Self::Polyline3d => 8,
            Self::Spline => 9,
            Self::Text => 10,
            Self::MText => 11,
            Self::BlockInsert => 12,
        }
    }

    /// Decodes a wire `u8` tag into an [`EntityKind`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::LwPolyline),
            2 => Ok(Self::Hatch),
            3 => Ok(Self::Point),
            4 => Ok(Self::Line),
            5 => Ok(Self::Circle),
            6 => Ok(Self::Arc),
            7 => Ok(Self::Ellipse),
            8 => Ok(Self::Polyline3d),
            9 => Ok(Self::Spline),
            10 => Ok(Self::Text),
            11 => Ok(Self::MText),
            12 => Ok(Self::BlockInsert),
            _ => Err(Error::InvalidData("unknown entity kind tag")),
        }
    }
}

/// Single 2D boundary loop belonging to a [`EntityGeometry::Hatch`].
#[derive(Debug, Clone, PartialEq)]
pub struct HatchLoop {
    /// Planar `(x, y)` boundary vertices.
    pub vertices: Vec<[f64; 2]>,
    /// Sparse `(vertex_index, bulge)` arc bulges.
    pub bulges: Vec<(u32, f64)>,
}

/// Geometry payload for all 12 core CADF v0.1 entity kinds.
#[derive(Debug, Clone, PartialEq)]
pub enum EntityGeometry {
    /// 2D planar lightweight polyline stored in 2D `(x, y)` SoA columns + scalar `elevation`.
    LwPolyline {
        /// Planar `(x, y)` vertices.
        vertices: Vec<[f64; 2]>,
        /// Sparse `(vertex_index, bulge)` values.
        bulges: Vec<(u32, f64)>,
        /// Sparse `(vertex_index, start_width, end_width)` values.
        widths: Vec<(u32, f64, f64)>,
        /// Whether the polyline closes from last vertex back to first.
        closed: bool,
        /// Planar Z elevation in OCS.
        elevation: f64,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// 2D planar hatch stored in 2D `(x, y)` SoA columns + scalar `elevation`.
    Hatch {
        /// Closed boundary loops.
        loops: Vec<HatchLoop>,
        /// Interned hatch pattern name.
        pattern_name: StringId,
        /// Whether this hatch is a solid fill.
        solid: bool,
        /// Pattern rotation angle in radians.
        angle: f64,
        /// Pattern scale factor.
        scale: f64,
        /// Planar Z elevation in OCS.
        elevation: f64,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// 3D point entity.
    Point([f64; 3]),
    /// 3D line segment.
    Line {
        /// Start point `[x, y, z]`.
        start: [f64; 3],
        /// End point `[x, y, z]`.
        end: [f64; 3],
    },
    /// 3D circle.
    Circle {
        /// Center point `[x, y, z]`.
        center: [f64; 3],
        /// Circle radius (`>= 0.0`).
        radius: f64,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// 3D circular arc.
    Arc {
        /// Center point `[x, y, z]`.
        center: [f64; 3],
        /// Arc radius (`>= 0.0`).
        radius: f64,
        /// Start angle in radians CCW.
        start_angle: f64,
        /// End angle in radians CCW.
        end_angle: f64,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// 3D ellipse.
    Ellipse {
        /// Center point `[x, y, z]`.
        center: [f64; 3],
        /// Major axis vector relative to center.
        major_axis: [f64; 3],
        /// Ratio of minor axis length to major axis length (`>= 0.0`).
        minor_ratio: f64,
        /// Start parameter in radians.
        start_param: f64,
        /// End parameter in radians.
        end_param: f64,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// 3D polyline.
    Polyline3d {
        /// 3D vertices `[x, y, z]`.
        vertices: Vec<[f64; 3]>,
        /// Whether the polyline is closed.
        closed: bool,
    },
    /// 3D NURBS/B-spline with degree capped at [`MAX_SPLINE_DEGREE`].
    Spline {
        /// Polynomial degree (`1..=64`).
        degree: u16,
        /// Knot vector.
        knots: Vec<f64>,
        /// 3D control points.
        control_points: Vec<[f64; 3]>,
        /// Optional rational weights (empty for non-rational, or same length as `control_points`).
        weights: Vec<f64>,
        /// Whether the spline is closed/periodic.
        closed: bool,
    },
    /// Single-line text annotation.
    Text {
        /// Primary insertion point.
        position: [f64; 3],
        /// Optional secondary alignment point.
        align_point: Option<[f64; 3]>,
        /// Text height (`>= 0.0`).
        height: f64,
        /// Rotation angle in radians.
        rotation: f64,
        /// Interned text string.
        text: StringId,
        /// Referenced text style.
        style_id: TextStyleId,
        /// Horizontal alignment code.
        h_align: u8,
        /// Vertical alignment code.
        v_align: u8,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// Multi-line text annotation.
    MText {
        /// Insertion point.
        position: [f64; 3],
        /// Reference column width (`>= 0.0`).
        width: f64,
        /// Nominal text height (`>= 0.0`).
        height: f64,
        /// Rotation angle in radians.
        rotation: f64,
        /// Interned text string.
        text: StringId,
        /// Referenced text style.
        style_id: TextStyleId,
        /// Attachment point code.
        attachment: u8,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
    /// Block insertion / rectangular array (`MINSERT`).
    BlockInsert {
        /// Referenced block definition.
        block_id: BlockId,
        /// Insertion point.
        position: [f64; 3],
        /// Non-uniform scale factors `[sx, sy, sz]`.
        scale: [f64; 3],
        /// Rotation angle in radians.
        rotation: f64,
        /// Array row count (`>= 1` for single insert).
        rows: u16,
        /// Array column count (`>= 1` for single insert).
        cols: u16,
        /// Row spacing distance.
        row_spacing: f64,
        /// Column spacing distance.
        col_spacing: f64,
        /// Sparse extrusion normal (`None` represents default `(0, 0, 1)`).
        extrusion: Option<[f64; 3]>,
    },
}

impl EntityGeometry {
    /// Returns the [`EntityKind`] discriminant for this geometry.
    #[must_use]
    pub const fn kind(&self) -> EntityKind {
        match self {
            Self::LwPolyline { .. } => EntityKind::LwPolyline,
            Self::Hatch { .. } => EntityKind::Hatch,
            Self::Point(_) => EntityKind::Point,
            Self::Line { .. } => EntityKind::Line,
            Self::Circle { .. } => EntityKind::Circle,
            Self::Arc { .. } => EntityKind::Arc,
            Self::Ellipse { .. } => EntityKind::Ellipse,
            Self::Polyline3d { .. } => EntityKind::Polyline3d,
            Self::Spline { .. } => EntityKind::Spline,
            Self::Text { .. } => EntityKind::Text,
            Self::MText { .. } => EntityKind::MText,
            Self::BlockInsert { .. } => EntityKind::BlockInsert,
        }
    }

    /// Returns the normalized sparse extrusion normal (`None` if default `(0, 0, 1)`).
    #[must_use]
    pub fn extrusion(&self) -> Option<[f64; 3]> {
        let raw = match self {
            Self::LwPolyline { extrusion, .. }
            | Self::Hatch { extrusion, .. }
            | Self::Circle { extrusion, .. }
            | Self::Arc { extrusion, .. }
            | Self::Ellipse { extrusion, .. }
            | Self::Text { extrusion, .. }
            | Self::MText { extrusion, .. }
            | Self::BlockInsert { extrusion, .. } => *extrusion,
            Self::Point(_) | Self::Line { .. } | Self::Polyline3d { .. } | Self::Spline { .. } => {
                None
            }
        };
        normalize_extrusion(raw)
    }

    /// Validates all numeric finiteness and structural invariants of this geometry.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::LwPolyline {
                vertices,
                bulges,
                widths,
                elevation,
                extrusion,
                ..
            } => {
                if vertices.is_empty() {
                    return Err(Error::InvalidData("lwpolyline must have >= 1 vertex"));
                }
                for &v in vertices {
                    validate_finite_point2(v, "lwpolyline.vertex")?;
                }
                validate_finite_f64(*elevation, "lwpolyline.elevation")?;
                validate_sparse_extrusion(*extrusion)?;
                for &(idx, bulge) in bulges {
                    if (idx as usize) >= vertices.len() {
                        return Err(Error::InvalidData("lwpolyline bulge index out of bounds"));
                    }
                    validate_finite_f64(bulge, "lwpolyline.bulge")?;
                }
                for &(idx, sw, ew) in widths {
                    if (idx as usize) >= vertices.len() {
                        return Err(Error::InvalidData("lwpolyline width index out of bounds"));
                    }
                    validate_finite_f64(sw, "lwpolyline.start_width")?;
                    validate_finite_f64(ew, "lwpolyline.end_width")?;
                    if sw < 0.0 || ew < 0.0 {
                        return Err(Error::InvalidData("lwpolyline width must be >= 0"));
                    }
                }
            }
            Self::Hatch {
                loops,
                angle,
                scale,
                elevation,
                extrusion,
                ..
            } => {
                if loops.is_empty() {
                    return Err(Error::InvalidData("hatch must have >= 1 loop"));
                }
                if loops.len() > MAX_HATCH_LOOPS {
                    return Err(Error::BudgetExceeded {
                        resource: "hatch_loops",
                        limit: MAX_HATCH_LOOPS as u64,
                        requested: loops.len() as u64,
                    });
                }
                for l in loops {
                    if l.vertices.is_empty() {
                        return Err(Error::InvalidData("hatch loop must have >= 1 vertex"));
                    }
                    for &v in &l.vertices {
                        validate_finite_point2(v, "hatch.vertex")?;
                    }
                    for &(idx, bulge) in &l.bulges {
                        if (idx as usize) >= l.vertices.len() {
                            return Err(Error::InvalidData("hatch bulge index out of bounds"));
                        }
                        validate_finite_f64(bulge, "hatch.bulge")?;
                    }
                }
                validate_finite_f64(*angle, "hatch.angle")?;
                validate_finite_f64(*scale, "hatch.scale")?;
                validate_finite_f64(*elevation, "hatch.elevation")?;
                validate_sparse_extrusion(*extrusion)?;
            }
            Self::Point(p) => {
                validate_finite_point3(*p, "point.coords")?;
            }
            Self::Line { start, end } => {
                validate_finite_point3(*start, "line.start")?;
                validate_finite_point3(*end, "line.end")?;
            }
            Self::Circle {
                center,
                radius,
                extrusion,
            } => {
                validate_finite_point3(*center, "circle.center")?;
                validate_finite_f64(*radius, "circle.radius")?;
                if *radius < 0.0 {
                    return Err(Error::InvalidData("circle.radius must be >= 0"));
                }
                validate_sparse_extrusion(*extrusion)?;
            }
            Self::Arc {
                center,
                radius,
                start_angle,
                end_angle,
                extrusion,
            } => {
                validate_finite_point3(*center, "arc.center")?;
                validate_finite_f64(*radius, "arc.radius")?;
                if *radius < 0.0 {
                    return Err(Error::InvalidData("arc.radius must be >= 0"));
                }
                validate_finite_f64(*start_angle, "arc.start_angle")?;
                validate_finite_f64(*end_angle, "arc.end_angle")?;
                validate_sparse_extrusion(*extrusion)?;
            }
            Self::Ellipse {
                center,
                major_axis,
                minor_ratio,
                start_param,
                end_param,
                extrusion,
            } => {
                validate_finite_point3(*center, "ellipse.center")?;
                validate_finite_point3(*major_axis, "ellipse.major_axis")?;
                validate_finite_f64(*minor_ratio, "ellipse.minor_ratio")?;
                if *minor_ratio < 0.0 {
                    return Err(Error::InvalidData("ellipse.minor_ratio must be >= 0"));
                }
                validate_finite_f64(*start_param, "ellipse.start_param")?;
                validate_finite_f64(*end_param, "ellipse.end_param")?;
                validate_sparse_extrusion(*extrusion)?;
            }
            Self::Polyline3d { vertices, .. } => {
                if vertices.is_empty() {
                    return Err(Error::InvalidData("polyline3d must have >= 1 vertex"));
                }
                for &v in vertices {
                    validate_finite_point3(v, "polyline3d.vertex")?;
                }
            }
            Self::Spline {
                degree,
                knots,
                control_points,
                weights,
                ..
            } => {
                if *degree == 0 || *degree > MAX_SPLINE_DEGREE {
                    return Err(Error::InvalidData("spline degree out of range 1..=64"));
                }
                if control_points.is_empty() {
                    return Err(Error::InvalidData("spline must have >= 1 control point"));
                }
                if knots.len() > MAX_SPLINE_KNOTS {
                    return Err(Error::BudgetExceeded {
                        resource: "spline_knots",
                        limit: MAX_SPLINE_KNOTS as u64,
                        requested: knots.len() as u64,
                    });
                }
                for &k in knots {
                    validate_finite_f64(k, "spline.knot")?;
                }
                for &cp in control_points {
                    validate_finite_point3(cp, "spline.control_point")?;
                }
                if !weights.is_empty() && weights.len() != control_points.len() {
                    return Err(Error::InvalidData(
                        "spline weights length must be 0 or match control_points",
                    ));
                }
                for &w in weights {
                    validate_finite_f64(w, "spline.weight")?;
                    if w <= 0.0 {
                        return Err(Error::InvalidData("spline weight must be > 0"));
                    }
                }
            }
            Self::Text {
                position,
                align_point,
                height,
                rotation,
                extrusion,
                ..
            } => {
                validate_finite_point3(*position, "text.position")?;
                if let Some(ap) = align_point {
                    validate_finite_point3(*ap, "text.align_point")?;
                }
                validate_finite_f64(*height, "text.height")?;
                if *height < 0.0 {
                    return Err(Error::InvalidData("text.height must be >= 0"));
                }
                validate_finite_f64(*rotation, "text.rotation")?;
                validate_sparse_extrusion(*extrusion)?;
            }
            Self::MText {
                position,
                width,
                height,
                rotation,
                extrusion,
                ..
            } => {
                validate_finite_point3(*position, "mtext.position")?;
                validate_finite_f64(*width, "mtext.width")?;
                validate_finite_f64(*height, "mtext.height")?;
                if *width < 0.0 || *height < 0.0 {
                    return Err(Error::InvalidData("mtext width/height must be >= 0"));
                }
                validate_finite_f64(*rotation, "mtext.rotation")?;
                validate_sparse_extrusion(*extrusion)?;
            }
            Self::BlockInsert {
                position,
                scale,
                rotation,
                row_spacing,
                col_spacing,
                extrusion,
                ..
            } => {
                validate_finite_point3(*position, "block_insert.position")?;
                validate_finite_point3(*scale, "block_insert.scale")?;
                validate_finite_f64(*rotation, "block_insert.rotation")?;
                validate_finite_f64(*row_spacing, "block_insert.row_spacing")?;
                validate_finite_f64(*col_spacing, "block_insert.col_spacing")?;
                validate_sparse_extrusion(*extrusion)?;
            }
        }
        Ok(())
    }

    /// Computes a sound conservative 3D world [`Aabb3`] enclosing this geometry.
    ///
    /// Includes exact analytical 2D bulge arc bounds for [`EntityGeometry::LwPolyline`] and
    /// [`EntityGeometry::Hatch`]. For [`EntityGeometry::BlockInsert`] and [`EntityGeometry::Text`],
    /// table and string pool context is not available here, so conservative local fallbacks are
    /// used; callers with [`CoreTables`] and [`StringPool`] access should call
    /// [`EntityGeometry::aabb_with_context`].
    pub fn aabb(&self) -> Result<Aabb3> {
        self.validate()?;
        match self {
            Self::LwPolyline {
                vertices,
                bulges,
                closed,
                elevation,
                extrusion,
                ..
            } => planar_polyline_aabb(vertices, bulges, *closed, *elevation, *extrusion),
            Self::Hatch {
                loops,
                elevation,
                extrusion,
                ..
            } => planar_hatch_aabb(loops, *elevation, *extrusion),
            Self::Point(p) => Aabb3::from_point(*p),
            Self::Line { start, end } => Aabb3::from_points(&[*start, *end]),
            Self::Circle {
                center,
                radius,
                extrusion,
            }
            | Self::Arc {
                center,
                radius,
                extrusion,
                ..
            } => {
                let r = *radius;
                if normalize_extrusion(*extrusion).is_none() {
                    Aabb3::new(
                        [center[0] - r, center[1] - r, center[2]],
                        [center[0] + r, center[1] + r, center[2]],
                    )
                } else {
                    Aabb3::new(
                        [center[0] - r, center[1] - r, center[2] - r],
                        [center[0] + r, center[1] + r, center[2] + r],
                    )
                }
            }
            Self::Ellipse {
                center,
                major_axis,
                minor_ratio,
                ..
            } => {
                let major_len = sqrt_f64(
                    major_axis[0] * major_axis[0]
                        + major_axis[1] * major_axis[1]
                        + major_axis[2] * major_axis[2],
                );
                let bound = major_len * max_f64(1.0, *minor_ratio);
                Aabb3::new(
                    [center[0] - bound, center[1] - bound, center[2] - bound],
                    [center[0] + bound, center[1] + bound, center[2] + bound],
                )
            }
            Self::Polyline3d { vertices, .. } => Aabb3::from_points(vertices),
            Self::Spline { control_points, .. } => Aabb3::from_points(control_points),
            Self::Text {
                position,
                align_point,
                height,
                ..
            } => {
                let mut aabb = Aabb3::new(
                    [position[0], position[1], position[2]],
                    [position[0] + *height, position[1] + *height, position[2]],
                )?;
                if let Some(ap) = align_point {
                    aabb = aabb.union(&Aabb3::from_point(*ap)?);
                }
                Ok(aabb)
            }
            Self::MText {
                position,
                width,
                height,
                ..
            } => {
                let span = max_f64(*width, *height);
                Aabb3::new(
                    [position[0] - span, position[1] - span, position[2]],
                    [position[0] + span, position[1] + span, position[2]],
                )
            }
            Self::BlockInsert {
                position,
                rows,
                cols,
                row_spacing,
                col_spacing,
                extrusion,
                ..
            } => {
                let r_span = abs_f64(f64::from(rows.saturating_sub(1)) * *row_spacing);
                let c_span = abs_f64(f64::from(cols.saturating_sub(1)) * *col_spacing);
                let span = hypot_f64(r_span, c_span);
                let z_span = if normalize_extrusion(*extrusion).is_some() {
                    span
                } else {
                    0.0
                };
                Aabb3::new(
                    [position[0] - span, position[1] - span, position[2] - z_span],
                    [position[0] + span, position[1] + span, position[2] + z_span],
                )
            }
        }
    }

    /// Computes a sound 3D world [`Aabb3`] enclosing this geometry using [`CoreTables`] and
    /// [`StringPool`] context for [`EntityGeometry::BlockInsert`] and [`EntityGeometry::Text`].
    ///
    /// - For [`EntityGeometry::BlockInsert`], resolves [`crate::tables::BlockDefinition`] from
    ///   `tables.blocks`, transforms `local_aabb` relative to `base_point` by `scale`, `rotation`,
    ///   OCS `extrusion`, and `position`, and expands across all MINSERT `(rows, cols)` instances.
    ///   Falls back conservatively to [`EntityGeometry::aabb`] if `block_id` is absent.
    /// - For [`EntityGeometry::Text`], resolves string length from `strings` and optional
    ///   `width_factor` from `tables.text_styles`, computes a conservative rotated text extent box,
    ///   applies OCS `extrusion` if non-default, and unions with `align_point` when present.
    /// - All other variants (including exact bulged [`EntityGeometry::LwPolyline`] and
    ///   [`EntityGeometry::Hatch`]) delegate to [`EntityGeometry::aabb`].
    pub fn aabb_with_context(&self, tables: &CoreTables, strings: &StringPool) -> Result<Aabb3> {
        self.validate()?;
        match self {
            Self::BlockInsert {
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
                let Some(block) = tables.blocks.iter().find(|b| b.id == *block_id) else {
                    return self.aabb();
                };
                block.local_aabb.validate()?;
                validate_finite_point3(block.base_point, "block.base_point")?;

                let lmin = [
                    block.local_aabb.min[0] - block.base_point[0],
                    block.local_aabb.min[1] - block.base_point[1],
                    block.local_aabb.min[2] - block.base_point[2],
                ];
                let lmax = [
                    block.local_aabb.max[0] - block.base_point[0],
                    block.local_aabb.max[1] - block.base_point[1],
                    block.local_aabb.max[2] - block.base_point[2],
                ];

                let sx0 = lmin[0] * scale[0];
                let sx1 = lmax[0] * scale[0];
                let sy0 = lmin[1] * scale[1];
                let sy1 = lmax[1] * scale[1];
                let sz0 = lmin[2] * scale[2];
                let sz1 = lmax[2] * scale[2];

                let xs = [min_f64(sx0, sx1), max_f64(sx0, sx1)];
                let ys = [min_f64(sy0, sy1), max_f64(sy0, sy1)];
                let zs = [min_f64(sz0, sz1), max_f64(sz0, sz1)];

                let (sin_r, cos_r) = sin_cos_f64(*rotation);
                let basis = normalize_extrusion(*extrusion).map(arbitrary_axis_basis);

                let max_col = f64::from(cols.saturating_sub(1));
                let max_row = f64::from(rows.saturating_sub(1));
                let grid_corners = [
                    (0.0, 0.0),
                    (max_col * *col_spacing, 0.0),
                    (0.0, max_row * *row_spacing),
                    (max_col * *col_spacing, max_row * *row_spacing),
                ];

                let mut points = [[0.0_f64; 3]; 32];
                let mut idx = 0usize;
                for &(ox_local, oy_local) in &grid_corners {
                    let ox = ox_local * cos_r - oy_local * sin_r;
                    let oy = ox_local * sin_r + oy_local * cos_r;
                    for &lx in &xs {
                        for &ly in &ys {
                            let rx = lx * cos_r - ly * sin_r + ox;
                            let ry = lx * sin_r + ly * cos_r + oy;
                            for &lz in &zs {
                                let offset = match basis {
                                    Some((ax, ay, az)) => ocs_to_wcs([rx, ry, lz], ax, ay, az),
                                    None => [rx, ry, lz],
                                };
                                points[idx] = [
                                    position[0] + offset[0],
                                    position[1] + offset[1],
                                    position[2] + offset[2],
                                ];
                                idx += 1;
                            }
                        }
                    }
                }
                Aabb3::from_points(&points)
            }
            Self::Text {
                position,
                align_point,
                height,
                rotation,
                text,
                style_id,
                extrusion,
                ..
            } => {
                let char_count = strings.get(*text).map_or(1usize, |s| s.chars().count());
                let style = tables.text_styles.iter().find(|s| s.id == *style_id);
                let width_factor = style.map_or(1.0, |s| {
                    if s.width_factor.is_finite() {
                        s.width_factor
                    } else {
                        1.0
                    }
                });
                let fixed_height = style.map_or(0.0, |s| {
                    if s.fixed_height.is_finite() && s.fixed_height > 0.0 {
                        s.fixed_height
                    } else {
                        0.0
                    }
                });
                let eff_height = if *height > 0.0 { *height } else { fixed_height };
                let est_width = max_f64(1.0, char_count as f64)
                    * eff_height
                    * max_f64(1.0, abs_f64(width_factor))
                    * 1.25;
                let y_min = -0.35 * eff_height;
                let y_max = 1.25 * eff_height;
                let local_corners = [
                    [0.0, y_min],
                    [est_width, y_min],
                    [est_width, y_max],
                    [0.0, y_max],
                ];

                let (sin_r, cos_r) = sin_cos_f64(*rotation);
                let basis = normalize_extrusion(*extrusion).map(arbitrary_axis_basis);
                let mut world_corners = [[0.0_f64; 3]; 4];
                for (i, &[lx, ly]) in local_corners.iter().enumerate() {
                    let rx = lx * cos_r - ly * sin_r;
                    let ry = lx * sin_r + ly * cos_r;
                    let offset = match basis {
                        Some((ax, ay, az)) => ocs_to_wcs([rx, ry, 0.0], ax, ay, az),
                        None => [rx, ry, 0.0],
                    };
                    world_corners[i] = [
                        position[0] + offset[0],
                        position[1] + offset[1],
                        position[2] + offset[2],
                    ];
                }

                let mut aabb = Aabb3::from_points(&world_corners)?;
                if let Some(ap) = align_point {
                    aabb = aabb.union(&Aabb3::from_point(*ap)?);
                }
                Ok(aabb)
            }
            _ => self.aabb(),
        }
    }
}

/// Complete CADF v0.1 entity combining common properties and geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct Entity {
    /// Common entity identity, layer, draw order, and sparse overrides.
    pub common: CommonProps,
    /// Strongly-typed geometry payload.
    pub geometry: EntityGeometry,
}

impl Entity {
    /// Validates both [`CommonProps`] and [`EntityGeometry`].
    pub fn validate(&self) -> Result<()> {
        self.common.validate()?;
        self.geometry.validate()
    }

    /// Computes a sound conservative 3D world [`Aabb3`] for this entity without table/string context.
    ///
    /// Callers with [`CoreTables`] and [`StringPool`] access should prefer
    /// [`Entity::aabb_with_context`] so [`EntityGeometry::BlockInsert`] and
    /// [`EntityGeometry::Text`] bounds reflect block definitions and text strings.
    pub fn aabb(&self) -> Result<Aabb3> {
        self.common.validate()?;
        self.geometry.aabb()
    }

    /// Computes a sound 3D world [`Aabb3`] for this entity using [`CoreTables`] and [`StringPool`].
    pub fn aabb_with_context(&self, tables: &CoreTables, strings: &StringPool) -> Result<Aabb3> {
        self.common.validate()?;
        self.geometry.aabb_with_context(tables, strings)
    }
}

/// Computes the canonical `xxHash3-64` geometry + transform fingerprint for an [`Entity`].
///
/// Used by extension bindings (Slice 1.4) to deterministically detect geometry drift across
/// editors while ignoring non-geometric metadata such as `draw_order` or `layer_id`.
#[must_use]
pub fn canonical_geometry_fingerprint(entity: &Entity) -> u64 {
    let mut buf = Vec::new();
    buf.push(entity.geometry.kind().to_u8());

    if let Some(ext) = entity.geometry.extrusion() {
        buf.push(1);
        for v in ext {
            buf.extend_from_slice(&v.to_bits().to_le_bytes());
        }
    } else {
        buf.push(0);
    }

    match &entity.geometry {
        EntityGeometry::LwPolyline {
            vertices,
            bulges,
            widths,
            closed,
            elevation,
            ..
        } => {
            buf.push(u8::from(*closed));
            buf.extend_from_slice(&elevation.to_bits().to_le_bytes());
            buf.extend_from_slice(&(vertices.len() as u64).to_le_bytes());
            for &[x, y] in vertices {
                buf.extend_from_slice(&x.to_bits().to_le_bytes());
                buf.extend_from_slice(&y.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&(bulges.len() as u64).to_le_bytes());
            for &(idx, b) in bulges {
                buf.extend_from_slice(&idx.to_le_bytes());
                buf.extend_from_slice(&b.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&(widths.len() as u64).to_le_bytes());
            for &(idx, sw, ew) in widths {
                buf.extend_from_slice(&idx.to_le_bytes());
                buf.extend_from_slice(&sw.to_bits().to_le_bytes());
                buf.extend_from_slice(&ew.to_bits().to_le_bytes());
            }
        }
        EntityGeometry::Hatch {
            loops,
            pattern_name,
            solid,
            angle,
            scale,
            elevation,
            ..
        } => {
            buf.extend_from_slice(&pattern_name.0.to_le_bytes());
            buf.push(u8::from(*solid));
            buf.extend_from_slice(&angle.to_bits().to_le_bytes());
            buf.extend_from_slice(&scale.to_bits().to_le_bytes());
            buf.extend_from_slice(&elevation.to_bits().to_le_bytes());
            buf.extend_from_slice(&(loops.len() as u64).to_le_bytes());
            for l in loops {
                buf.extend_from_slice(&(l.vertices.len() as u64).to_le_bytes());
                for &[x, y] in &l.vertices {
                    buf.extend_from_slice(&x.to_bits().to_le_bytes());
                    buf.extend_from_slice(&y.to_bits().to_le_bytes());
                }
                buf.extend_from_slice(&(l.bulges.len() as u64).to_le_bytes());
                for &(idx, b) in &l.bulges {
                    buf.extend_from_slice(&idx.to_le_bytes());
                    buf.extend_from_slice(&b.to_bits().to_le_bytes());
                }
            }
        }
        EntityGeometry::Point(p) => {
            for v in p {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }
        EntityGeometry::Line { start, end } => {
            for v in start {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            for v in end {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
        }
        EntityGeometry::Circle { center, radius, .. } => {
            for v in center {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&radius.to_bits().to_le_bytes());
        }
        EntityGeometry::Arc {
            center,
            radius,
            start_angle,
            end_angle,
            ..
        } => {
            for v in center {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&radius.to_bits().to_le_bytes());
            buf.extend_from_slice(&start_angle.to_bits().to_le_bytes());
            buf.extend_from_slice(&end_angle.to_bits().to_le_bytes());
        }
        EntityGeometry::Ellipse {
            center,
            major_axis,
            minor_ratio,
            start_param,
            end_param,
            ..
        } => {
            for v in center {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            for v in major_axis {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&minor_ratio.to_bits().to_le_bytes());
            buf.extend_from_slice(&start_param.to_bits().to_le_bytes());
            buf.extend_from_slice(&end_param.to_bits().to_le_bytes());
        }
        EntityGeometry::Polyline3d { vertices, closed } => {
            buf.push(u8::from(*closed));
            buf.extend_from_slice(&(vertices.len() as u64).to_le_bytes());
            for &[x, y, z] in vertices {
                buf.extend_from_slice(&x.to_bits().to_le_bytes());
                buf.extend_from_slice(&y.to_bits().to_le_bytes());
                buf.extend_from_slice(&z.to_bits().to_le_bytes());
            }
        }
        EntityGeometry::Spline {
            degree,
            knots,
            control_points,
            weights,
            closed,
        } => {
            buf.extend_from_slice(&degree.to_le_bytes());
            buf.push(u8::from(*closed));
            buf.extend_from_slice(&(knots.len() as u64).to_le_bytes());
            for &k in knots {
                buf.extend_from_slice(&k.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&(control_points.len() as u64).to_le_bytes());
            for &[x, y, z] in control_points {
                buf.extend_from_slice(&x.to_bits().to_le_bytes());
                buf.extend_from_slice(&y.to_bits().to_le_bytes());
                buf.extend_from_slice(&z.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&(weights.len() as u64).to_le_bytes());
            for &w in weights {
                buf.extend_from_slice(&w.to_bits().to_le_bytes());
            }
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
            ..
        } => {
            for v in position {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            if let Some(ap) = align_point {
                buf.push(1);
                for v in ap {
                    buf.extend_from_slice(&v.to_bits().to_le_bytes());
                }
            } else {
                buf.push(0);
            }
            buf.extend_from_slice(&height.to_bits().to_le_bytes());
            buf.extend_from_slice(&rotation.to_bits().to_le_bytes());
            buf.extend_from_slice(&text.0.to_le_bytes());
            buf.extend_from_slice(&style_id.0.to_le_bytes());
            buf.push(*h_align);
            buf.push(*v_align);
        }
        EntityGeometry::MText {
            position,
            width,
            height,
            rotation,
            text,
            style_id,
            attachment,
            ..
        } => {
            for v in position {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&width.to_bits().to_le_bytes());
            buf.extend_from_slice(&height.to_bits().to_le_bytes());
            buf.extend_from_slice(&rotation.to_bits().to_le_bytes());
            buf.extend_from_slice(&text.0.to_le_bytes());
            buf.extend_from_slice(&style_id.0.to_le_bytes());
            buf.push(*attachment);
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
            ..
        } => {
            buf.extend_from_slice(&block_id.0.to_le_bytes());
            for v in position {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            for v in scale {
                buf.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            buf.extend_from_slice(&rotation.to_bits().to_le_bytes());
            buf.extend_from_slice(&rows.to_le_bytes());
            buf.extend_from_slice(&cols.to_le_bytes());
            buf.extend_from_slice(&row_spacing.to_bits().to_le_bytes());
            buf.extend_from_slice(&col_spacing.to_bits().to_le_bytes());
        }
    }

    xxh3_64(&buf)
}

/// Encodes a slice of [`Entity`] records into CADF v0.1 SoA tile binary format.
///
/// Coordinates are grouped into contiguous `f64` arrays:
/// - 2D planar pool (`xs_2d`, `ys_2d`) for `LwPolyline` and `Hatch` (zero `z` overhead)
/// - 3D pool (`xs_3d`, `ys_3d`, `zs_3d`) for 3D entities
/// - Sparse sidecar columns for optional overrides and non-default extrusions
pub fn encode_tile_entities(entities: &[Entity]) -> Result<Vec<u8>> {
    encode_tile_entities_borrowed(entities)
}

pub(crate) fn encode_tile_entity_refs(entities: &[&Entity]) -> Result<Vec<u8>> {
    encode_tile_entities_borrowed(entities)
}

fn encode_tile_entities_borrowed<T: core::borrow::Borrow<Entity>>(
    entities: &[T],
) -> Result<Vec<u8>> {
    let entity_count = u32::try_from(entities.len())
        .map_err(|_| Error::InvalidData("tile entity count exceeds u32"))?;

    for item in entities {
        item.borrow().validate()?;
    }

    // Collect sparse common overrides and coordinate pools.
    let mut sparse_colors: Vec<(u32, Color)> = Vec::new();
    let mut sparse_linetypes: Vec<(u32, LinetypeId)> = Vec::new();
    let mut sparse_lineweights: Vec<(u32, i16)> = Vec::new();
    let mut sparse_ltscales: Vec<(u32, f64)> = Vec::new();
    let mut sparse_transparencies: Vec<(u32, u8)> = Vec::new();
    let mut sparse_extrusions: Vec<(u32, [f64; 3])> = Vec::new();

    let mut xs_2d: Vec<f64> = Vec::new();
    let mut ys_2d: Vec<f64> = Vec::new();
    let mut xs_3d: Vec<f64> = Vec::new();
    let mut ys_3d: Vec<f64> = Vec::new();
    let mut zs_3d: Vec<f64> = Vec::new();

    let mut descriptors: Vec<u8> = Vec::new();

    for (idx, item) in entities.iter().enumerate() {
        let entity = item.borrow();
        let idx_u32 = idx as u32;
        if let Some(c) = entity.common.color {
            sparse_colors.push((idx_u32, c));
        }
        if let Some(lt) = entity.common.linetype_id {
            sparse_linetypes.push((idx_u32, lt));
        }
        if let Some(lw) = entity.common.lineweight {
            sparse_lineweights.push((idx_u32, lw));
        }
        if let Some(ls) = entity.common.ltscale {
            sparse_ltscales.push((idx_u32, ls));
        }
        if let Some(tr) = entity.common.transparency {
            sparse_transparencies.push((idx_u32, tr));
        }
        if let Some(ext) = entity.geometry.extrusion() {
            sparse_extrusions.push((idx_u32, ext));
        }

        match &entity.geometry {
            EntityGeometry::LwPolyline {
                vertices,
                bulges,
                widths,
                closed,
                elevation,
                ..
            } => {
                push_u32(&mut descriptors, vertices.len())?;
                descriptors.push(u8::from(*closed));
                descriptors.extend_from_slice(&elevation.to_le_bytes());
                for &[x, y] in vertices {
                    xs_2d.push(x);
                    ys_2d.push(y);
                }
                push_u32(&mut descriptors, bulges.len())?;
                for &(v_idx, b) in bulges {
                    descriptors.extend_from_slice(&v_idx.to_le_bytes());
                    descriptors.extend_from_slice(&b.to_le_bytes());
                }
                push_u32(&mut descriptors, widths.len())?;
                for &(v_idx, sw, ew) in widths {
                    descriptors.extend_from_slice(&v_idx.to_le_bytes());
                    descriptors.extend_from_slice(&sw.to_le_bytes());
                    descriptors.extend_from_slice(&ew.to_le_bytes());
                }
            }
            EntityGeometry::Hatch {
                loops,
                pattern_name,
                solid,
                angle,
                scale,
                elevation,
                ..
            } => {
                push_u32(&mut descriptors, loops.len())?;
                for l in loops {
                    push_u32(&mut descriptors, l.vertices.len())?;
                    for &[x, y] in &l.vertices {
                        xs_2d.push(x);
                        ys_2d.push(y);
                    }
                    push_u32(&mut descriptors, l.bulges.len())?;
                    for &(v_idx, b) in &l.bulges {
                        descriptors.extend_from_slice(&v_idx.to_le_bytes());
                        descriptors.extend_from_slice(&b.to_le_bytes());
                    }
                }
                descriptors.extend_from_slice(&pattern_name.0.to_le_bytes());
                descriptors.push(u8::from(*solid));
                descriptors.extend_from_slice(&angle.to_le_bytes());
                descriptors.extend_from_slice(&scale.to_le_bytes());
                descriptors.extend_from_slice(&elevation.to_le_bytes());
            }
            EntityGeometry::Point(p) => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *p);
            }
            EntityGeometry::Line { start, end } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *start);
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *end);
            }
            EntityGeometry::Circle { center, radius, .. } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *center);
                descriptors.extend_from_slice(&radius.to_le_bytes());
            }
            EntityGeometry::Arc {
                center,
                radius,
                start_angle,
                end_angle,
                ..
            } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *center);
                descriptors.extend_from_slice(&radius.to_le_bytes());
                descriptors.extend_from_slice(&start_angle.to_le_bytes());
                descriptors.extend_from_slice(&end_angle.to_le_bytes());
            }
            EntityGeometry::Ellipse {
                center,
                major_axis,
                minor_ratio,
                start_param,
                end_param,
                ..
            } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *center);
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *major_axis);
                descriptors.extend_from_slice(&minor_ratio.to_le_bytes());
                descriptors.extend_from_slice(&start_param.to_le_bytes());
                descriptors.extend_from_slice(&end_param.to_le_bytes());
            }
            EntityGeometry::Polyline3d { vertices, closed } => {
                push_u32(&mut descriptors, vertices.len())?;
                descriptors.push(u8::from(*closed));
                for &p in vertices {
                    push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, p);
                }
            }
            EntityGeometry::Spline {
                degree,
                knots,
                control_points,
                weights,
                closed,
            } => {
                descriptors.extend_from_slice(&degree.to_le_bytes());
                descriptors.push(u8::from(*closed));
                push_u32(&mut descriptors, knots.len())?;
                for &k in knots {
                    descriptors.extend_from_slice(&k.to_le_bytes());
                }
                push_u32(&mut descriptors, control_points.len())?;
                for &cp in control_points {
                    push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, cp);
                }
                push_u32(&mut descriptors, weights.len())?;
                for &w in weights {
                    descriptors.extend_from_slice(&w.to_le_bytes());
                }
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
                ..
            } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *position);
                if let Some(ap) = align_point {
                    descriptors.push(1);
                    push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *ap);
                } else {
                    descriptors.push(0);
                }
                descriptors.extend_from_slice(&height.to_le_bytes());
                descriptors.extend_from_slice(&rotation.to_le_bytes());
                descriptors.extend_from_slice(&text.0.to_le_bytes());
                descriptors.extend_from_slice(&style_id.0.to_le_bytes());
                descriptors.push(*h_align);
                descriptors.push(*v_align);
            }
            EntityGeometry::MText {
                position,
                width,
                height,
                rotation,
                text,
                style_id,
                attachment,
                ..
            } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *position);
                descriptors.extend_from_slice(&width.to_le_bytes());
                descriptors.extend_from_slice(&height.to_le_bytes());
                descriptors.extend_from_slice(&rotation.to_le_bytes());
                descriptors.extend_from_slice(&text.0.to_le_bytes());
                descriptors.extend_from_slice(&style_id.0.to_le_bytes());
                descriptors.push(*attachment);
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
                ..
            } => {
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *position);
                push_point3(&mut xs_3d, &mut ys_3d, &mut zs_3d, *scale);
                descriptors.extend_from_slice(&block_id.0.to_le_bytes());
                descriptors.extend_from_slice(&rotation.to_le_bytes());
                descriptors.extend_from_slice(&rows.to_le_bytes());
                descriptors.extend_from_slice(&cols.to_le_bytes());
                descriptors.extend_from_slice(&row_spacing.to_le_bytes());
                descriptors.extend_from_slice(&col_spacing.to_le_bytes());
            }
        }
    }

    let count_2d = u32::try_from(xs_2d.len())
        .map_err(|_| Error::InvalidData("tile 2D vertex count exceeds u32"))?;
    let count_3d = u32::try_from(xs_3d.len())
        .map_err(|_| Error::InvalidData("tile 3D vertex count exceeds u32"))?;

    // Assemble final SoA buffer.
    let mut out = Vec::new();
    out.extend_from_slice(&ENTITY_TILE_MAGIC);
    out.extend_from_slice(&ENTITY_TILE_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&entity_count.to_le_bytes());

    // Common dense SoA columns
    for e in entities {
        out.extend_from_slice(&e.borrow().common.entity_id.0.to_le_bytes());
    }
    for e in entities {
        out.extend_from_slice(&e.borrow().common.draw_order.to_le_bytes());
    }
    for e in entities {
        out.extend_from_slice(&e.borrow().common.layer_id.0.to_le_bytes());
    }
    for e in entities {
        out.extend_from_slice(&e.borrow().common.flags.to_le_bytes());
    }
    for e in entities {
        out.push(e.borrow().geometry.kind().to_u8());
    }

    // Sparse common override sidecars (0 bytes per entity when default ByLayer)
    push_u32(&mut out, sparse_colors.len())?;
    for &(idx, _) in &sparse_colors {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for &(_, color) in &sparse_colors {
        out.extend_from_slice(&color.to_bytes());
    }

    push_u32(&mut out, sparse_linetypes.len())?;
    for &(idx, _) in &sparse_linetypes {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for &(_, lt) in &sparse_linetypes {
        out.extend_from_slice(&lt.0.to_le_bytes());
    }

    push_u32(&mut out, sparse_lineweights.len())?;
    for &(idx, _) in &sparse_lineweights {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for &(_, lw) in &sparse_lineweights {
        out.extend_from_slice(&lw.to_le_bytes());
    }

    push_u32(&mut out, sparse_ltscales.len())?;
    for &(idx, _) in &sparse_ltscales {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for &(_, ls) in &sparse_ltscales {
        out.extend_from_slice(&ls.to_le_bytes());
    }

    push_u32(&mut out, sparse_transparencies.len())?;
    for &(idx, _) in &sparse_transparencies {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for &(_, tr) in &sparse_transparencies {
        out.push(tr);
    }

    // Sparse extrusion normals sidecar (contiguous nx, ny, nz arrays)
    push_u32(&mut out, sparse_extrusions.len())?;
    for &(idx, _) in &sparse_extrusions {
        out.extend_from_slice(&idx.to_le_bytes());
    }
    for &(_, n) in &sparse_extrusions {
        out.extend_from_slice(&n[0].to_le_bytes());
    }
    for &(_, n) in &sparse_extrusions {
        out.extend_from_slice(&n[1].to_le_bytes());
    }
    for &(_, n) in &sparse_extrusions {
        out.extend_from_slice(&n[2].to_le_bytes());
    }

    // 2D Planar SoA coordinate pool (8-lane ByteStreamSplit xs_2d, ys_2d — zero z column)
    out.extend_from_slice(&count_2d.to_le_bytes());
    out.extend_from_slice(&byte_stream_split_f64(&xs_2d)?);
    out.extend_from_slice(&byte_stream_split_f64(&ys_2d)?);

    // 3D SoA coordinate pool (8-lane ByteStreamSplit xs_3d, ys_3d, zs_3d)
    out.extend_from_slice(&count_3d.to_le_bytes());
    out.extend_from_slice(&byte_stream_split_f64(&xs_3d)?);
    out.extend_from_slice(&byte_stream_split_f64(&ys_3d)?);
    out.extend_from_slice(&byte_stream_split_f64(&zs_3d)?);

    // Per-entity scalar/topology descriptors
    push_u32(&mut out, descriptors.len())?;
    out.extend_from_slice(&descriptors);

    Ok(out)
}

/// Decodes a SoA entity tile payload into [`Entity`] records with full validation and DoS bounds.
pub fn decode_tile_entities(
    bytes: &[u8],
    limits: &Limits,
    budget: &mut WorkBudget,
) -> Result<Vec<Entity>> {
    if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_uncompressed_len",
            limit: limits.max_chunk_uncompressed_len,
            requested: bytes.len() as u64,
        });
    }
    let mut cursor = SchemaCursor::new(bytes);
    if cursor.read_exact::<4>()? != ENTITY_TILE_MAGIC {
        return Err(Error::InvalidData("invalid entity tile magic"));
    }
    if cursor.read_u16()? != ENTITY_TILE_VERSION {
        return Err(Error::InvalidData("unsupported entity tile version"));
    }
    let _reserved = cursor.read_u16()?;

    let entity_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if entity_count > MAX_TILE_ENTITIES {
        return Err(Error::BudgetExceeded {
            resource: "tile_entities",
            limit: MAX_TILE_ENTITIES as u64,
            requested: entity_count as u64,
        });
    }
    budget.pay(entity_count as u64)?;

    let mut entity_ids = try_vec_with_capacity::<EntityId>(entity_count)?;
    for _ in 0..entity_count {
        entity_ids.push(EntityId::new(cursor.read_u64()?)?);
    }
    let mut draw_orders = try_vec_with_capacity::<u32>(entity_count)?;
    for _ in 0..entity_count {
        draw_orders.push(cursor.read_u32()?);
    }
    let mut layer_ids = try_vec_with_capacity::<LayerId>(entity_count)?;
    for _ in 0..entity_count {
        layer_ids.push(LayerId(cursor.read_u32()?));
    }
    let mut flags_col = try_vec_with_capacity::<u16>(entity_count)?;
    for _ in 0..entity_count {
        flags_col.push(cursor.read_u16()?);
    }
    let mut kinds = try_vec_with_capacity::<EntityKind>(entity_count)?;
    for _ in 0..entity_count {
        kinds.push(EntityKind::from_u8(cursor.read_u8()?)?);
    }

    let mut commons = try_vec_with_capacity::<CommonProps>(entity_count)?;
    for i in 0..entity_count {
        commons.push(CommonProps {
            entity_id: entity_ids[i],
            draw_order: draw_orders[i],
            layer_id: layer_ids[i],
            flags: flags_col[i],
            color: None,
            linetype_id: None,
            lineweight: None,
            ltscale: None,
            transparency: None,
        });
    }

    // Sparse colors
    let color_indices = read_sparse_indices(&mut cursor, entity_count, budget)?;
    for idx in color_indices {
        let color = Color::from_bytes(cursor.read_exact::<4>()?)?;
        commons[idx].color = Some(color);
    }

    // Sparse linetypes
    let lt_indices = read_sparse_indices(&mut cursor, entity_count, budget)?;
    for idx in lt_indices {
        commons[idx].linetype_id = Some(LinetypeId(cursor.read_u32()?));
    }

    // Sparse lineweights
    let lw_indices = read_sparse_indices(&mut cursor, entity_count, budget)?;
    for idx in lw_indices {
        commons[idx].lineweight = Some(cursor.read_i16()?);
    }

    // Sparse ltscales
    let ls_indices = read_sparse_indices(&mut cursor, entity_count, budget)?;
    for idx in ls_indices {
        let val = cursor.read_finite_f64("common.ltscale")?;
        if val <= 0.0 {
            return Err(Error::InvalidData("common.ltscale must be > 0"));
        }
        commons[idx].ltscale = Some(val);
    }

    // Sparse transparencies
    let tr_indices = read_sparse_indices(&mut cursor, entity_count, budget)?;
    for idx in tr_indices {
        commons[idx].transparency = Some(cursor.read_u8()?);
    }

    // Sparse extrusions
    let ext_indices = read_sparse_indices(&mut cursor, entity_count, budget)?;
    let ext_count = ext_indices.len();
    let mut ext_nx = try_vec_with_capacity::<f64>(ext_count)?;
    for _ in 0..ext_count {
        ext_nx.push(cursor.read_finite_f64("extrusion.x")?);
    }
    let mut ext_ny = try_vec_with_capacity::<f64>(ext_count)?;
    for _ in 0..ext_count {
        ext_ny.push(cursor.read_finite_f64("extrusion.y")?);
    }
    let mut ext_nz = try_vec_with_capacity::<f64>(ext_count)?;
    for _ in 0..ext_count {
        ext_nz.push(cursor.read_finite_f64("extrusion.z")?);
    }
    let mut extrusions = try_vec_with_capacity::<Option<[f64; 3]>>(entity_count)?;
    extrusions.resize(entity_count, None);
    for (k, &ent_idx) in ext_indices.iter().enumerate() {
        extrusions[ent_idx] = Some([ext_nx[k], ext_ny[k], ext_nz[k]]);
    }

    // 2D Planar coordinate pool (8-lane ByteStreamSplit)
    let count_2d = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if count_2d > MAX_TILE_VERTICES {
        return Err(Error::BudgetExceeded {
            resource: "tile_vertices_2d",
            limit: MAX_TILE_VERTICES as u64,
            requested: count_2d as u64,
        });
    }
    let _ = checked_mul_usize(count_2d, 16)?;
    let bytes_2d = checked_mul_usize(count_2d, 8)?;
    budget.pay(count_2d as u64)?;
    let xs_2d = byte_stream_unsplit_f64(cursor.read_slice(bytes_2d)?)?;
    for &v in &xs_2d {
        validate_finite_f64(v, "coord_2d.x")?;
    }
    let ys_2d = byte_stream_unsplit_f64(cursor.read_slice(bytes_2d)?)?;
    for &v in &ys_2d {
        validate_finite_f64(v, "coord_2d.y")?;
    }

    // 3D coordinate pool (8-lane ByteStreamSplit)
    let count_3d = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if count_3d > MAX_TILE_VERTICES {
        return Err(Error::BudgetExceeded {
            resource: "tile_vertices_3d",
            limit: MAX_TILE_VERTICES as u64,
            requested: count_3d as u64,
        });
    }
    let _ = checked_mul_usize(count_3d, 24)?;
    let bytes_3d = checked_mul_usize(count_3d, 8)?;
    budget.pay(count_3d as u64)?;
    let xs_3d = byte_stream_unsplit_f64(cursor.read_slice(bytes_3d)?)?;
    for &v in &xs_3d {
        validate_finite_f64(v, "coord_3d.x")?;
    }
    let ys_3d = byte_stream_unsplit_f64(cursor.read_slice(bytes_3d)?)?;
    for &v in &ys_3d {
        validate_finite_f64(v, "coord_3d.y")?;
    }
    let zs_3d = byte_stream_unsplit_f64(cursor.read_slice(bytes_3d)?)?;
    for &v in &zs_3d {
        validate_finite_f64(v, "coord_3d.z")?;
    }

    let desc_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    let desc_bytes = cursor.read_slice(desc_len)?;
    if cursor.remaining() != 0 {
        return Err(Error::InvalidData(
            "unexpected trailing bytes in entity tile",
        ));
    }

    let mut dcur = SchemaCursor::new(desc_bytes);
    let mut pos_2d: usize = 0;
    let mut pos_3d: usize = 0;
    let mut entities = try_vec_with_capacity::<Entity>(entity_count)?;

    for (i, common) in commons.into_iter().enumerate() {
        let kind = kinds[i];
        let extrusion = extrusions[i];

        let geometry = match kind {
            EntityKind::LwPolyline => {
                let v_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                let closed = read_bool(&mut dcur, "lwpolyline.closed")?;
                let elevation = dcur.read_finite_f64("lwpolyline.elevation")?;
                let vertices = take_points_2d(&xs_2d, &ys_2d, &mut pos_2d, v_count)?;
                let bulge_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                if bulge_count > v_count {
                    return Err(Error::InvalidData(
                        "lwpolyline bulge count exceeds vertices",
                    ));
                }
                budget.pay(bulge_count as u64)?;
                let mut bulges = try_vec_with_capacity::<(u32, f64)>(bulge_count)?;
                for _ in 0..bulge_count {
                    let idx = dcur.read_u32()?;
                    let b = dcur.read_finite_f64("lwpolyline.bulge")?;
                    bulges.push((idx, b));
                }
                let width_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                if width_count > v_count {
                    return Err(Error::InvalidData(
                        "lwpolyline width count exceeds vertices",
                    ));
                }
                budget.pay(width_count as u64)?;
                let mut widths = try_vec_with_capacity::<(u32, f64, f64)>(width_count)?;
                for _ in 0..width_count {
                    let idx = dcur.read_u32()?;
                    let sw = dcur.read_finite_f64("lwpolyline.start_width")?;
                    let ew = dcur.read_finite_f64("lwpolyline.end_width")?;
                    widths.push((idx, sw, ew));
                }
                EntityGeometry::LwPolyline {
                    vertices,
                    bulges,
                    widths,
                    closed,
                    elevation,
                    extrusion,
                }
            }
            EntityKind::Hatch => {
                let loop_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                if loop_count > MAX_HATCH_LOOPS {
                    return Err(Error::BudgetExceeded {
                        resource: "hatch_loops",
                        limit: MAX_HATCH_LOOPS as u64,
                        requested: loop_count as u64,
                    });
                }
                budget.pay(loop_count as u64)?;
                let mut loops = try_vec_with_capacity::<HatchLoop>(loop_count)?;
                for _ in 0..loop_count {
                    let v_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                    let vertices = take_points_2d(&xs_2d, &ys_2d, &mut pos_2d, v_count)?;
                    let bulge_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                    if bulge_count > v_count {
                        return Err(Error::InvalidData("hatch bulge count exceeds vertices"));
                    }
                    budget.pay(bulge_count as u64)?;
                    let mut bulges = try_vec_with_capacity::<(u32, f64)>(bulge_count)?;
                    for _ in 0..bulge_count {
                        let idx = dcur.read_u32()?;
                        let b = dcur.read_finite_f64("hatch.bulge")?;
                        bulges.push((idx, b));
                    }
                    loops.push(HatchLoop { vertices, bulges });
                }
                let pattern_name = StringId(dcur.read_u32()?);
                let solid = read_bool(&mut dcur, "hatch.solid")?;
                let angle = dcur.read_finite_f64("hatch.angle")?;
                let scale = dcur.read_finite_f64("hatch.scale")?;
                let elevation = dcur.read_finite_f64("hatch.elevation")?;
                EntityGeometry::Hatch {
                    loops,
                    pattern_name,
                    solid,
                    angle,
                    scale,
                    elevation,
                    extrusion,
                }
            }
            EntityKind::Point => {
                let p = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                EntityGeometry::Point(p)
            }
            EntityKind::Line => {
                let start = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let end = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                EntityGeometry::Line { start, end }
            }
            EntityKind::Circle => {
                let center = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let radius = dcur.read_finite_f64("circle.radius")?;
                EntityGeometry::Circle {
                    center,
                    radius,
                    extrusion,
                }
            }
            EntityKind::Arc => {
                let center = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let radius = dcur.read_finite_f64("arc.radius")?;
                let start_angle = dcur.read_finite_f64("arc.start_angle")?;
                let end_angle = dcur.read_finite_f64("arc.end_angle")?;
                EntityGeometry::Arc {
                    center,
                    radius,
                    start_angle,
                    end_angle,
                    extrusion,
                }
            }
            EntityKind::Ellipse => {
                let center = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let major_axis = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let minor_ratio = dcur.read_finite_f64("ellipse.minor_ratio")?;
                let start_param = dcur.read_finite_f64("ellipse.start_param")?;
                let end_param = dcur.read_finite_f64("ellipse.end_param")?;
                EntityGeometry::Ellipse {
                    center,
                    major_axis,
                    minor_ratio,
                    start_param,
                    end_param,
                    extrusion,
                }
            }
            EntityKind::Polyline3d => {
                let v_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                let closed = read_bool(&mut dcur, "polyline3d.closed")?;
                let vertices = take_points_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d, v_count)?;
                EntityGeometry::Polyline3d { vertices, closed }
            }
            EntityKind::Spline => {
                let degree = dcur.read_u16()?;
                if degree == 0 || degree > MAX_SPLINE_DEGREE {
                    return Err(Error::InvalidData("spline degree out of range 1..=64"));
                }
                let closed = read_bool(&mut dcur, "spline.closed")?;
                let knot_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                if knot_count > MAX_SPLINE_KNOTS {
                    return Err(Error::BudgetExceeded {
                        resource: "spline_knots",
                        limit: MAX_SPLINE_KNOTS as u64,
                        requested: knot_count as u64,
                    });
                }
                budget.pay(knot_count as u64)?;
                let mut knots = try_vec_with_capacity::<f64>(knot_count)?;
                for _ in 0..knot_count {
                    knots.push(dcur.read_finite_f64("spline.knot")?);
                }
                let cp_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                let control_points = take_points_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d, cp_count)?;
                let weight_count = try_u64_to_usize(u64::from(dcur.read_u32()?))?;
                if weight_count != 0 && weight_count != cp_count {
                    return Err(Error::InvalidData(
                        "spline weights length must be 0 or match control_points",
                    ));
                }
                budget.pay(weight_count as u64)?;
                let mut weights = try_vec_with_capacity::<f64>(weight_count)?;
                for _ in 0..weight_count {
                    weights.push(dcur.read_finite_f64("spline.weight")?);
                }
                EntityGeometry::Spline {
                    degree,
                    knots,
                    control_points,
                    weights,
                    closed,
                }
            }
            EntityKind::Text => {
                let position = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let has_align = read_bool(&mut dcur, "text.has_align")?;
                let align_point = if has_align {
                    Some(take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?)
                } else {
                    None
                };
                let height = dcur.read_finite_f64("text.height")?;
                let rotation = dcur.read_finite_f64("text.rotation")?;
                let text = StringId(dcur.read_u32()?);
                let style_id = TextStyleId(dcur.read_u32()?);
                let h_align = dcur.read_u8()?;
                let v_align = dcur.read_u8()?;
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
                }
            }
            EntityKind::MText => {
                let position = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let width = dcur.read_finite_f64("mtext.width")?;
                let height = dcur.read_finite_f64("mtext.height")?;
                let rotation = dcur.read_finite_f64("mtext.rotation")?;
                let text = StringId(dcur.read_u32()?);
                let style_id = TextStyleId(dcur.read_u32()?);
                let attachment = dcur.read_u8()?;
                EntityGeometry::MText {
                    position,
                    width,
                    height,
                    rotation,
                    text,
                    style_id,
                    attachment,
                    extrusion,
                }
            }
            EntityKind::BlockInsert => {
                let position = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let scale = take_point_3d(&xs_3d, &ys_3d, &zs_3d, &mut pos_3d)?;
                let block_id = BlockId(dcur.read_u32()?);
                let rotation = dcur.read_finite_f64("block_insert.rotation")?;
                let rows = dcur.read_u16()?;
                let cols = dcur.read_u16()?;
                let row_spacing = dcur.read_finite_f64("block_insert.row_spacing")?;
                let col_spacing = dcur.read_finite_f64("block_insert.col_spacing")?;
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
                }
            }
        };

        let entity = Entity { common, geometry };
        entity.validate()?;
        entities.push(entity);
    }

    if pos_2d != count_2d || pos_3d != count_3d || dcur.remaining() != 0 {
        return Err(Error::InvalidData(
            "entity tile coordinate pool or descriptor length mismatch",
        ));
    }

    Ok(entities)
}

fn normalize_extrusion(extrusion: Option<[f64; 3]>) -> Option<[f64; 3]> {
    match extrusion {
        Some(n) if n == DEFAULT_EXTRUSION_NORMAL => None,
        other => other,
    }
}

fn validate_sparse_extrusion(extrusion: Option<[f64; 3]>) -> Result<()> {
    if let Some(n) = extrusion {
        validate_finite_point3(n, "entity.extrusion")?;
        let norm_sq = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
        if norm_sq == 0.0 || !norm_sq.is_finite() {
            return Err(Error::InvalidData("extrusion normal must be non-zero"));
        }
    }
    Ok(())
}

fn planar_polyline_aabb(
    vertices: &[[f64; 2]],
    bulges: &[(u32, f64)],
    closed: bool,
    elevation: f64,
    extrusion: Option<[f64; 3]>,
) -> Result<Aabb3> {
    let first = *vertices
        .first()
        .ok_or(Error::InvalidData("planar entity requires >= 1 vertex"))?;
    let mut min_x = first[0];
    let mut max_x = first[0];
    let mut min_y = first[1];
    let mut max_y = first[1];
    for &p in &vertices[1..] {
        min_x = min_f64(min_x, p[0]);
        max_x = max_f64(max_x, p[0]);
        min_y = min_f64(min_y, p[1]);
        max_y = max_f64(max_y, p[1]);
    }
    if vertices.len() >= 2 {
        for &(idx, bulge) in bulges {
            if bulge == 0.0 {
                continue;
            }
            let i = idx as usize;
            let next = if i + 1 < vertices.len() {
                Some(i + 1)
            } else if closed && i + 1 == vertices.len() {
                Some(0)
            } else {
                None
            };
            if let Some(j) = next {
                expand_bulge_segment_2d(
                    vertices[i],
                    vertices[j],
                    bulge,
                    &mut min_x,
                    &mut max_x,
                    &mut min_y,
                    &mut max_y,
                )?;
            }
        }
    }
    planar_rect_to_aabb(min_x, max_x, min_y, max_y, elevation, extrusion)
}

fn planar_hatch_aabb(
    loops: &[HatchLoop],
    elevation: f64,
    extrusion: Option<[f64; 3]>,
) -> Result<Aabb3> {
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    for l in loops {
        for &p in &l.vertices {
            bounds = Some(match bounds {
                Some((min_x, max_x, min_y, max_y)) => (
                    min_f64(min_x, p[0]),
                    max_f64(max_x, p[0]),
                    min_f64(min_y, p[1]),
                    max_f64(max_y, p[1]),
                ),
                None => (p[0], p[0], p[1], p[1]),
            });
        }
        if l.vertices.len() >= 2 {
            if let Some((ref mut min_x, ref mut max_x, ref mut min_y, ref mut max_y)) = bounds {
                for &(idx, bulge) in &l.bulges {
                    if bulge == 0.0 {
                        continue;
                    }
                    let i = idx as usize;
                    if i < l.vertices.len() {
                        let j = (i + 1) % l.vertices.len();
                        expand_bulge_segment_2d(
                            l.vertices[i],
                            l.vertices[j],
                            bulge,
                            min_x,
                            max_x,
                            min_y,
                            max_y,
                        )?;
                    }
                }
            }
        }
    }
    let (min_x, max_x, min_y, max_y) =
        bounds.ok_or(Error::InvalidData("planar entity requires >= 1 vertex"))?;
    planar_rect_to_aabb(min_x, max_x, min_y, max_y, elevation, extrusion)
}

/// Expands a 2D bounding rectangle by the exact analytical cardinal extrema of a CAD bulge arc
/// segment `(p0 -> p1)` with `bulge = tan(theta / 4)`.
///
/// Uses pure algebraic 2D cross-product half-plane tests (zero trig, 100% `no_std`).
fn expand_bulge_segment_2d(
    p0: [f64; 2],
    p1: [f64; 2],
    bulge: f64,
    min_x: &mut f64,
    max_x: &mut f64,
    min_y: &mut f64,
    max_y: &mut f64,
) -> Result<()> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let chord = hypot_f64(dx, dy);
    if chord == 0.0 {
        return Ok(());
    }
    if !chord.is_finite() {
        return Err(Error::InvalidData("bulge chord length overflow"));
    }

    let abs_b = abs_f64(bulge);
    let mx = p0[0] + dx * 0.5;
    let my = p0[1] + dy * 0.5;
    let k = 0.25 * (1.0 / bulge - bulge);
    let cx = mx - dy * k;
    let cy = my + dx * k;
    let r = 0.25 * chord * (1.0 / abs_b + abs_b);

    if !cx.is_finite() || !cy.is_finite() || !r.is_finite() {
        if abs_b <= 1.0 {
            // Tiny bulge near straight line: sagitta upper bound is |b| * chord / 2.
            let sag = 0.5 * abs_b * chord;
            if sag.is_finite() {
                *min_x = min_f64(*min_x, min_f64(p0[0], p1[0]) - sag);
                *max_x = max_f64(*max_x, max_f64(p0[0], p1[0]) + sag);
                *min_y = min_f64(*min_y, min_f64(p0[1], p1[1]) - sag);
                *max_y = max_f64(*max_y, max_f64(p0[1], p1[1]) + sag);
                return Ok(());
            }
        }
        return Err(Error::InvalidData("bulge arc parameters overflow f64"));
    }

    let ux = p0[0] - cx;
    let uy = p0[1] - cy;
    let vx = p1[0] - cx;
    let vy = p1[1] - cy;

    let is_ccw = bulge > 0.0;
    let is_major = abs_b > 1.0;

    // Test all 4 cardinal unit directions w = (wx, wy) on the directed arc from u to v.
    const CARDINALS: [(f64, f64); 4] = [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)];
    for &(wx, wy) in &CARDINALS {
        let cross_uw = ux * wy - uy * wx;
        let cross_wv = wx * vy - wy * vx;
        let on_arc = if is_ccw {
            if is_major {
                cross_uw >= 0.0 || cross_wv >= 0.0
            } else {
                cross_uw >= 0.0 && cross_wv >= 0.0
            }
        } else if is_major {
            cross_uw <= 0.0 || cross_wv <= 0.0
        } else {
            cross_uw <= 0.0 && cross_wv <= 0.0
        };
        if on_arc {
            let qx = cx + r * wx;
            let qy = cy + r * wy;
            *min_x = min_f64(*min_x, qx);
            *max_x = max_f64(*max_x, qx);
            *min_y = min_f64(*min_y, qy);
            *max_y = max_f64(*max_y, qy);
        }
    }
    Ok(())
}

fn planar_rect_to_aabb(
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    elevation: f64,
    extrusion: Option<[f64; 3]>,
) -> Result<Aabb3> {
    if let Some(n) = normalize_extrusion(extrusion) {
        // Transform the 4 OCS corners using the Arbitrary Axis Algorithm into WCS.
        let (ax, ay, az) = arbitrary_axis_basis(n);
        let corners = [
            ocs_to_wcs([min_x, min_y, elevation], ax, ay, az),
            ocs_to_wcs([max_x, min_y, elevation], ax, ay, az),
            ocs_to_wcs([min_x, max_y, elevation], ax, ay, az),
            ocs_to_wcs([max_x, max_y, elevation], ax, ay, az),
        ];
        Aabb3::from_points(&corners)
    } else {
        Aabb3::new([min_x, min_y, elevation], [max_x, max_y, elevation])
    }
}

fn arbitrary_axis_basis(normal: [f64; 3]) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let az = normalize3(normal);
    let threshold = 1.0 / 64.0;
    let ref_axis = if abs_f64(az[0]) < threshold && abs_f64(az[1]) < threshold {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let ax = normalize3(cross3(ref_axis, az));
    let ay = normalize3(cross3(az, ax));
    (ax, ay, az)
}

fn ocs_to_wcs(p: [f64; 3], ax: [f64; 3], ay: [f64; 3], az: [f64; 3]) -> [f64; 3] {
    [
        p[0] * ax[0] + p[1] * ay[0] + p[2] * az[0],
        p[0] * ax[1] + p[1] * ay[1] + p[2] * az[1],
        p[0] * ax[2] + p[1] * ay[2] + p[2] * az[2],
    ]
}

fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let len = sqrt_f64(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    if len == 0.0 || !len.is_finite() {
        DEFAULT_EXTRUSION_NORMAL
    } else {
        [v[0] / len, v[1] / len, v[2] / len]
    }
}

fn push_u32(out: &mut Vec<u8>, len: usize) -> Result<()> {
    let v = u32::try_from(len).map_err(|_| Error::InvalidData("tile count exceeds u32"))?;
    out.extend_from_slice(&v.to_le_bytes());
    Ok(())
}

fn push_point3(xs: &mut Vec<f64>, ys: &mut Vec<f64>, zs: &mut Vec<f64>, p: [f64; 3]) {
    xs.push(p[0]);
    ys.push(p[1]);
    zs.push(p[2]);
}

fn take_points_2d(xs: &[f64], ys: &[f64], pos: &mut usize, count: usize) -> Result<Vec<[f64; 2]>> {
    let end = pos
        .checked_add(count)
        .ok_or(Error::InvalidData("2D coordinate pool overflow"))?;
    if end > xs.len() {
        return Err(Error::InvalidData("2D coordinate pool underflow"));
    }
    let mut out = try_vec_with_capacity::<[f64; 2]>(count)?;
    for i in *pos..end {
        out.push([xs[i], ys[i]]);
    }
    *pos = end;
    Ok(out)
}

fn take_point_3d(xs: &[f64], ys: &[f64], zs: &[f64], pos: &mut usize) -> Result<[f64; 3]> {
    let idx = *pos;
    if idx >= xs.len() {
        return Err(Error::InvalidData("3D coordinate pool underflow"));
    }
    *pos = idx + 1;
    Ok([xs[idx], ys[idx], zs[idx]])
}

fn take_points_3d(
    xs: &[f64],
    ys: &[f64],
    zs: &[f64],
    pos: &mut usize,
    count: usize,
) -> Result<Vec<[f64; 3]>> {
    let end = pos
        .checked_add(count)
        .ok_or(Error::InvalidData("3D coordinate pool overflow"))?;
    if end > xs.len() {
        return Err(Error::InvalidData("3D coordinate pool underflow"));
    }
    let mut out = try_vec_with_capacity::<[f64; 3]>(count)?;
    for i in *pos..end {
        out.push([xs[i], ys[i], zs[i]]);
    }
    *pos = end;
    Ok(out)
}

fn read_sparse_indices(
    cursor: &mut SchemaCursor<'_>,
    entity_count: usize,
    budget: &mut WorkBudget,
) -> Result<Vec<usize>> {
    let count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if count > entity_count {
        return Err(Error::InvalidData(
            "sparse sidecar count exceeds entity count",
        ));
    }
    budget.pay(count as u64)?;
    let mut indices = try_vec_with_capacity::<usize>(count)?;
    let mut prev: Option<usize> = None;
    for _ in 0..count {
        let idx = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if idx >= entity_count {
            return Err(Error::InvalidData("sparse sidecar index out of bounds"));
        }
        if let Some(p) = prev {
            if idx <= p {
                return Err(Error::InvalidData(
                    "sparse sidecar indices must be strictly ascending",
                ));
            }
        }
        prev = Some(idx);
        indices.push(idx);
    }
    Ok(indices)
}

fn read_bool(cursor: &mut SchemaCursor<'_>, label: &'static str) -> Result<bool> {
    match cursor.read_u8()? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Error::InvalidData(label)),
    }
}

pub(crate) fn abs_f64(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & !(1u64 << 63))
}

pub(crate) fn min_f64(a: f64, b: f64) -> f64 {
    if a < b {
        a
    } else {
        b
    }
}

pub(crate) fn max_f64(a: f64, b: f64) -> f64 {
    if a > b {
        a
    } else {
        b
    }
}

/// `no_std`-compatible square root for non-negative finite `f64` values.
#[must_use]
pub(crate) fn sqrt_f64(x: f64) -> f64 {
    #[cfg(feature = "std")]
    {
        x.sqrt()
    }
    #[cfg(not(feature = "std"))]
    {
        if x <= 0.0 || !x.is_finite() {
            return if x == 0.0 { 0.0 } else { f64::NAN };
        }
        // Fast IEEE-754 initial approximation followed by Newton-Raphson refinement.
        let mut y = f64::from_bits((x.to_bits() >> 1) + (0x3ff0_0000_0000_0000u64 >> 1));
        for _ in 0..8 {
            y = 0.5 * (y + x / y);
        }
        y
    }
}

/// Overflow-safe `no_std` Euclidean 2D norm `sqrt(dx^2 + dy^2)`.
#[must_use]
fn hypot_f64(dx: f64, dy: f64) -> f64 {
    let ax = abs_f64(dx);
    let ay = abs_f64(dy);
    let m = max_f64(ax, ay);
    if m == 0.0 || !m.is_finite() {
        return m;
    }
    let rx = ax / m;
    let ry = ay / m;
    m * sqrt_f64(rx * rx + ry * ry)
}

/// Exact bit-level `no_std` IEEE-754 `floor(x)` without `libm` dependency.
#[must_use]
pub(crate) fn floor_f64(x: f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let bits = x.to_bits();
    let sign = (bits >> 63) != 0;
    let exp = ((bits >> 52) & 0x7FF) as i32 - 1023;
    if exp < 0 {
        return if sign { -1.0 } else { 0.0 };
    }
    if exp >= 52 {
        return x;
    }
    let frac_mask = (1u64 << (52 - exp)) - 1;
    let trunc = f64::from_bits(bits & !frac_mask);
    if sign && (bits & frac_mask) != 0 {
        trunc - 1.0
    } else {
        trunc
    }
}

/// Deterministic pure-Rust `no_std` `(sin(angle), cos(angle))` with `< 1e-15` accuracy.
#[must_use]
pub(crate) fn sin_cos_f64(angle: f64) -> (f64, f64) {
    if !angle.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    if angle == 0.0 {
        return (0.0, 1.0);
    }

    // Cody-Waite 3-part split of PI/2 (exact to 99 bits for |n| < 2^20).
    let pio2_hi = f64::from_bits(0x3FF9_21FB_5440_0000);
    let pio2_mid = f64::from_bits(0x3DD0_B461_1A60_0000);
    let pio2_lo = f64::from_bits(0x3BA3_198A_2E03_7073);

    // Reduce large angles into (-TAU, TAU) via exact IEEE-754 remainder so Cody-Waite
    // never overflows or loses |r| <= PI/4 even at extreme finite angles (±f64::MAX).
    let x = if abs_f64(angle) > 1_000_000.0 {
        angle % core::f64::consts::TAU
    } else {
        angle
    };

    let n_f = floor_f64(x * core::f64::consts::FRAC_2_PI + 0.5);
    let n = n_f as i64;
    let r = ((x - n_f * pio2_hi) - n_f * pio2_mid) - n_f * pio2_lo;
    let r2 = r * r;

    // Degree-15 / degree-16 Taylor polynomials on [-PI/4, PI/4] (< 1e-16 truncation error).
    let s = r
        * (1.0
            + r2 * (-1.0 / 6.0
                + r2 * (1.0 / 120.0
                    + r2 * (-1.0 / 5_040.0
                        + r2 * (1.0 / 362_880.0
                            + r2 * (-1.0 / 39_916_800.0
                                + r2 * (1.0 / 6_227_020_800.0
                                    + r2 * (-1.0 / 1_307_674_368_000.0))))))));
    let c = 1.0
        + r2 * (-0.5
            + r2 * (1.0 / 24.0
                + r2 * (-1.0 / 720.0
                    + r2 * (1.0 / 40_320.0
                        + r2 * (-1.0 / 3_628_800.0
                            + r2 * (1.0 / 479_001_600.0
                                + r2 * (-1.0 / 87_178_291_200.0
                                    + r2 * (1.0 / 20_922_789_888_000.0))))))));

    match n.rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

struct SchemaCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> SchemaCursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).ok_or(Error::UnexpectedEof {
            expected: u64::MAX,
            actual: self.bytes.len() as u64,
        })?;
        if end > self.bytes.len() {
            return Err(Error::UnexpectedEof {
                expected: end as u64,
                actual: self.bytes.len() as u64,
            });
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_exact<const N: usize>(&mut self) -> Result<[u8; N]> {
        let slice = self.read_slice(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn read_u8(&mut self) -> Result<u8> {
        Ok(self.read_exact::<1>()?[0])
    }

    fn read_u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read_exact::<2>()?))
    }

    fn read_i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.read_exact::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read_exact::<4>()?))
    }

    fn read_u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read_exact::<8>()?))
    }

    fn read_finite_f64(&mut self, label: &'static str) -> Result<f64> {
        let val = f64::from_le_bytes(self.read_exact::<8>()?);
        validate_finite_f64(val, label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_std_floor_and_sin_cos_accuracy() {
        assert_eq!(floor_f64(0.0), 0.0);
        assert_eq!(floor_f64(2.7), 2.0);
        assert_eq!(floor_f64(2.0), 2.0);
        assert_eq!(floor_f64(-2.7), -3.0);
        assert_eq!(floor_f64(-2.0), -2.0);
        assert_eq!(floor_f64(-0.1), -1.0);
        assert_eq!(floor_f64(0.1), 0.0);

        let angles = [
            -1000.5,
            -core::f64::consts::TAU,
            -core::f64::consts::PI,
            -core::f64::consts::FRAC_PI_2,
            -0.37,
            0.0,
            0.25,
            core::f64::consts::FRAC_PI_4,
            core::f64::consts::FRAC_PI_2,
            core::f64::consts::PI,
            3.0 * core::f64::consts::FRAC_PI_2,
            core::f64::consts::TAU,
            123.456,
            10_000.123,
        ];
        for &a in &angles {
            let (s, c) = sin_cos_f64(a);
            assert!(
                s.is_finite() && c.is_finite() && abs_f64(s * s + c * c - 1.0) < 1e-14,
                "unit circle failed for {a}"
            );
            #[cfg(feature = "std")]
            {
                let (es, ec) = a.sin_cos();
                assert!(
                    (s - es).abs() < 1e-14 && (c - ec).abs() < 1e-14,
                    "sin_cos_f64({a}) mismatch: got ({s}, {c}) vs ({es}, {ec})"
                );
            }
        }

        // Extreme finite angles must never diverge or produce NaN/Inf.
        let extreme_angles = [1.0e9, -1.0e9, 1.255e33, -1.255e33, 1.7e308, -1.7e308];
        for &a in &extreme_angles {
            let (s, c) = sin_cos_f64(a);
            assert!(
                s.is_finite() && c.is_finite(),
                "sin_cos_f64({a}) produced non-finite ({s}, {c})"
            );
            assert!(
                abs_f64(s * s + c * c - 1.0) < 1e-12,
                "unit circle failed for extreme angle {a}: ({s}, {c})"
            );
        }
    }
}
