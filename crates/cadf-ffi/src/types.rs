//! C-ABI structs, constants, and validation helpers shared across `cadf-ffi`.

use std::ffi::c_void;
use std::mem::size_of;
use std::slice;

use cadf::{
    Aabb3, BindingKind, CodecId, Color, CommonProps, EntityId, LayerId, LayoutKind, Limits,
    LinetypeId, OnDeletePolicy, OnTargetModifyPolicy, RefKind, RefStrength, TransformPolicy,
    TypedRef, CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, CUSTOM_ENTITY_FLAG_INVALIDATED,
    ENTITY_FLAG_BY_BLOCK, ENTITY_FLAG_BY_LAYER, ENTITY_FLAG_VISIBLE, EXTENSION_FLAG_STALE_BINDING,
};

use crate::error::{FfiError, FfiResult};
use crate::handles::CadfCancelToken;

/// Current CADF C-ABI version number.
pub const CADF_ABI_VERSION: u32 = 1;

/// Common entity flag: entity is visible.
pub const CADF_ENTITY_FLAG_VISIBLE: u16 = 1 << 0;
/// Common entity flag: entity inherits properties from its layer.
pub const CADF_ENTITY_FLAG_BY_LAYER: u16 = 1 << 1;
/// Common entity flag: entity inherits properties from its enclosing block.
pub const CADF_ENTITY_FLAG_BY_BLOCK: u16 = 1 << 2;

/// Layer flag: layer is turned off.
pub const CADF_LAYER_FLAG_OFF: u16 = 1 << 0;
/// Layer flag: layer is frozen.
pub const CADF_LAYER_FLAG_FROZEN: u16 = 1 << 1;
/// Layer flag: layer is locked.
pub const CADF_LAYER_FLAG_LOCKED: u16 = 1 << 2;
/// Layer flag: layer is plottable.
pub const CADF_LAYER_FLAG_PLOTTABLE: u16 = 1 << 3;

/// Custom entity flag: foreign editor applied a transform without re-evaluating payload.
pub const CADF_CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED: u16 = 0x0001;
/// Custom entity flag: foreign transform invalidated cached payload state.
pub const CADF_CUSTOM_ENTITY_FLAG_INVALIDATED: u16 = 0x0002;
/// Extension record flag: bound entity geometry changed since last sync.
pub const CADF_EXTENSION_FLAG_STALE_BINDING: u16 = 0x0001;

const _: () = {
    assert!(CADF_ENTITY_FLAG_VISIBLE == ENTITY_FLAG_VISIBLE);
    assert!(CADF_ENTITY_FLAG_BY_LAYER == ENTITY_FLAG_BY_LAYER);
    assert!(CADF_ENTITY_FLAG_BY_BLOCK == ENTITY_FLAG_BY_BLOCK);
    assert!(CADF_CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED == CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED);
    assert!(CADF_CUSTOM_ENTITY_FLAG_INVALIDATED == CUSTOM_ENTITY_FLAG_INVALIDATED);
    assert!(CADF_EXTENSION_FLAG_STALE_BINDING == EXTENSION_FLAG_STALE_BINDING);
};

/// Space classification tag: ModelSpace (`0`).
pub const CADF_SPACE_KIND_MODEL: u8 = 0;
/// Space classification tag: PaperSpace layout (`1`).
pub const CADF_SPACE_KIND_PAPER: u8 = 1;
/// Space classification tag: BlockDefinition space (`2`).
pub const CADF_SPACE_KIND_BLOCK: u8 = 2;

/// Compression codec tag: uncompressed raw payload (`0`).
pub const CADF_CODEC_RAW: u8 = 0;
/// Compression codec tag: ByteStreamSplit + LZ4 (`1`, default).
pub const CADF_CODEC_BS_LZ4: u8 = 1;

/// Entity kind tag matching `cadf::EntityKind::to_u8()`.
pub const CADF_ENTITY_KIND_LWPOLYLINE: u8 = 1;
/// Entity kind tag: Hatch (`2`).
pub const CADF_ENTITY_KIND_HATCH: u8 = 2;
/// Entity kind tag: Point (`3`).
pub const CADF_ENTITY_KIND_POINT: u8 = 3;
/// Entity kind tag: Line (`4`).
pub const CADF_ENTITY_KIND_LINE: u8 = 4;
/// Entity kind tag: Circle (`5`).
pub const CADF_ENTITY_KIND_CIRCLE: u8 = 5;
/// Entity kind tag: Arc (`6`).
pub const CADF_ENTITY_KIND_ARC: u8 = 6;
/// Entity kind tag: Ellipse (`7`).
pub const CADF_ENTITY_KIND_ELLIPSE: u8 = 7;
/// Entity kind tag: Polyline3d (`8`).
pub const CADF_ENTITY_KIND_POLYLINE3D: u8 = 8;
/// Entity kind tag: Spline (`9`).
pub const CADF_ENTITY_KIND_SPLINE: u8 = 9;
/// Entity kind tag: Text (`10`).
pub const CADF_ENTITY_KIND_TEXT: u8 = 10;
/// Entity kind tag: MText (`11`).
pub const CADF_ENTITY_KIND_MTEXT: u8 = 11;
/// Entity kind tag: BlockInsert (`12`).
pub const CADF_ENTITY_KIND_BLOCK_INSERT: u8 = 12;

/// Color tag: inherit from layer (`0`).
pub const CADF_COLOR_BY_LAYER: u8 = 0;
/// Color tag: inherit from block (`1`).
pub const CADF_COLOR_BY_BLOCK: u8 = 1;
/// Color tag: AutoCAD Color Index (`2`, stored in `r`).
pub const CADF_COLOR_INDEX: u8 = 2;
/// Color tag: 24-bit RGB true color (`3`, stored in `r, g, b`).
pub const CADF_COLOR_TRUE_COLOR: u8 = 3;

/// Extension binding tag: document-scoped (`0`).
pub const CADF_BINDING_DOCUMENT: u8 = 0;
/// Extension binding tag: attached to a single entity (`1`).
pub const CADF_BINDING_ENTITY: u8 = 1;
/// Extension binding tag: attached to multiple entities (`2`).
pub const CADF_BINDING_MULTI_ENTITY: u8 = 2;

/// Borrowed non-owning UTF-8 byte slice.
///
/// Not guaranteed to be NUL-terminated. Valid while the owning handle (`CadfDoc` or
/// `CadfReadBatchView`) is not mutated or freed.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfStrView {
    /// Pointer to UTF-8 bytes (may be `NULL` only when `len == 0`).
    pub ptr: *const u8,
    /// Byte length (excluding any NUL terminator).
    pub len: usize,
}

impl CadfStrView {
    /// Creates an empty [`CadfStrView`].
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            ptr: std::ptr::null(),
            len: 0,
        }
    }

    /// Borrows a Rust `&str` as a [`CadfStrView`].
    #[must_use]
    pub const fn from_str(s: &str) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }

    /// Validates and converts this view into a Rust `&str`.
    ///
    /// # Safety
    /// If `self.len > 0`, `self.ptr` must point to `self.len` readable bytes valid for `'a`.
    pub(crate) unsafe fn as_str<'a>(self, name: &str) -> FfiResult<&'a str> {
        if self.len == 0 {
            return Ok("");
        }
        if self.ptr.is_null() {
            return Err(FfiError::null_ptr(name));
        }
        // SAFETY: caller guarantees `self.ptr` is readable for `self.len` bytes.
        let bytes = unsafe { slice::from_raw_parts(self.ptr, self.len) };
        std::str::from_utf8(bytes)
            .map_err(|_| FfiError::invalid_arg(format!("{name} is not valid UTF-8")))
    }
}

/// Borrowed non-owning raw byte slice.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfBytesView {
    /// Pointer to raw bytes (may be `NULL` only when `len == 0`).
    pub ptr: *const u8,
    /// Byte length.
    pub len: usize,
}

impl CadfBytesView {
    /// Creates an empty [`CadfBytesView`].
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            ptr: std::ptr::null(),
            len: 0,
        }
    }

    /// Borrows a Rust byte slice as a [`CadfBytesView`].
    #[must_use]
    pub const fn from_slice(s: &[u8]) -> Self {
        Self {
            ptr: s.as_ptr(),
            len: s.len(),
        }
    }
}

/// C-ABI representation of [`cadf::Color`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CadfColor {
    /// Color tag (`0` = ByLayer, `1` = ByBlock, `2` = ACI index in `r`, `3` = RGB in `r,g,b`).
    pub tag: u8,
    /// Red channel or ACI index (`0..=255`).
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
}

impl CadfColor {
    /// Converts from [`cadf::Color`].
    #[must_use]
    pub const fn from_cadf(color: Color) -> Self {
        let b = color.to_bytes();
        Self {
            tag: b[0],
            r: b[1],
            g: b[2],
            b: b[3],
        }
    }

    /// Converts into [`cadf::Color`], validating `tag`.
    pub(crate) fn to_cadf(self) -> FfiResult<Color> {
        Color::from_bytes([self.tag, self.r, self.g, self.b])
            .map_err(|_| FfiError::invalid_arg(format!("invalid CadfColor tag: {}", self.tag)))
    }
}

/// C-ABI representation of [`cadf::Aabb3`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CadfAabb3 {
    /// Minimum corner `[min_x, min_y, min_z]`.
    pub min: [f64; 3],
    /// Maximum corner `[max_x, max_y, max_z]`.
    pub max: [f64; 3],
}

impl CadfAabb3 {
    /// Converts from [`cadf::Aabb3`].
    #[must_use]
    pub const fn from_cadf(aabb: Aabb3) -> Self {
        Self {
            min: aabb.min,
            max: aabb.max,
        }
    }

    /// Converts into validated [`cadf::Aabb3`].
    pub(crate) fn to_cadf(self) -> FfiResult<Aabb3> {
        Aabb3::new(self.min, self.max).map_err(FfiError::from)
    }
}

/// Configurable DoS and budget limits (`struct_size` MUST equal `sizeof(CadfLimits)`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLimits {
    /// Must be set to `sizeof(CadfLimits)` before passing to any FFI function.
    pub struct_size: usize,
    /// Maximum permitted container file size in bytes.
    pub max_file_size: u64,
    /// Maximum number of chunks in TOC.
    pub max_chunks: usize,
    /// Maximum compressed length of a single chunk.
    pub max_chunk_compressed_len: u64,
    /// Maximum uncompressed length of a single chunk.
    pub max_chunk_uncompressed_len: u64,
    /// Cumulative cap on hydrated bytes across reads.
    pub max_hydrated_bytes: u64,
    /// Maximum CPU work budget units.
    pub max_work_units: u64,
    /// Maximum traversal depth.
    pub max_depth: usize,
}

impl CadfLimits {
    /// Converts from [`cadf::Limits`].
    #[must_use]
    pub const fn from_cadf(limits: Limits) -> Self {
        Self {
            struct_size: size_of::<Self>(),
            max_file_size: limits.max_file_size,
            max_chunks: limits.max_chunks,
            max_chunk_compressed_len: limits.max_chunk_compressed_len,
            max_chunk_uncompressed_len: limits.max_chunk_uncompressed_len,
            max_hydrated_bytes: limits.max_hydrated_bytes,
            max_work_units: limits.max_work_units,
            max_depth: limits.max_depth,
        }
    }

    /// Validates `struct_size` and converts into [`cadf::Limits`].
    pub(crate) fn to_cadf(self) -> FfiResult<Limits> {
        validate_struct_size::<Self>("CadfLimits", self.struct_size)?;
        Ok(Limits {
            max_file_size: self.max_file_size,
            max_chunks: self.max_chunks,
            max_chunk_compressed_len: self.max_chunk_compressed_len,
            max_chunk_uncompressed_len: self.max_chunk_uncompressed_len,
            max_hydrated_bytes: self.max_hydrated_bytes,
            max_work_units: self.max_work_units,
            max_depth: self.max_depth,
        })
    }
}

/// Options for opening a `.cadf` container (`struct_size` MUST equal `sizeof(CadfLoadOptions)`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLoadOptions {
    /// Must be set to `sizeof(CadfLoadOptions)`.
    pub struct_size: usize,
    /// Optional resource limits (`NULL` uses `cadf::Limits::default()`).
    pub limits: *const CadfLimits,
    /// Optional array of supported extension names (`NULL` when `supported_extensions_len == 0`).
    pub supported_extensions: *const CadfStrView,
    /// Number of entries in `supported_extensions`.
    pub supported_extensions_len: usize,
}

/// Options for saving a `.cadf` container (`struct_size` MUST equal `sizeof(CadfSaveOptions)`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfSaveOptions {
    /// Must be set to `sizeof(CadfSaveOptions)`.
    pub struct_size: usize,
    /// Compression codec (`CADF_CODEC_RAW = 0` or `CADF_CODEC_BS_LZ4 = 1`).
    pub codec_id: u8,
    /// Superblock generation (`0` defaults to `1`).
    pub generation: u64,
    /// When `true` and saving to path, creates `<target>.bak` before rename.
    pub create_backup: bool,
    /// When `true`, `max_disposable_bytes` caps disposable cache bytes.
    pub has_max_disposable_bytes: bool,
    /// Maximum disposable cache bytes when `has_max_disposable_bytes` is `true`.
    pub max_disposable_bytes: u64,
    /// Optional cooperative cancellation token (`NULL` for non-cancellable save).
    pub cancel_token: *const CadfCancelToken,
}

/// Document-level metadata (`struct_size` MUST equal `sizeof(CadfMetadata)`).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfMetadata {
    /// Must be set to `sizeof(CadfMetadata)`.
    pub struct_size: usize,
    /// Drawing measurement units (`0..=14`, matching `cadf::Units`).
    pub units: u16,
    /// Linear display precision (decimal places).
    pub linear_precision: u8,
    /// Angular display precision (decimal places).
    pub angular_precision: u8,
    /// Global default linetype scale (`> 0.0`).
    pub default_ltscale: f64,
    /// Default text height (`>= 0.0`).
    pub default_text_height: f64,
}

/// Common per-entity properties and sparse overrides.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfCommonProps {
    /// Persistent nonzero entity identifier.
    pub entity_id: u64,
    /// Painter's draw order (`ACAD_SORTENTS`).
    pub draw_order: u32,
    /// Owning layer identifier.
    pub layer_id: u32,
    /// Entity bitflags (`CADF_ENTITY_FLAG_*`).
    pub flags: u16,
    /// Whether `color` override is set (`false` = ByLayer).
    pub has_color: bool,
    /// Sparse per-entity color override.
    pub color: CadfColor,
    /// Whether `linetype_id` override is set.
    pub has_linetype_id: bool,
    /// Sparse per-entity linetype override.
    pub linetype_id: u32,
    /// Whether `lineweight` override is set.
    pub has_lineweight: bool,
    /// Sparse per-entity lineweight override.
    pub lineweight: i16,
    /// Whether `ltscale` override is set.
    pub has_ltscale: bool,
    /// Sparse per-entity linetype scale override (`> 0.0`).
    pub ltscale: f64,
    /// Whether `transparency` override is set.
    pub has_transparency: bool,
    /// Sparse per-entity transparency (`0..=255`).
    pub transparency: u8,
}

impl CadfCommonProps {
    /// Converts from [`cadf::CommonProps`].
    #[must_use]
    pub fn from_cadf(c: &CommonProps) -> Self {
        Self {
            entity_id: c.entity_id.0,
            draw_order: c.draw_order,
            layer_id: c.layer_id.0,
            flags: c.flags,
            has_color: c.color.is_some(),
            color: c
                .color
                .map(CadfColor::from_cadf)
                .unwrap_or(CadfColor::from_cadf(Color::ByLayer)),
            has_linetype_id: c.linetype_id.is_some(),
            linetype_id: c.linetype_id.map_or(0, |id| id.0),
            has_lineweight: c.lineweight.is_some(),
            lineweight: c.lineweight.unwrap_or(0),
            has_ltscale: c.ltscale.is_some(),
            ltscale: c.ltscale.unwrap_or(1.0),
            has_transparency: c.transparency.is_some(),
            transparency: c.transparency.unwrap_or(0),
        }
    }

    /// Converts into validated [`cadf::CommonProps`].
    pub(crate) fn to_cadf(self) -> FfiResult<CommonProps> {
        let entity_id = EntityId::new(self.entity_id).map_err(FfiError::from)?;
        let color = if self.has_color {
            Some(self.color.to_cadf()?)
        } else {
            None
        };
        let props = CommonProps {
            entity_id,
            draw_order: self.draw_order,
            layer_id: LayerId(self.layer_id),
            flags: self.flags,
            color,
            linetype_id: self.has_linetype_id.then_some(LinetypeId(self.linetype_id)),
            lineweight: self.has_lineweight.then_some(self.lineweight),
            ltscale: self.has_ltscale.then_some(self.ltscale),
            transparency: self.has_transparency.then_some(self.transparency),
        };
        props.validate().map_err(FfiError::from)?;
        Ok(props)
    }
}

/// Layer table entry descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLayerInfo {
    /// Unique layer identifier.
    pub id: u32,
    /// Borrowed UTF-8 layer name.
    pub name: CadfStrView,
    /// Default layer color.
    pub color: CadfColor,
    /// Default linetype identifier.
    pub linetype_id: u32,
    /// Lineweight in hundredths of a millimeter.
    pub lineweight: i16,
    /// Layer flags (`CADF_LAYER_FLAG_*`).
    pub flags: u16,
}

/// Linetype table entry descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLinetypeInfo {
    /// Unique linetype identifier.
    pub id: u32,
    /// Borrowed UTF-8 linetype name.
    pub name: CadfStrView,
    /// Borrowed UTF-8 linetype description.
    pub description: CadfStrView,
    /// Pointer to dash/gap segment lengths (`NULL` allowed when `dashes_len == 0`).
    pub dashes_ptr: *const f64,
    /// Number of dash/gap segments.
    pub dashes_len: usize,
}

/// Text style table entry descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfTextStyleInfo {
    /// Unique text style identifier.
    pub id: u32,
    /// Borrowed UTF-8 text style name.
    pub name: CadfStrView,
    /// Borrowed UTF-8 font family or file name.
    pub font: CadfStrView,
    /// Fixed text height (`>= 0.0`).
    pub fixed_height: f64,
    /// Horizontal width factor (`> 0.0`).
    pub width_factor: f64,
    /// Oblique angle in radians.
    pub oblique_angle: f64,
}

/// Block definition table entry descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfBlockDefInfo {
    /// Unique block identifier.
    pub id: u32,
    /// Borrowed UTF-8 block name.
    pub name: CadfStrView,
    /// Block insertion base point `[x, y, z]`.
    pub base_point: [f64; 3],
    /// Local axis-aligned bounding box.
    pub local_aabb: CadfAabb3,
    /// Dedicated space identifier holding the block's entities.
    pub space_id: u32,
}

/// Layout table entry descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLayoutInfo {
    /// Unique space identifier for this layout.
    pub space_id: u32,
    /// Borrowed UTF-8 layout name.
    pub name: CadfStrView,
    /// Layout kind (`CADF_SPACE_KIND_MODEL = 0` or `CADF_SPACE_KIND_PAPER = 1`).
    pub kind: u8,
    /// Drawing extents of the layout.
    pub extents: CadfAabb3,
    /// Whether this layout is the active sheet.
    pub active: bool,
}

/// Drawing space summary descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfSpaceInfo {
    /// Space identifier.
    pub space_id: u32,
    /// Space classification (`CADF_SPACE_KIND_MODEL`, `PAPER`, or `BLOCK`).
    pub kind: u8,
    /// Borrowed UTF-8 name (layout or block name, or empty if unnamed).
    pub name: CadfStrView,
    /// Number of core entities currently stored in this space.
    pub entity_count: usize,
}

/// Sparse `(vertex_index, bulge)` entry for `LwPolyline` and `HatchLoop`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfBulgeEntry {
    /// Zero-based vertex index within the polyline or loop.
    pub vertex_index: u32,
    /// Tangent of one-fourth of the included arc angle.
    pub bulge: f64,
}

/// Sparse `(vertex_index, start_width, end_width)` entry for `LwPolyline`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfWidthEntry {
    /// Zero-based vertex index within the polyline.
    pub vertex_index: u32,
    /// Segment starting width (`>= 0.0`).
    pub start_width: f64,
    /// Segment ending width (`>= 0.0`).
    pub end_width: f64,
}

/// SoA batch for `Point` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfPointBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// 3D point coordinates `[x, y, z]` of length `count`.
    pub positions: *const [f64; 3],
}

/// SoA batch for `Line` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLineBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Start points `[x, y, z]` of length `count`.
    pub starts: *const [f64; 3],
    /// End points `[x, y, z]` of length `count`.
    pub ends: *const [f64; 3],
}

/// SoA batch for `Circle` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfCircleBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Center points `[x, y, z]` of length `count`.
    pub centers: *const [f64; 3],
    /// Radii (`>= 0.0`) of length `count`.
    pub radii: *const f64,
    /// Optional per-entity flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count` (`NULL` when `has_extrusion == NULL`).
    pub extrusions: *const [f64; 3],
}

/// SoA batch for `Arc` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfArcBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Center points `[x, y, z]` of length `count`.
    pub centers: *const [f64; 3],
    /// Radii (`>= 0.0`) of length `count`.
    pub radii: *const f64,
    /// Start angles in radians CCW of length `count`.
    pub start_angles: *const f64,
    /// End angles in radians CCW of length `count`.
    pub end_angles: *const f64,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
}

/// SoA batch for `Ellipse` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfEllipseBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Center points `[x, y, z]` of length `count`.
    pub centers: *const [f64; 3],
    /// Major axis vectors relative to center of length `count`.
    pub major_axes: *const [f64; 3],
    /// Minor-to-major axis ratios (`>= 0.0`) of length `count`.
    pub minor_ratios: *const f64,
    /// Start parameters in radians of length `count`.
    pub start_params: *const f64,
    /// End parameters in radians of length `count`.
    pub end_params: *const f64,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
}

/// SoA batch for `Polyline3d` entities using CSR vertex offsets.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfPolyline3dBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Closed flags of length `count`.
    pub closed: *const bool,
    /// CSR offsets into `vertices` of length `count + 1`.
    pub vertex_offsets: *const u32,
    /// Contiguous 3D vertices `[x, y, z]`.
    pub vertices: *const [f64; 3],
    /// Total number of vertices in `vertices`.
    pub vertices_len: usize,
}

/// SoA batch for 2D `LwPolyline` entities using CSR offsets for vertices, bulges, and widths.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfLwPolylineBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Closed flags of length `count`.
    pub closed: *const bool,
    /// Planar OCS elevations of length `count`.
    pub elevations: *const f64,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
    /// CSR offsets into `vertices` of length `count + 1`.
    pub vertex_offsets: *const u32,
    /// Contiguous 2D planar vertices `[x, y]`.
    pub vertices: *const [f64; 2],
    /// Total number of 2D vertices in `vertices`.
    pub vertices_len: usize,
    /// Optional CSR offsets into `bulges` of length `count + 1` (`NULL` if no bulges).
    pub bulge_offsets: *const u32,
    /// Contiguous sparse bulge entries.
    pub bulges: *const CadfBulgeEntry,
    /// Total number of entries in `bulges`.
    pub bulges_len: usize,
    /// Optional CSR offsets into `widths` of length `count + 1` (`NULL` if no widths).
    pub width_offsets: *const u32,
    /// Contiguous sparse width entries.
    pub widths: *const CadfWidthEntry,
    /// Total number of entries in `widths`.
    pub widths_len: usize,
}

/// SoA batch for `Spline` entities using CSR offsets for knots, control points, and weights.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfSplineBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Polynomial degrees (`1..=64`) of length `count`.
    pub degrees: *const u16,
    /// Closed flags of length `count`.
    pub closed: *const bool,
    /// CSR offsets into `knots` of length `count + 1`.
    pub knot_offsets: *const u32,
    /// Contiguous knot values.
    pub knots: *const f64,
    /// Total number of knots.
    pub knots_len: usize,
    /// CSR offsets into `control_points` of length `count + 1`.
    pub control_point_offsets: *const u32,
    /// Contiguous 3D control points.
    pub control_points: *const [f64; 3],
    /// Total number of control points.
    pub control_points_len: usize,
    /// Optional CSR offsets into `weights` of length `count + 1` (`NULL` if non-rational).
    pub weight_offsets: *const u32,
    /// Contiguous rational weights.
    pub weights: *const f64,
    /// Total number of weights.
    pub weights_len: usize,
}

/// SoA batch for `Hatch` entities using two-level CSR offsets (hatch -> loops -> vertices/bulges).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfHatchBatch {
    /// Number of hatch entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Pattern names of length `count`.
    pub pattern_names: *const CadfStrView,
    /// Solid fill flags of length `count`.
    pub solid: *const bool,
    /// Pattern angles in radians of length `count`.
    pub angles: *const f64,
    /// Pattern scales of length `count`.
    pub scales: *const f64,
    /// Planar OCS elevations of length `count`.
    pub elevations: *const f64,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
    /// CSR offsets into loops of length `count + 1`.
    pub loop_offsets: *const u32,
    /// Total number of loops across all hatches (`loop_offsets[count]`).
    pub total_loops: usize,
    /// CSR offsets into `loop_vertices` of length `total_loops + 1`.
    pub loop_vertex_offsets: *const u32,
    /// Contiguous 2D loop vertices `[x, y]`.
    pub loop_vertices: *const [f64; 2],
    /// Total number of 2D vertices in `loop_vertices`.
    pub loop_vertices_len: usize,
    /// Optional CSR offsets into `loop_bulges` of length `total_loops + 1` (`NULL` if no bulges).
    pub loop_bulge_offsets: *const u32,
    /// Contiguous sparse loop bulge entries.
    pub loop_bulges: *const CadfBulgeEntry,
    /// Total number of entries in `loop_bulges`.
    pub loop_bulges_len: usize,
}

/// SoA batch for single-line `Text` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfTextBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Primary insertion points of length `count`.
    pub positions: *const [f64; 3],
    /// Optional alignment point flags of length `count` (`NULL` if none).
    pub has_align_point: *const bool,
    /// Optional secondary alignment points of length `count`.
    pub align_points: *const [f64; 3],
    /// Text heights (`>= 0.0`) of length `count`.
    pub heights: *const f64,
    /// Rotation angles in radians of length `count`.
    pub rotations: *const f64,
    /// UTF-8 text strings of length `count`.
    pub texts: *const CadfStrView,
    /// Referenced text style IDs of length `count`.
    pub style_ids: *const u32,
    /// Horizontal alignment codes of length `count`.
    pub h_aligns: *const u8,
    /// Vertical alignment codes of length `count`.
    pub v_aligns: *const u8,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
}

/// SoA batch for multi-line `MText` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfMTextBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Insertion points of length `count`.
    pub positions: *const [f64; 3],
    /// Reference column widths (`>= 0.0`) of length `count`.
    pub widths: *const f64,
    /// Nominal text heights (`>= 0.0`) of length `count`.
    pub heights: *const f64,
    /// Rotation angles in radians of length `count`.
    pub rotations: *const f64,
    /// UTF-8 text strings of length `count`.
    pub texts: *const CadfStrView,
    /// Referenced text style IDs of length `count`.
    pub style_ids: *const u32,
    /// Attachment point codes of length `count`.
    pub attachments: *const u8,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
}

/// SoA batch for `BlockInsert` / `MINSERT` entities.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfBlockInsertBatch {
    /// Number of entities in this batch.
    pub count: usize,
    /// Common properties array of length `count`.
    pub common: *const CadfCommonProps,
    /// Referenced block definition IDs of length `count`.
    pub block_ids: *const u32,
    /// Insertion points of length `count`.
    pub positions: *const [f64; 3],
    /// Scale factors `[sx, sy, sz]` of length `count`.
    pub scales: *const [f64; 3],
    /// Rotation angles in radians of length `count`.
    pub rotations: *const f64,
    /// Array row counts (`>= 1`) of length `count`.
    pub rows: *const u16,
    /// Array column counts (`>= 1`) of length `count`.
    pub cols: *const u16,
    /// Row spacing distances of length `count`.
    pub row_spacings: *const f64,
    /// Column spacing distances of length `count`.
    pub col_spacings: *const f64,
    /// Optional per-entity extrusion flags (`NULL` means all default `+Z`).
    pub has_extrusion: *const bool,
    /// Optional extrusion normals of length `count`.
    pub extrusions: *const [f64; 3],
}

/// Extension declaration descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfExtensionDecl {
    /// Local numeric extension identifier.
    pub id: u16,
    /// Extension major version.
    pub version_major: u16,
    /// Extension minor version.
    pub version_minor: u16,
    /// Whether this extension is required to safely open the document.
    pub required: bool,
    /// Canonical UTF-8 extension name.
    pub name: CadfStrView,
}

/// Core-readable typed reference descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CadfTypedRef {
    /// Reference kind tag (`cadf::RefKind::to_u8()`).
    pub kind: u8,
    /// Ownership strength (`0` = Hard, `1` = Soft).
    pub strength: u8,
    /// Numeric target identifier.
    pub target_id: u64,
}

impl CadfTypedRef {
    /// Converts from [`cadf::TypedRef`].
    #[must_use]
    pub const fn from_cadf(r: TypedRef) -> Self {
        Self {
            kind: r.kind.to_u8(),
            strength: r.strength.to_u8(),
            target_id: r.target_id,
        }
    }

    /// Converts into validated [`cadf::TypedRef`].
    pub(crate) fn to_cadf(self) -> FfiResult<TypedRef> {
        let strength = RefStrength::from_u8(self.strength).map_err(FfiError::from)?;
        Ok(TypedRef {
            kind: RefKind::from_u8(self.kind),
            strength,
            target_id: self.target_id,
        })
    }
}

/// Custom entity envelope descriptor for push/pull APIs.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfCustomEntityInfo {
    /// Persistent nonzero entity identifier.
    pub entity_id: u64,
    /// Local extension identifier declared in `extensions_used`.
    pub extension_id: u16,
    /// Owning space identifier.
    pub space_id: u32,
    /// Owning layer identifier.
    pub layer_id: u32,
    /// Painter's draw order.
    pub draw_order: u32,
    /// World-space 3D axis-aligned bounding box.
    pub aabb: CadfAabb3,
    /// Row-major 4x4 affine transform matrix.
    pub envelope_transform: [f64; 16],
    /// Transform policy (`0`..=`3`, matching `cadf::TransformPolicy`).
    pub transform_policy: u8,
    /// Whether `proxy_geometry_ref` is set.
    pub has_proxy_geometry_ref: bool,
    /// Optional proxy geometry chunk ID.
    pub proxy_geometry_ref: u64,
    /// Custom entity status flags (`CADF_CUSTOM_ENTITY_FLAG_*`).
    pub flags: u16,
    /// Pointer to typed references (`NULL` allowed when `refs_len == 0`).
    pub refs_ptr: *const CadfTypedRef,
    /// Number of typed references.
    pub refs_len: usize,
    /// Opaque extension-owned binary payload.
    pub payload: CadfBytesView,
}

/// Extension record descriptor for push/pull APIs.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct CadfExtensionRecordInfo {
    /// Unique record identifier.
    pub record_id: u64,
    /// Local extension identifier declared in `extensions_used`.
    pub extension_id: u16,
    /// Binding kind tag (`CADF_BINDING_DOCUMENT = 0`, `ENTITY = 1`, `MULTI_ENTITY = 2`).
    pub binding_kind: u8,
    /// On-delete policy (`0` = CascadeDelete, `1` = OrphanPreserve, `2` = RejectDelete).
    pub on_delete: u8,
    /// On-target-modify policy (`0` = PreserveAndFlagStale, `1` = DropExtension, `2` = LockTargetGeometry).
    pub on_target_modify: u8,
    /// Bound target entity IDs (`0` for document-scoped, `1` for entity, `>= 1` for multi-entity).
    pub target_ids_ptr: *const u64,
    /// Bound target canonical geometry fingerprints (parallel to `target_ids_ptr`).
    pub target_fingerprints_ptr: *const u64,
    /// Number of bound target entities.
    pub target_count: usize,
    /// Extension record flags (`CADF_EXTENSION_FLAG_*`).
    pub flags: u16,
    /// Pointer to typed references (`NULL` allowed when `refs_len == 0`).
    pub refs_ptr: *const CadfTypedRef,
    /// Number of typed references.
    pub refs_len: usize,
    /// Opaque extension-owned binary payload.
    pub payload: CadfBytesView,
}

/// Cursor-owned borrowed SoA view yielded by `cadf_space_reader_next_batch`.
///
/// Must be freed with `cadf_read_batch_free`. Entities in this batch are ordered
/// deterministically by `(draw_order, entity_id)` as indexed by `order_kinds` and
/// `order_indices`.
#[repr(C)]
pub struct CadfReadBatchView {
    /// Total number of entities in this batch across all 12 core kinds.
    pub total_count: usize,
    /// Array of length `total_count` giving `CADF_ENTITY_KIND_*` in `(draw_order, entity_id)` order.
    pub order_kinds: *const u8,
    /// Array of length `total_count` giving the index into the corresponding typed batch below.
    pub order_indices: *const u32,
    /// `Point` entities in this batch.
    pub points: CadfPointBatch,
    /// `Line` entities in this batch.
    pub lines: CadfLineBatch,
    /// `Circle` entities in this batch.
    pub circles: CadfCircleBatch,
    /// `Arc` entities in this batch.
    pub arcs: CadfArcBatch,
    /// `Ellipse` entities in this batch.
    pub ellipses: CadfEllipseBatch,
    /// `Polyline3d` entities in this batch.
    pub polylines3d: CadfPolyline3dBatch,
    /// `LwPolyline` entities in this batch.
    pub lwpolylines: CadfLwPolylineBatch,
    /// `Spline` entities in this batch.
    pub splines: CadfSplineBatch,
    /// `Hatch` entities in this batch.
    pub hatches: CadfHatchBatch,
    /// `Text` entities in this batch.
    pub texts: CadfTextBatch,
    /// `MText` entities in this batch.
    pub mtexts: CadfMTextBatch,
    /// `BlockInsert` entities in this batch.
    pub block_inserts: CadfBlockInsertBatch,
    /// Opaque Rust backing storage freed by `cadf_read_batch_free`.
    pub _backing: *mut c_void,
}

/// Validates that `actual == size_of::<T>()`, returning `CADF_ERR_ABI_MISMATCH` otherwise.
pub(crate) fn validate_struct_size<T>(type_name: &str, actual: usize) -> FfiResult<()> {
    let expected = size_of::<T>();
    if actual != expected {
        return Err(FfiError::abi_mismatch(type_name, expected, actual));
    }
    Ok(())
}

/// Converts a C `codec_id` tag into [`cadf::CodecId`].
pub(crate) fn parse_codec_id(codec_id: u8) -> FfiResult<CodecId> {
    match codec_id {
        CADF_CODEC_RAW => Ok(CodecId::Raw),
        CADF_CODEC_BS_LZ4 => Ok(CodecId::ByteStreamSplitLz4),
        other => Err(FfiError::new(
            crate::error::CadfStatus::CadfErrUnsupported,
            format!("unsupported codec_id: {other}"),
        )),
    }
}

/// Converts a C `layout_kind` tag into [`cadf::LayoutKind`].
pub(crate) fn parse_layout_kind(kind: u8) -> FfiResult<LayoutKind> {
    LayoutKind::from_u8(kind).map_err(FfiError::from)
}

/// Converts a C `transform_policy` tag into [`cadf::TransformPolicy`].
pub(crate) fn parse_transform_policy(tag: u8) -> FfiResult<TransformPolicy> {
    TransformPolicy::from_u8(tag).map_err(FfiError::from)
}

/// Converts C binding fields into [`cadf::BindingKind`].
///
/// # Safety
/// When `target_count > 0`, `target_ids_ptr` and `target_fingerprints_ptr` must be valid for
/// `target_count` elements.
pub(crate) unsafe fn parse_binding_kind(
    binding_kind: u8,
    on_delete: u8,
    on_target_modify: u8,
    target_ids_ptr: *const u64,
    target_fingerprints_ptr: *const u64,
    target_count: usize,
) -> FfiResult<BindingKind> {
    match binding_kind {
        CADF_BINDING_DOCUMENT => Ok(BindingKind::DocumentScoped),
        CADF_BINDING_ENTITY => {
            if target_count != 1 {
                return Err(FfiError::invalid_arg(
                    "EntityAttached binding requires target_count == 1",
                ));
            }
            if target_ids_ptr.is_null() || target_fingerprints_ptr.is_null() {
                return Err(FfiError::null_ptr("target_ids_ptr/target_fingerprints_ptr"));
            }
            // SAFETY: non-null and target_count == 1 per caller contract.
            let target_id = unsafe { *target_ids_ptr };
            // SAFETY: non-null and target_count == 1 per caller contract.
            let target_fingerprint = unsafe { *target_fingerprints_ptr };
            Ok(BindingKind::EntityAttached {
                target_id: EntityId::new(target_id).map_err(FfiError::from)?,
                on_delete: OnDeletePolicy::from_u8(on_delete).map_err(FfiError::from)?,
                target_fingerprint,
                on_target_modify: OnTargetModifyPolicy::from_u8(on_target_modify)
                    .map_err(FfiError::from)?,
            })
        }
        CADF_BINDING_MULTI_ENTITY => {
            if target_count == 0 {
                return Err(FfiError::invalid_arg(
                    "MultiEntityAttached binding requires target_count >= 1",
                ));
            }
            if target_ids_ptr.is_null() || target_fingerprints_ptr.is_null() {
                return Err(FfiError::null_ptr("target_ids_ptr/target_fingerprints_ptr"));
            }
            // SAFETY: non-null and valid for `target_count` elements per caller contract.
            let raw_ids = unsafe { slice::from_raw_parts(target_ids_ptr, target_count) };
            // SAFETY: non-null and valid for `target_count` elements per caller contract.
            let raw_fps = unsafe { slice::from_raw_parts(target_fingerprints_ptr, target_count) };
            let mut target_ids = Vec::with_capacity(target_count);
            for &id in raw_ids {
                target_ids.push(EntityId::new(id).map_err(FfiError::from)?);
            }
            Ok(BindingKind::MultiEntityAttached {
                target_ids,
                on_any_delete: OnDeletePolicy::from_u8(on_delete).map_err(FfiError::from)?,
                target_fingerprints: raw_fps.to_vec(),
                on_target_modify: OnTargetModifyPolicy::from_u8(on_target_modify)
                    .map_err(FfiError::from)?,
            })
        }
        other => Err(FfiError::invalid_arg(format!(
            "invalid binding_kind tag: {other}"
        ))),
    }
}

/// Safely reads a C array slice, allowing `ptr == NULL` only when `len == 0`.
///
/// # Safety
/// When `len > 0`, `ptr` must be non-null, properly aligned, and valid for `len` reads.
pub(crate) unsafe fn read_slice<'a, T>(
    ptr: *const T,
    len: usize,
    name: &str,
) -> FfiResult<&'a [T]> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(FfiError::null_ptr(name));
    }
    // SAFETY: checked non-null and caller guarantees validity for `len` elements.
    Ok(unsafe { slice::from_raw_parts(ptr, len) })
}

/// Safely reads an optional per-entity extrusion pair.
///
/// # Safety
/// If `has_extrusion` is non-null, both `has_extrusion` and `extrusions` must be valid for `count`
/// elements.
pub(crate) unsafe fn read_extrusions(
    has_extrusion: *const bool,
    extrusions: *const [f64; 3],
    count: usize,
) -> FfiResult<Vec<Option<[f64; 3]>>> {
    if count == 0 || has_extrusion.is_null() {
        return Ok(vec![None; count]);
    }
    if extrusions.is_null() {
        return Err(FfiError::null_ptr("extrusions"));
    }
    // SAFETY: caller guarantees validity for `count` elements.
    let flags = unsafe { slice::from_raw_parts(has_extrusion, count) };
    // SAFETY: caller guarantees validity for `count` elements.
    let normals = unsafe { slice::from_raw_parts(extrusions, count) };
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        out.push(if flags[i] { Some(normals[i]) } else { None });
    }
    Ok(out)
}
