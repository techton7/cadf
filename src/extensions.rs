//! Extension preservation, [`CustomEntityEnvelope`], cross-version reconciliation,
//! and iterative referential integrity / `PURGE` protection for CADF v0.1 (Slice 1.4).
//!
//! Enforces all five binary extension-preservation invariants without parsing opaque
//! extension payloads:
//! 1. O(1) capability gating via `extensions_used` / `extensions_required`
//! 2. [`CustomEntityEnvelope`] foreign-transform tracking (`envelope_transform`, `aabb`,
//!    [`CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED`]) to prevent stale R-tree bounding boxes
//! 3. [`BindingKind`] + [`OnDeletePolicy`] writer garbage collection to prevent orphaned extensions
//! 4. `target_fingerprint` + [`OnTargetModifyPolicy`] + [`EXTENSION_FLAG_STALE_BINDING`]
//!    to detect silent binding drift
//! 5. Core-readable [`TypedRef`] (`Hard` / `Soft`) tables with strictly iterative, cycle-safe
//!    reachability traversal for `PURGE` protection and O(E) referential integrity verification

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::String;
use alloc::vec::Vec;

use crate::container::ExtensionDecl;
use crate::error::{Error, Result};
use crate::limits::{try_u64_to_usize, try_vec_with_capacity, Limits, WorkBudget};
use crate::schema::{canonical_geometry_fingerprint, Aabb3, Entity, EntityGeometry, EntityId};
use crate::tables::{
    validate_finite_f64, BlockId, CoreTables, LayerId, LinetypeId, SpaceId, TextStyleId,
};

/// Four-byte magic prefix for an encoded CADF extensions chunk.
pub const EXTENSIONS_MAGIC: [u8; 4] = *b"CEXT";

/// Wire schema version for CADF v0.1 extensions chunks.
pub const EXTENSIONS_VERSION: u16 = 1;

/// Flag on [`CustomEntityEnvelope::flags`] indicating a foreign editor applied a transform
/// to the envelope without re-evaluating `payload_bytes`.
pub const CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED: u16 = 0x0001;

/// Flag on [`CustomEntityEnvelope::flags`] indicating the envelope's policy was
/// [`TransformPolicy::InvalidateOnTransform`] and a foreign transform invalidated its cached state.
pub const CUSTOM_ENTITY_FLAG_INVALIDATED: u16 = 0x0002;

/// Flag on [`ExtensionRecord::flags`] indicating a bound core entity's canonical geometry
/// changed while preserving `payload_bytes` and the original `target_fingerprint`.
pub const EXTENSION_FLAG_STALE_BINDING: u16 = 0x0001;

/// Row-major 4x4 identity affine transform matrix.
pub const IDENTITY_TRANSFORM: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, //
    0.0, 1.0, 0.0, 0.0, //
    0.0, 0.0, 1.0, 0.0, //
    0.0, 0.0, 0.0, 1.0,
];

/// Maximum extension declarations allowed in an [`ExtensionStore`].
const MAX_EXTENSIONS: usize = 4096;

/// Maximum custom entity envelopes allowed in a single extensions chunk.
const MAX_CUSTOM_ENTITIES: usize = 1_000_000;

/// Maximum extension records allowed in a single extensions chunk.
const MAX_EXTENSION_RECORDS: usize = 1_000_000;

/// Maximum typed references allowed on a single custom entity or extension record.
const MAX_REFS_PER_ITEM: usize = 65_536;

/// Maximum target entity IDs allowed on a single [`BindingKind::MultiEntityAttached`].
const MAX_MULTI_TARGETS: usize = 65_536;

/// Maximum opaque payload byte length per custom entity or extension record (64 MiB).
const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

/// Semantic target kind of a core-readable [`TypedRef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefKind {
    /// Reference to a [`crate::tables::Layer`] (`1`).
    Layer,
    /// Reference to a [`crate::tables::BlockDefinition`] (`2`).
    BlockDef,
    /// Reference to a [`crate::tables::Linetype`] (`3`).
    Linetype,
    /// Reference to a [`crate::tables::TextStyle`] (`4`).
    TextStyle,
    /// Reference to a dimension style (`5`, reserved for v0.2).
    DimStyle,
    /// Reference to a core or custom [`EntityId`] (`6`).
    Entity,
    /// Reference to a binary large object chunk / hash identifier (`7`).
    BlobHash,
    /// Forward-compatible unknown reference kind tag.
    Unknown(u8),
}

impl RefKind {
    /// Converts this [`RefKind`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Layer => 1,
            Self::BlockDef => 2,
            Self::Linetype => 3,
            Self::TextStyle => 4,
            Self::DimStyle => 5,
            Self::Entity => 6,
            Self::BlobHash => 7,
            Self::Unknown(v) => v,
        }
    }

    /// Decodes a wire `u8` tag into a [`RefKind`].
    #[must_use]
    pub const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Layer,
            2 => Self::BlockDef,
            3 => Self::Linetype,
            4 => Self::TextStyle,
            5 => Self::DimStyle,
            6 => Self::Entity,
            7 => Self::BlobHash,
            other => Self::Unknown(other),
        }
    }
}

/// Ownership strength of a [`TypedRef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RefStrength {
    /// Strong ownership reference (`0`): protects target from `PURGE` and requires referential integrity.
    Hard,
    /// Weak pointer reference (`1`): does not block `PURGE`.
    Soft,
}

impl RefStrength {
    /// Converts this [`RefStrength`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Hard => 0,
            Self::Soft => 1,
        }
    }

    /// Decodes a wire `u8` tag into a [`RefStrength`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Hard),
            1 => Ok(Self::Soft),
            _ => Err(Error::InvalidData("invalid RefStrength tag")),
        }
    }
}

/// Core-readable typed reference declared by an extension or custom entity envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TypedRef {
    /// Semantic kind of target referenced by `target_id`.
    pub kind: RefKind,
    /// Whether this reference is `Hard` (purge-protecting) or `Soft`.
    pub strength: RefStrength,
    /// Numeric identifier of the referenced target.
    pub target_id: u64,
}

/// Transform policy governing how foreign editors may transform a [`CustomEntityEnvelope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransformPolicy {
    /// Foreign editors MUST NOT transform this envelope (`0`).
    Immutable,
    /// Foreign editors may apply rigid 2D transforms (`1`).
    Rigid2D,
    /// Foreign editors may apply general 3D affine transforms (`2`).
    Affine3D,
    /// Foreign editors may transform the envelope, which marks it invalidated (`3`).
    InvalidateOnTransform,
}

impl TransformPolicy {
    /// Converts this [`TransformPolicy`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::Immutable => 0,
            Self::Rigid2D => 1,
            Self::Affine3D => 2,
            Self::InvalidateOnTransform => 3,
        }
    }

    /// Decodes a wire `u8` tag into a [`TransformPolicy`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Immutable),
            1 => Ok(Self::Rigid2D),
            2 => Ok(Self::Affine3D),
            3 => Ok(Self::InvalidateOnTransform),
            _ => Err(Error::InvalidData("invalid TransformPolicy tag")),
        }
    }
}

/// Core-readable envelope wrapping an opaque custom entity payload.
///
/// Allows older or foreign editors to spatially index, layer-filter, draw-order sort,
/// protect hard references, and safely transform custom entities without parsing
/// `payload_bytes`.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomEntityEnvelope {
    /// Persistent nonzero entity identifier.
    pub entity_id: EntityId,
    /// Local extension identifier declared in `extensions_used`.
    pub extension_id: u16,
    /// Owning drawing space identifier.
    pub space_id: SpaceId,
    /// Owning layer identifier.
    pub layer_id: LayerId,
    /// Painter's draw order (`ACAD_SORTENTS`).
    pub draw_order: u32,
    /// World-space 3D axis-aligned bounding box used for spatial tiling and R-tree indexing.
    pub aabb: Aabb3,
    /// Row-major 4x4 affine transform accumulated by foreign editors (identity by default).
    pub envelope_transform: [f64; 16],
    /// Policy governing foreign transforms.
    pub transform_policy: TransformPolicy,
    /// Optional `chunk_id` pointing to core proxy geometry for fallback rendering.
    pub proxy_geometry_ref: Option<u64>,
    /// Envelope status flags (e.g. [`CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED`]).
    pub flags: u16,
    /// Core-readable typed references for `PURGE` protection and integrity verification.
    pub refs: Vec<TypedRef>,
    /// Opaque extension-owned binary payload (never mutated by foreign editors).
    pub payload_bytes: Vec<u8>,
}

impl CustomEntityEnvelope {
    /// Validates all structural, finiteness, and budget invariants of this envelope.
    pub fn validate(&self) -> Result<()> {
        let _ = EntityId::new(self.entity_id.0)?;
        self.aabb.validate()?;
        validate_finite_matrix4(self.envelope_transform, "custom_entity.envelope_transform")?;
        if self.refs.len() > MAX_REFS_PER_ITEM {
            return Err(Error::BudgetExceeded {
                resource: "custom_entity_refs",
                limit: MAX_REFS_PER_ITEM as u64,
                requested: self.refs.len() as u64,
            });
        }
        if self.payload_bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::BudgetExceeded {
                resource: "custom_entity_payload_bytes",
                limit: MAX_PAYLOAD_BYTES as u64,
                requested: self.payload_bytes.len() as u64,
            });
        }
        Ok(())
    }

    /// Applies a foreign editor transform (`matrix`, row-major 4x4 affine) to this envelope
    /// without touching `payload_bytes`.
    ///
    /// Behavior by [`TransformPolicy`]:
    /// - [`TransformPolicy::Immutable`]: returns `Err(Error::InvalidData(_))` and leaves `self` unchanged.
    /// - [`TransformPolicy::Rigid2D`] / [`TransformPolicy::Affine3D`]: composes
    ///   `envelope_transform = matrix * envelope_transform`, updates `aabb` from
    ///   `transformed_proxy_aabb` (or by transforming all 8 corners of `self.aabb` by `matrix`),
    ///   sets [`CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED`], and leaves `payload_bytes` byte-identical.
    /// - [`TransformPolicy::InvalidateOnTransform`]: performs the same transform composition and
    ///   AABB update while preserving `payload_bytes`, and sets both
    ///   [`CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED`] and [`CUSTOM_ENTITY_FLAG_INVALIDATED`] so the
    ///   owning extension deterministically detects invalidation on reopen while keeping the R-tree valid.
    pub fn apply_foreign_transform(
        &mut self,
        matrix: [f64; 16],
        transformed_proxy_aabb: Option<Aabb3>,
    ) -> Result<()> {
        self.validate()?;
        validate_finite_matrix4(matrix, "foreign_transform.matrix")?;

        if self.transform_policy == TransformPolicy::Immutable {
            return Err(Error::InvalidData(
                "cannot transform CustomEntityEnvelope with TransformPolicy::Immutable",
            ));
        }

        let next_transform = mat4_mul_finite(matrix, self.envelope_transform)?;
        let next_aabb = match transformed_proxy_aabb {
            Some(proxy_aabb) => {
                proxy_aabb.validate()?;
                proxy_aabb
            }
            None => transform_aabb_by_mat4(&self.aabb, matrix)?,
        };

        self.envelope_transform = next_transform;
        self.aabb = next_aabb;
        self.flags |= CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED;
        if self.transform_policy == TransformPolicy::InvalidateOnTransform {
            self.flags |= CUSTOM_ENTITY_FLAG_INVALIDATED;
        }
        Ok(())
    }
}

/// Policy executed on save when a bound core entity is deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnDeletePolicy {
    /// Drop the extension record automatically on save (`0`).
    CascadeDelete,
    /// Keep the extension record as an orphan (`1`).
    OrphanPreserve,
    /// Refuse deletion and fail reconciliation (`2`).
    RejectDelete,
}

impl OnDeletePolicy {
    /// Converts this [`OnDeletePolicy`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::CascadeDelete => 0,
            Self::OrphanPreserve => 1,
            Self::RejectDelete => 2,
        }
    }

    /// Decodes a wire `u8` tag into an [`OnDeletePolicy`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::CascadeDelete),
            1 => Ok(Self::OrphanPreserve),
            2 => Ok(Self::RejectDelete),
            _ => Err(Error::InvalidData("invalid OnDeletePolicy tag")),
        }
    }
}

/// Policy executed on save when a bound core entity's canonical geometry fingerprint changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OnTargetModifyPolicy {
    /// Preserve `payload_bytes` and original `target_fingerprint`, setting [`EXTENSION_FLAG_STALE_BINDING`] (`0`).
    PreserveAndFlagStale,
    /// Drop the extension record on save (`1`).
    DropExtension,
    /// Reject geometry modification unless explicitly overridden (`2`).
    LockTargetGeometry,
}

impl OnTargetModifyPolicy {
    /// Converts this [`OnTargetModifyPolicy`] to its wire `u8` tag.
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        match self {
            Self::PreserveAndFlagStale => 0,
            Self::DropExtension => 1,
            Self::LockTargetGeometry => 2,
        }
    }

    /// Decodes a wire `u8` tag into an [`OnTargetModifyPolicy`].
    pub const fn from_u8(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::PreserveAndFlagStale),
            1 => Ok(Self::DropExtension),
            2 => Ok(Self::LockTargetGeometry),
            _ => Err(Error::InvalidData("invalid OnTargetModifyPolicy tag")),
        }
    }
}

/// Lifecycle binding header attached to an [`ExtensionRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingKind {
    /// Document-level extension not bound to any specific core entity (`tag = 0`).
    DocumentScoped,
    /// Bound to a single core entity (`tag = 1`).
    EntityAttached {
        /// Target core entity identifier.
        target_id: EntityId,
        /// Policy applied when `target_id` is deleted.
        on_delete: OnDeletePolicy,
        /// `xxHash3-64` canonical geometry fingerprint at last sync.
        target_fingerprint: u64,
        /// Policy applied when `target_id`'s geometry changes.
        on_target_modify: OnTargetModifyPolicy,
    },
    /// Bound to multiple core entities (`tag = 2`).
    MultiEntityAttached {
        /// Target core entity identifiers (must match `target_fingerprints.len()`).
        target_ids: Vec<EntityId>,
        /// Policy applied when any target in `target_ids` is deleted.
        on_any_delete: OnDeletePolicy,
        /// `xxHash3-64` canonical geometry fingerprints at last sync (parallel to `target_ids`).
        target_fingerprints: Vec<u64>,
        /// Policy applied when any target's geometry changes.
        on_target_modify: OnTargetModifyPolicy,
    },
}

impl BindingKind {
    /// Validates structural invariants of this binding header.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::DocumentScoped => Ok(()),
            Self::EntityAttached { target_id, .. } => {
                let _ = EntityId::new(target_id.0)?;
                Ok(())
            }
            Self::MultiEntityAttached {
                target_ids,
                target_fingerprints,
                ..
            } => {
                if target_ids.is_empty() {
                    return Err(Error::InvalidData(
                        "MultiEntityAttached must reference at least one target_id",
                    ));
                }
                if target_ids.len() > MAX_MULTI_TARGETS {
                    return Err(Error::BudgetExceeded {
                        resource: "multi_entity_targets",
                        limit: MAX_MULTI_TARGETS as u64,
                        requested: target_ids.len() as u64,
                    });
                }
                if target_ids.len() != target_fingerprints.len() {
                    return Err(Error::InvalidData(
                        "MultiEntityAttached target_ids and target_fingerprints lengths differ",
                    ));
                }
                for &tid in target_ids {
                    let _ = EntityId::new(tid.0)?;
                }
                Ok(())
            }
        }
    }
}

/// Extension record carrying lifecycle binding metadata, typed references, and opaque payload bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionRecord {
    /// Unique identifier for this extension record.
    pub record_id: u64,
    /// Local extension identifier declared in `extensions_used`.
    pub extension_id: u16,
    /// Lifecycle and geometry-drift binding header.
    pub binding: BindingKind,
    /// Extension record flags (e.g. [`EXTENSION_FLAG_STALE_BINDING`]).
    pub flags: u16,
    /// Core-readable typed references for `PURGE` protection and integrity checks.
    pub refs: Vec<TypedRef>,
    /// Opaque extension-owned binary payload.
    pub payload_bytes: Vec<u8>,
}

impl ExtensionRecord {
    /// Validates structural and budget invariants of this record.
    pub fn validate(&self) -> Result<()> {
        self.binding.validate()?;
        if self.refs.len() > MAX_REFS_PER_ITEM {
            return Err(Error::BudgetExceeded {
                resource: "extension_record_refs",
                limit: MAX_REFS_PER_ITEM as u64,
                requested: self.refs.len() as u64,
            });
        }
        if self.payload_bytes.len() > MAX_PAYLOAD_BYTES {
            return Err(Error::BudgetExceeded {
                resource: "extension_record_payload_bytes",
                limit: MAX_PAYLOAD_BYTES as u64,
                requested: self.payload_bytes.len() as u64,
            });
        }
        Ok(())
    }
}

/// Complete extension store serialized into a CADF `Extension` chunk.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExtensionStore {
    /// All extensions present in this store.
    pub extensions_used: Vec<ExtensionDecl>,
    /// Strict subset of `extensions_used` IDs required to safely open the document.
    pub extensions_required: Vec<u16>,
    /// All live [`CustomEntityEnvelope`] instances.
    pub custom_entities: Vec<CustomEntityEnvelope>,
    /// All live [`ExtensionRecord`] instances.
    pub records: Vec<ExtensionRecord>,
}

impl ExtensionStore {
    /// Validates extension declaration invariants (`extensions_required ⊆ extensions_used`),
    /// uniqueness of IDs, and every custom entity and extension record.
    pub fn validate(&self) -> Result<()> {
        if self.extensions_used.len() > MAX_EXTENSIONS {
            return Err(Error::BudgetExceeded {
                resource: "extensions_used",
                limit: MAX_EXTENSIONS as u64,
                requested: self.extensions_used.len() as u64,
            });
        }
        let mut declared_ids = BTreeSet::new();
        for ext in &self.extensions_used {
            if ext.name.is_empty() {
                return Err(Error::InvalidData("extension name must not be empty"));
            }
            let _ = u16::try_from(ext.name.len())
                .map_err(|_| Error::InvalidData("extension name exceeds u16 length"))?;
            if !declared_ids.insert(ext.id) {
                return Err(Error::InvalidData(
                    "duplicate extension id in extensions_used",
                ));
            }
        }

        let mut req_seen = BTreeSet::new();
        for &req_id in &self.extensions_required {
            if !declared_ids.contains(&req_id) {
                return Err(Error::InvalidData(
                    "extensions_required references undeclared extension id",
                ));
            }
            if !req_seen.insert(req_id) {
                return Err(Error::InvalidData(
                    "duplicate extension id in extensions_required",
                ));
            }
        }

        if self.custom_entities.len() > MAX_CUSTOM_ENTITIES {
            return Err(Error::BudgetExceeded {
                resource: "custom_entities",
                limit: MAX_CUSTOM_ENTITIES as u64,
                requested: self.custom_entities.len() as u64,
            });
        }
        let mut seen_custom_ids = BTreeSet::new();
        for env in &self.custom_entities {
            env.validate()?;
            if !declared_ids.contains(&env.extension_id) {
                return Err(Error::InvalidData(
                    "custom entity references undeclared extension_id",
                ));
            }
            if !seen_custom_ids.insert(env.entity_id) {
                return Err(Error::InvalidData("duplicate custom entity_id"));
            }
        }

        if self.records.len() > MAX_EXTENSION_RECORDS {
            return Err(Error::BudgetExceeded {
                resource: "extension_records",
                limit: MAX_EXTENSION_RECORDS as u64,
                requested: self.records.len() as u64,
            });
        }
        let mut seen_record_ids = BTreeSet::new();
        for rec in &self.records {
            rec.validate()?;
            if !declared_ids.contains(&rec.extension_id) {
                return Err(Error::InvalidData(
                    "extension record references undeclared extension_id",
                ));
            }
            if !seen_record_ids.insert(rec.record_id) {
                return Err(Error::InvalidData("duplicate extension record_id"));
            }
        }

        Ok(())
    }

    /// Encodes this [`ExtensionStore`] into deterministic little-endian binary bytes.
    pub fn encode(&self) -> Result<Vec<u8>> {
        encode_extensions_chunk(self)
    }

    /// Decodes an [`ExtensionStore`] from binary bytes with full validation and DoS bounds.
    pub fn decode(bytes: &[u8], limits: &Limits, budget: &mut WorkBudget) -> Result<Self> {
        decode_extensions_chunk(bytes, limits, budget)
    }
}

/// Encodes an [`ExtensionStore`] into a deterministic little-endian binary chunk payload.
pub fn encode_extensions_chunk(store: &ExtensionStore) -> Result<Vec<u8>> {
    store.validate()?;

    let mut extensions_used: Vec<&ExtensionDecl> = store.extensions_used.iter().collect();
    extensions_used.sort_unstable_by_key(|e| e.id);
    let mut extensions_required = store.extensions_required.clone();
    extensions_required.sort_unstable();
    let mut custom_entities: Vec<&CustomEntityEnvelope> = store.custom_entities.iter().collect();
    custom_entities.sort_unstable_by_key(|c| c.entity_id);
    let mut records: Vec<&ExtensionRecord> = store.records.iter().collect();
    records.sort_unstable_by_key(|r| r.record_id);

    let mut out = Vec::new();
    out.extend_from_slice(&EXTENSIONS_MAGIC);
    out.extend_from_slice(&EXTENSIONS_VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());

    // extensions_used
    let used_count = u32::try_from(extensions_used.len())
        .map_err(|_| Error::InvalidData("extensions_used count exceeds u32"))?;
    out.extend_from_slice(&used_count.to_le_bytes());
    for ext in extensions_used {
        let name_len = u16::try_from(ext.name.len())
            .map_err(|_| Error::InvalidData("extension name exceeds u16"))?;
        out.extend_from_slice(&ext.id.to_le_bytes());
        out.extend_from_slice(&ext.version_major.to_le_bytes());
        out.extend_from_slice(&ext.version_minor.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(ext.name.as_bytes());
    }

    // extensions_required
    let req_count = u32::try_from(extensions_required.len())
        .map_err(|_| Error::InvalidData("extensions_required count exceeds u32"))?;
    out.extend_from_slice(&req_count.to_le_bytes());
    for req_id in extensions_required {
        out.extend_from_slice(&req_id.to_le_bytes());
    }

    // custom_entities
    let custom_count = u32::try_from(custom_entities.len())
        .map_err(|_| Error::InvalidData("custom_entities count exceeds u32"))?;
    out.extend_from_slice(&custom_count.to_le_bytes());
    for env in custom_entities {
        out.extend_from_slice(&env.entity_id.0.to_le_bytes());
        out.extend_from_slice(&env.extension_id.to_le_bytes());
        out.extend_from_slice(&env.flags.to_le_bytes());
        out.extend_from_slice(&env.space_id.0.to_le_bytes());
        out.extend_from_slice(&env.layer_id.0.to_le_bytes());
        out.extend_from_slice(&env.draw_order.to_le_bytes());
        out.push(env.transform_policy.to_u8());
        if let Some(proxy_chunk_id) = env.proxy_geometry_ref {
            out.push(1);
            out.extend_from_slice(&proxy_chunk_id.to_le_bytes());
        } else {
            out.push(0);
        }
        for v in env.aabb.min {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in env.aabb.max {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in env.envelope_transform {
            out.extend_from_slice(&v.to_le_bytes());
        }
        encode_typed_refs(&env.refs, &mut out)?;
        let payload_len = u32::try_from(env.payload_bytes.len())
            .map_err(|_| Error::InvalidData("custom entity payload exceeds u32"))?;
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&env.payload_bytes);
    }

    // records
    let rec_count = u32::try_from(records.len())
        .map_err(|_| Error::InvalidData("extension records count exceeds u32"))?;
    out.extend_from_slice(&rec_count.to_le_bytes());
    for rec in records {
        out.extend_from_slice(&rec.record_id.to_le_bytes());
        out.extend_from_slice(&rec.extension_id.to_le_bytes());
        out.extend_from_slice(&rec.flags.to_le_bytes());
        encode_binding(&rec.binding, &mut out)?;
        encode_typed_refs(&rec.refs, &mut out)?;
        let payload_len = u32::try_from(rec.payload_bytes.len())
            .map_err(|_| Error::InvalidData("extension record payload exceeds u32"))?;
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&rec.payload_bytes);
    }

    Ok(out)
}

/// Decodes an [`ExtensionStore`] from binary bytes, enforcing DoS budgets, finite `f64` checks,
/// and `extensions_required ⊆ extensions_used`.
pub fn decode_extensions_chunk(
    bytes: &[u8],
    limits: &Limits,
    budget: &mut WorkBudget,
) -> Result<ExtensionStore> {
    if bytes.len() as u64 > limits.max_chunk_uncompressed_len {
        return Err(Error::BudgetExceeded {
            resource: "chunk_uncompressed_len",
            limit: limits.max_chunk_uncompressed_len,
            requested: bytes.len() as u64,
        });
    }

    let mut cursor = ExtCursor::new(bytes);
    if cursor.read_exact::<4>()? != EXTENSIONS_MAGIC {
        return Err(Error::InvalidData("invalid Extensions chunk magic"));
    }
    if cursor.read_u16()? != EXTENSIONS_VERSION {
        return Err(Error::InvalidData("unsupported Extensions chunk version"));
    }
    let _reserved = cursor.read_u16()?;

    // extensions_used
    let used_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if used_count > MAX_EXTENSIONS {
        return Err(Error::BudgetExceeded {
            resource: "extensions_used",
            limit: MAX_EXTENSIONS as u64,
            requested: used_count as u64,
        });
    }
    budget.pay(used_count as u64)?;
    let mut extensions_used = try_vec_with_capacity::<ExtensionDecl>(used_count)?;
    let mut declared_ids = BTreeSet::new();

    for _ in 0..used_count {
        let id = cursor.read_u16()?;
        let version_major = cursor.read_u16()?;
        let version_minor = cursor.read_u16()?;
        let name_len = usize::from(cursor.read_u16()?);
        if name_len == 0 {
            return Err(Error::InvalidData("extension name must not be empty"));
        }
        budget.pay(name_len as u64)?;
        let raw_name = cursor.read_slice(name_len)?;
        let name_str = core::str::from_utf8(raw_name)
            .map_err(|_| Error::InvalidData("extension name is not valid UTF-8"))?;
        let mut name = String::new();
        name.try_reserve_exact(name_str.len())
            .map_err(|_| Error::OutOfMemory {
                requested: name_str.len(),
            })?;
        name.push_str(name_str);

        if !declared_ids.insert(id) {
            return Err(Error::InvalidData(
                "duplicate extension id in extensions_used",
            ));
        }
        extensions_used.push(ExtensionDecl {
            id,
            name,
            version_major,
            version_minor,
        });
    }

    // extensions_required
    let req_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if req_count > MAX_EXTENSIONS {
        return Err(Error::BudgetExceeded {
            resource: "extensions_required",
            limit: MAX_EXTENSIONS as u64,
            requested: req_count as u64,
        });
    }
    budget.pay(req_count as u64)?;
    let mut extensions_required = try_vec_with_capacity::<u16>(req_count)?;
    let mut req_seen = BTreeSet::new();

    for _ in 0..req_count {
        let req_id = cursor.read_u16()?;
        if !declared_ids.contains(&req_id) {
            return Err(Error::InvalidData(
                "extensions_required references undeclared extension id",
            ));
        }
        if !req_seen.insert(req_id) {
            return Err(Error::InvalidData(
                "duplicate extension id in extensions_required",
            ));
        }
        extensions_required.push(req_id);
    }

    // custom_entities
    let custom_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if custom_count > MAX_CUSTOM_ENTITIES {
        return Err(Error::BudgetExceeded {
            resource: "custom_entities",
            limit: MAX_CUSTOM_ENTITIES as u64,
            requested: custom_count as u64,
        });
    }
    budget.pay(custom_count as u64)?;
    let mut custom_entities = try_vec_with_capacity::<CustomEntityEnvelope>(custom_count)?;
    let mut seen_custom_ids = BTreeSet::new();

    for _ in 0..custom_count {
        let entity_id = EntityId::new(cursor.read_u64()?)?;
        if !seen_custom_ids.insert(entity_id) {
            return Err(Error::InvalidData("duplicate custom entity_id"));
        }
        let extension_id = cursor.read_u16()?;
        if !declared_ids.contains(&extension_id) {
            return Err(Error::InvalidData(
                "custom entity references undeclared extension_id",
            ));
        }
        let flags = cursor.read_u16()?;
        let space_id = SpaceId(cursor.read_u32()?);
        let layer_id = LayerId(cursor.read_u32()?);
        let draw_order = cursor.read_u32()?;
        let transform_policy = TransformPolicy::from_u8(cursor.read_u8()?)?;
        let has_proxy = cursor.read_u8()?;
        let proxy_geometry_ref = match has_proxy {
            0 => None,
            1 => Some(cursor.read_u64()?),
            _ => {
                return Err(Error::InvalidData(
                    "invalid proxy_geometry_ref presence flag",
                ))
            }
        };
        let min = [
            cursor.read_finite_f64("custom_entity.aabb.min")?,
            cursor.read_finite_f64("custom_entity.aabb.min")?,
            cursor.read_finite_f64("custom_entity.aabb.min")?,
        ];
        let max = [
            cursor.read_finite_f64("custom_entity.aabb.max")?,
            cursor.read_finite_f64("custom_entity.aabb.max")?,
            cursor.read_finite_f64("custom_entity.aabb.max")?,
        ];
        let aabb = Aabb3::new(min, max)?;
        let mut envelope_transform = [0.0f64; 16];
        for elem in &mut envelope_transform {
            *elem = cursor.read_finite_f64("custom_entity.envelope_transform")?;
        }
        let refs = decode_typed_refs(&mut cursor, budget)?;
        let payload_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if payload_len > MAX_PAYLOAD_BYTES {
            return Err(Error::BudgetExceeded {
                resource: "custom_entity_payload_bytes",
                limit: MAX_PAYLOAD_BYTES as u64,
                requested: payload_len as u64,
            });
        }
        budget.pay(payload_len as u64)?;
        let payload_slice = cursor.read_slice(payload_len)?;
        let mut payload_bytes = try_vec_with_capacity::<u8>(payload_len)?;
        payload_bytes.extend_from_slice(payload_slice);

        custom_entities.push(CustomEntityEnvelope {
            entity_id,
            extension_id,
            space_id,
            layer_id,
            draw_order,
            aabb,
            envelope_transform,
            transform_policy,
            proxy_geometry_ref,
            flags,
            refs,
            payload_bytes,
        });
    }

    // records
    let rec_count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if rec_count > MAX_EXTENSION_RECORDS {
        return Err(Error::BudgetExceeded {
            resource: "extension_records",
            limit: MAX_EXTENSION_RECORDS as u64,
            requested: rec_count as u64,
        });
    }
    budget.pay(rec_count as u64)?;
    let mut records = try_vec_with_capacity::<ExtensionRecord>(rec_count)?;
    let mut seen_record_ids = BTreeSet::new();

    for _ in 0..rec_count {
        let record_id = cursor.read_u64()?;
        if !seen_record_ids.insert(record_id) {
            return Err(Error::InvalidData("duplicate extension record_id"));
        }
        let extension_id = cursor.read_u16()?;
        if !declared_ids.contains(&extension_id) {
            return Err(Error::InvalidData(
                "extension record references undeclared extension_id",
            ));
        }
        let flags = cursor.read_u16()?;
        let binding = decode_binding(&mut cursor, budget)?;
        let refs = decode_typed_refs(&mut cursor, budget)?;
        let payload_len = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
        if payload_len > MAX_PAYLOAD_BYTES {
            return Err(Error::BudgetExceeded {
                resource: "extension_record_payload_bytes",
                limit: MAX_PAYLOAD_BYTES as u64,
                requested: payload_len as u64,
            });
        }
        budget.pay(payload_len as u64)?;
        let payload_slice = cursor.read_slice(payload_len)?;
        let mut payload_bytes = try_vec_with_capacity::<u8>(payload_len)?;
        payload_bytes.extend_from_slice(payload_slice);

        records.push(ExtensionRecord {
            record_id,
            extension_id,
            binding,
            flags,
            refs,
            payload_bytes,
        });
    }

    if cursor.remaining() != 0 {
        return Err(Error::InvalidData(
            "unexpected trailing bytes in Extensions chunk",
        ));
    }

    Ok(ExtensionStore {
        extensions_used,
        extensions_required,
        custom_entities,
        records,
    })
}

/// Options controlling [`reconcile_extensions_on_save`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReconcileOptions {
    /// When `true`, overrides [`OnTargetModifyPolicy::LockTargetGeometry`] errors by
    /// preserving the extension record and setting [`EXTENSION_FLAG_STALE_BINDING`].
    pub override_locked_targets: bool,
}

/// Summary report returned by [`reconcile_extensions_on_save`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReconcileReport {
    /// `record_id`s of extension records dropped due to `CascadeDelete` or `DropExtension`.
    pub dropped_records: Vec<u64>,
    /// `record_id`s of extension records flagged with [`EXTENSION_FLAG_STALE_BINDING`].
    pub stale_flagged_records: Vec<u64>,
    /// Blob IDs (`RefKind::BlobHash`) previously referenced by dropped records that are no
    /// longer referenced by any surviving extension record or custom entity envelope.
    pub dropped_unreferenced_blob_ids: Vec<u64>,
}

/// Reconciles all [`ExtensionRecord`] bindings in `store` against the current live core `entities`
/// before saving a document.
///
/// Enforces:
/// - `on_delete` against deleted targets (`CascadeDelete` drops record, `OrphanPreserve` keeps it,
///   `RejectDelete` fails atomically without mutating `store`).
/// - `on_target_modify` when `stored_fingerprint != canonical_geometry_fingerprint(entity)`
///   (`LockTargetGeometry` fails atomically unless `options.override_locked_targets` is `true`;
///   `DropExtension` drops the record; `PreserveAndFlagStale` keeps `payload_bytes` and
///   `target_fingerprint` unchanged while setting [`EXTENSION_FLAG_STALE_BINDING`]).
pub fn reconcile_extensions_on_save(
    core_entities: &[Entity],
    store: &mut ExtensionStore,
    options: ReconcileOptions,
) -> Result<ReconcileReport> {
    reconcile_extensions_on_save_iter(core_entities.iter(), store, options)
}

pub(crate) fn reconcile_extensions_on_save_iter<'a>(
    core_entities: impl Iterator<Item = &'a Entity>,
    store: &mut ExtensionStore,
    options: ReconcileOptions,
) -> Result<ReconcileReport> {
    if store.records.is_empty() {
        return Ok(ReconcileReport::default());
    }

    let mut needed_ids: BTreeSet<EntityId> = BTreeSet::new();
    for rec in &store.records {
        match &rec.binding {
            BindingKind::DocumentScoped => {}
            BindingKind::EntityAttached { target_id, .. } => {
                needed_ids.insert(*target_id);
            }
            BindingKind::MultiEntityAttached { target_ids, .. } => {
                for &tid in target_ids {
                    needed_ids.insert(tid);
                }
            }
        }
    }

    let mut live_fingerprints: BTreeMap<EntityId, u64> = BTreeMap::new();
    if !needed_ids.is_empty() {
        for entity in core_entities {
            if needed_ids.contains(&entity.common.entity_id) {
                let fp = canonical_geometry_fingerprint(entity);
                live_fingerprints.insert(entity.common.entity_id, fp);
            }
        }
    }

    enum RecordAction {
        Keep,
        FlagStale,
        Drop,
    }

    // Phase 1: Validate and compute actions atomically before mutating `store`.
    let mut actions = try_vec_with_capacity::<RecordAction>(store.records.len())?;
    for rec in &store.records {
        let action = match &rec.binding {
            BindingKind::DocumentScoped => RecordAction::Keep,
            BindingKind::EntityAttached {
                target_id,
                on_delete,
                target_fingerprint,
                on_target_modify,
            } => {
                if let Some(&current_fp) = live_fingerprints.get(target_id) {
                    if current_fp != *target_fingerprint {
                        match on_target_modify {
                            OnTargetModifyPolicy::PreserveAndFlagStale => RecordAction::FlagStale,
                            OnTargetModifyPolicy::DropExtension => RecordAction::Drop,
                            OnTargetModifyPolicy::LockTargetGeometry => {
                                if options.override_locked_targets {
                                    RecordAction::FlagStale
                                } else {
                                    return Err(Error::InvalidData(
                                        "target geometry modification blocked by LockTargetGeometry",
                                    ));
                                }
                            }
                        }
                    } else {
                        RecordAction::Keep
                    }
                } else {
                    match on_delete {
                        OnDeletePolicy::CascadeDelete => RecordAction::Drop,
                        OnDeletePolicy::OrphanPreserve => RecordAction::Keep,
                        OnDeletePolicy::RejectDelete => {
                            return Err(Error::InvalidData(
                                "entity deletion blocked by RejectDelete extension policy",
                            ));
                        }
                    }
                }
            }
            BindingKind::MultiEntityAttached {
                target_ids,
                on_any_delete,
                target_fingerprints,
                on_target_modify,
            } => {
                if target_ids.len() != target_fingerprints.len() {
                    return Err(Error::InvalidData(
                        "MultiEntityAttached target_ids and target_fingerprints lengths differ",
                    ));
                }
                let mut any_deleted = false;
                let mut any_modified = false;
                for (&tid, &stored_fp) in target_ids.iter().zip(target_fingerprints.iter()) {
                    if let Some(&current_fp) = live_fingerprints.get(&tid) {
                        if current_fp != stored_fp {
                            any_modified = true;
                        }
                    } else {
                        any_deleted = true;
                    }
                }

                if any_deleted {
                    match on_any_delete {
                        OnDeletePolicy::RejectDelete => {
                            return Err(Error::InvalidData(
                                "entity deletion blocked by RejectDelete multi-entity policy",
                            ));
                        }
                        OnDeletePolicy::CascadeDelete => RecordAction::Drop,
                        OnDeletePolicy::OrphanPreserve => {
                            if any_modified {
                                match on_target_modify {
                                    OnTargetModifyPolicy::PreserveAndFlagStale => {
                                        RecordAction::FlagStale
                                    }
                                    OnTargetModifyPolicy::DropExtension => RecordAction::Drop,
                                    OnTargetModifyPolicy::LockTargetGeometry => {
                                        if options.override_locked_targets {
                                            RecordAction::FlagStale
                                        } else {
                                            return Err(Error::InvalidData(
                                                "target geometry modification blocked by LockTargetGeometry",
                                            ));
                                        }
                                    }
                                }
                            } else {
                                RecordAction::Keep
                            }
                        }
                    }
                } else if any_modified {
                    match on_target_modify {
                        OnTargetModifyPolicy::PreserveAndFlagStale => RecordAction::FlagStale,
                        OnTargetModifyPolicy::DropExtension => RecordAction::Drop,
                        OnTargetModifyPolicy::LockTargetGeometry => {
                            if options.override_locked_targets {
                                RecordAction::FlagStale
                            } else {
                                return Err(Error::InvalidData(
                                    "target geometry modification blocked by LockTargetGeometry",
                                ));
                            }
                        }
                    }
                } else {
                    RecordAction::Keep
                }
            }
        };
        actions.push(action);
    }

    // Phase 2: Apply mutations and compute dropped unreferenced blob IDs.
    let mut report = ReconcileReport::default();
    let mut candidate_dropped_blobs = BTreeSet::new();
    let mut surviving_blobs = BTreeSet::new();

    for env in &store.custom_entities {
        for r in &env.refs {
            if r.kind == RefKind::BlobHash {
                surviving_blobs.insert(r.target_id);
            }
        }
    }

    let old_records = core::mem::take(&mut store.records);
    let mut next_records = try_vec_with_capacity::<ExtensionRecord>(old_records.len())?;

    for (mut rec, action) in old_records.into_iter().zip(actions) {
        match action {
            RecordAction::Keep => {
                for r in &rec.refs {
                    if r.kind == RefKind::BlobHash {
                        surviving_blobs.insert(r.target_id);
                    }
                }
                next_records.push(rec);
            }
            RecordAction::FlagStale => {
                rec.flags |= EXTENSION_FLAG_STALE_BINDING;
                report.stale_flagged_records.push(rec.record_id);
                for r in &rec.refs {
                    if r.kind == RefKind::BlobHash {
                        surviving_blobs.insert(r.target_id);
                    }
                }
                next_records.push(rec);
            }
            RecordAction::Drop => {
                report.dropped_records.push(rec.record_id);
                for r in &rec.refs {
                    if r.kind == RefKind::BlobHash {
                        candidate_dropped_blobs.insert(r.target_id);
                    }
                }
            }
        }
    }

    store.records = next_records;

    for blob_id in candidate_dropped_blobs {
        if !surviving_blobs.contains(&blob_id) {
            report.dropped_unreferenced_blob_ids.push(blob_id);
        }
    }

    Ok(report)
}

/// Detects all extension records whose stored `target_fingerprint` no longer matches
/// the current [`canonical_geometry_fingerprint`] of its bound live core entity.
#[must_use]
pub fn detect_stale_bindings(core_entities: &[Entity], store: &ExtensionStore) -> Vec<u64> {
    let mut live_fps: BTreeMap<EntityId, u64> = BTreeMap::new();
    for e in core_entities {
        live_fps.insert(e.common.entity_id, canonical_geometry_fingerprint(e));
    }

    let mut stale = Vec::new();
    for rec in &store.records {
        let is_stale = match &rec.binding {
            BindingKind::DocumentScoped => false,
            BindingKind::EntityAttached {
                target_id,
                target_fingerprint,
                ..
            } => live_fps
                .get(target_id)
                .is_some_and(|&fp| fp != *target_fingerprint),
            BindingKind::MultiEntityAttached {
                target_ids,
                target_fingerprints,
                ..
            } => target_ids
                .iter()
                .zip(target_fingerprints.iter())
                .any(|(tid, &stored_fp)| live_fps.get(tid).is_some_and(|&fp| fp != stored_fp)),
        };
        if is_stale {
            stale.push(rec.record_id);
        }
    }
    stale
}

/// Complete closure of hard-reachable table, entity, and blob identifiers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReachableRefs {
    /// Reachable [`LayerId`] entries.
    pub layers: BTreeSet<LayerId>,
    /// Reachable [`BlockId`] entries.
    pub blocks: BTreeSet<BlockId>,
    /// Reachable [`LinetypeId`] entries.
    pub linetypes: BTreeSet<LinetypeId>,
    /// Reachable [`TextStyleId`] entries.
    pub text_styles: BTreeSet<TextStyleId>,
    /// Reachable dimension style IDs (`RefKind::DimStyle`).
    pub dim_styles: BTreeSet<u64>,
    /// Reachable core and custom [`EntityId`] entries.
    pub entities: BTreeSet<EntityId>,
    /// Reachable blob IDs (`RefKind::BlobHash`).
    pub blobs: BTreeSet<u64>,
}

#[derive(Debug, Clone, Copy)]
enum ReachNode {
    Layer(LayerId),
    Block(BlockId),
    Linetype(LinetypeId),
    TextStyle(TextStyleId),
    DimStyle(u64),
    Entity(EntityId),
    Blob(u64),
}

fn push_hard_typed_ref(worklist: &mut Vec<ReachNode>, r: TypedRef) {
    if r.strength != RefStrength::Hard {
        return;
    }
    match r.kind {
        RefKind::Layer => {
            if let Ok(id) = u32::try_from(r.target_id) {
                worklist.push(ReachNode::Layer(LayerId(id)));
            }
        }
        RefKind::BlockDef => {
            if let Ok(id) = u32::try_from(r.target_id) {
                worklist.push(ReachNode::Block(BlockId(id)));
            }
        }
        RefKind::Linetype => {
            if let Ok(id) = u32::try_from(r.target_id) {
                worklist.push(ReachNode::Linetype(LinetypeId(id)));
            }
        }
        RefKind::TextStyle => {
            if let Ok(id) = u32::try_from(r.target_id) {
                worklist.push(ReachNode::TextStyle(TextStyleId(id)));
            }
        }
        RefKind::DimStyle => {
            worklist.push(ReachNode::DimStyle(r.target_id));
        }
        RefKind::Entity => {
            if r.target_id != 0 {
                worklist.push(ReachNode::Entity(EntityId(r.target_id)));
            }
        }
        RefKind::BlobHash => {
            worklist.push(ReachNode::Blob(r.target_id));
        }
        RefKind::Unknown(_) => {}
    }
}

/// Computes the strictly iterative (non-recursive, cycle-safe) reachability closure across
/// all live core entities, `BlockDefinition`s, `CustomEntityEnvelope.refs` (`Hard`),
/// and `ExtensionRecord.refs` (`Hard`).
///
/// Handles cyclic hard-owner graphs and arbitrarily deep reference chains without stack recursion.
#[must_use]
pub fn compute_hard_reachable_refs(
    tables: &CoreTables,
    core_entities: &[Entity],
    extensions: &ExtensionStore,
) -> ReachableRefs {
    let mut layer_linetype: BTreeMap<LayerId, LinetypeId> = BTreeMap::new();
    for layer in &tables.layers {
        layer_linetype.insert(layer.id, layer.linetype_id);
    }

    let mut block_space: BTreeMap<BlockId, SpaceId> = BTreeMap::new();
    let mut block_spaces: BTreeSet<SpaceId> = BTreeSet::new();
    for block in &tables.blocks {
        block_space.insert(block.id, block.space_id);
        block_spaces.insert(block.space_id);
    }

    let mut core_entity_map: BTreeMap<EntityId, &Entity> = BTreeMap::new();
    for entity in core_entities {
        core_entity_map.insert(entity.common.entity_id, entity);
    }

    let mut custom_entity_map: BTreeMap<EntityId, &CustomEntityEnvelope> = BTreeMap::new();
    let mut custom_entities_by_space: BTreeMap<SpaceId, Vec<EntityId>> = BTreeMap::new();
    for env in &extensions.custom_entities {
        custom_entity_map.insert(env.entity_id, env);
        custom_entities_by_space
            .entry(env.space_id)
            .or_default()
            .push(env.entity_id);
    }

    let mut records_by_target: BTreeMap<EntityId, Vec<usize>> = BTreeMap::new();
    for (idx, rec) in extensions.records.iter().enumerate() {
        match &rec.binding {
            BindingKind::DocumentScoped => {}
            BindingKind::EntityAttached { target_id, .. } => {
                records_by_target.entry(*target_id).or_default().push(idx);
            }
            BindingKind::MultiEntityAttached { target_ids, .. } => {
                for &tid in target_ids {
                    records_by_target.entry(tid).or_default().push(idx);
                }
            }
        }
    }

    let mut worklist: Vec<ReachNode> = Vec::new();

    // Seed roots: all live core entities.
    for entity in core_entities {
        worklist.push(ReachNode::Entity(entity.common.entity_id));
    }

    // Seed roots: all custom entities not scoped exclusively to a block definition space.
    for env in &extensions.custom_entities {
        if !block_spaces.contains(&env.space_id) {
            worklist.push(ReachNode::Entity(env.entity_id));
        }
    }

    // Seed roots: all Hard refs of all live extension records.
    for rec in &extensions.records {
        for &r in &rec.refs {
            push_hard_typed_ref(&mut worklist, r);
        }
    }

    let mut reachable = ReachableRefs::default();

    while let Some(node) = worklist.pop() {
        match node {
            ReachNode::Layer(lid) => {
                if reachable.layers.insert(lid) {
                    if let Some(&ltid) = layer_linetype.get(&lid) {
                        worklist.push(ReachNode::Linetype(ltid));
                    }
                }
            }
            ReachNode::Block(bid) => {
                if reachable.blocks.insert(bid) {
                    if let Some(&sid) = block_space.get(&bid) {
                        if let Some(eids) = custom_entities_by_space.get(&sid) {
                            for &eid in eids {
                                worklist.push(ReachNode::Entity(eid));
                            }
                        }
                    }
                }
            }
            ReachNode::Linetype(ltid) => {
                reachable.linetypes.insert(ltid);
            }
            ReachNode::TextStyle(tsid) => {
                reachable.text_styles.insert(tsid);
            }
            ReachNode::DimStyle(dsid) => {
                reachable.dim_styles.insert(dsid);
            }
            ReachNode::Blob(blob_id) => {
                reachable.blobs.insert(blob_id);
            }
            ReachNode::Entity(eid) => {
                if !reachable.entities.insert(eid) {
                    continue;
                }
                if let Some(core) = core_entity_map.get(&eid) {
                    worklist.push(ReachNode::Layer(core.common.layer_id));
                    if let Some(ltid) = core.common.linetype_id {
                        worklist.push(ReachNode::Linetype(ltid));
                    }
                    match &core.geometry {
                        EntityGeometry::Text { style_id, .. }
                        | EntityGeometry::MText { style_id, .. } => {
                            worklist.push(ReachNode::TextStyle(*style_id));
                        }
                        EntityGeometry::BlockInsert { block_id, .. } => {
                            worklist.push(ReachNode::Block(*block_id));
                        }
                        _ => {}
                    }
                }
                if let Some(env) = custom_entity_map.get(&eid) {
                    worklist.push(ReachNode::Layer(env.layer_id));
                    for &r in &env.refs {
                        push_hard_typed_ref(&mut worklist, r);
                    }
                }
                if let Some(rec_indices) = records_by_target.get(&eid) {
                    for &idx in rec_indices {
                        if let Some(rec) = extensions.records.get(idx) {
                            for &r in &rec.refs {
                                push_hard_typed_ref(&mut worklist, r);
                            }
                        }
                    }
                }
            }
        }
    }

    reachable
}

/// Summary of entries removed and retained by [`purge_unreferenced_tables`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PurgeReport {
    /// Layers purged because no core entity or hard extension reference reached them.
    pub purged_layers: Vec<LayerId>,
    /// Block definitions purged because no core entity or hard extension reference reached them.
    pub purged_blocks: Vec<BlockId>,
    /// Linetypes purged because no surviving layer, core entity, or hard extension reference reached them.
    pub purged_linetypes: Vec<LinetypeId>,
    /// Text styles purged because no core entity or hard extension reference reached them.
    pub purged_text_styles: Vec<TextStyleId>,
    /// Full reachability closure computed during the purge pass (including reachable `blobs`).
    pub reachable: ReachableRefs,
}

/// Purges unreferenced `Layer`, `BlockDefinition`, `Linetype`, and `TextStyle` entries from `tables`
/// while retaining every table entry reachable from any live core entity OR any `Hard` ref
/// in an unknown extension.
pub fn purge_unreferenced_tables(
    tables: &mut CoreTables,
    core_entities: &[Entity],
    extensions: &ExtensionStore,
) -> PurgeReport {
    let reachable = compute_hard_reachable_refs(tables, core_entities, extensions);
    let mut report = PurgeReport {
        reachable,
        ..PurgeReport::default()
    };

    tables.layers.retain(|layer| {
        if report.reachable.layers.contains(&layer.id) {
            true
        } else {
            report.purged_layers.push(layer.id);
            false
        }
    });

    tables.blocks.retain(|block| {
        if report.reachable.blocks.contains(&block.id) {
            true
        } else {
            report.purged_blocks.push(block.id);
            false
        }
    });

    tables.linetypes.retain(|lt| {
        if report.reachable.linetypes.contains(&lt.id) {
            true
        } else {
            report.purged_linetypes.push(lt.id);
            false
        }
    });

    tables.text_styles.retain(|ts| {
        if report.reachable.text_styles.contains(&ts.id) {
            true
        } else {
            report.purged_text_styles.push(ts.id);
            false
        }
    });

    report
}

/// Computes space-aware hard reachability where core entities inside a [`crate::tables::BlockDefinition`]
/// space are NOT seeded as roots; they become reachable only when their enclosing `BlockDefinition`
/// is reached from a layout space or a `Hard` extension reference.
#[must_use]
pub fn compute_hard_reachable_refs_by_space(
    tables: &CoreTables,
    spaces: &BTreeMap<SpaceId, Vec<Entity>>,
    extensions: &ExtensionStore,
) -> ReachableRefs {
    let mut layer_linetype: BTreeMap<LayerId, LinetypeId> = BTreeMap::new();
    for layer in &tables.layers {
        layer_linetype.insert(layer.id, layer.linetype_id);
    }

    let mut block_space: BTreeMap<BlockId, SpaceId> = BTreeMap::new();
    let mut block_spaces: BTreeSet<SpaceId> = BTreeSet::new();
    for block in &tables.blocks {
        block_space.insert(block.id, block.space_id);
        block_spaces.insert(block.space_id);
    }

    let mut core_entity_map: BTreeMap<EntityId, &Entity> = BTreeMap::new();
    let mut core_entities_by_space: BTreeMap<SpaceId, Vec<EntityId>> = BTreeMap::new();
    for (&sid, entities) in spaces {
        let entry = core_entities_by_space.entry(sid).or_default();
        for entity in entities {
            core_entity_map.insert(entity.common.entity_id, entity);
            entry.push(entity.common.entity_id);
        }
    }

    let mut custom_entity_map: BTreeMap<EntityId, &CustomEntityEnvelope> = BTreeMap::new();
    let mut custom_entities_by_space: BTreeMap<SpaceId, Vec<EntityId>> = BTreeMap::new();
    for env in &extensions.custom_entities {
        custom_entity_map.insert(env.entity_id, env);
        custom_entities_by_space
            .entry(env.space_id)
            .or_default()
            .push(env.entity_id);
    }

    let mut records_by_target: BTreeMap<EntityId, Vec<usize>> = BTreeMap::new();
    for (idx, rec) in extensions.records.iter().enumerate() {
        match &rec.binding {
            BindingKind::DocumentScoped => {}
            BindingKind::EntityAttached { target_id, .. } => {
                records_by_target.entry(*target_id).or_default().push(idx);
            }
            BindingKind::MultiEntityAttached { target_ids, .. } => {
                for &tid in target_ids {
                    records_by_target.entry(tid).or_default().push(idx);
                }
            }
        }
    }

    let mut worklist: Vec<ReachNode> = Vec::new();

    // Seed roots ONLY from non-block spaces (ModelSpace / PaperSpace layouts).
    for (&sid, entities) in spaces {
        if !block_spaces.contains(&sid) {
            for entity in entities {
                worklist.push(ReachNode::Entity(entity.common.entity_id));
            }
        }
    }

    // Seed roots: all custom entities not scoped exclusively to a block definition space.
    for env in &extensions.custom_entities {
        if !block_spaces.contains(&env.space_id) {
            worklist.push(ReachNode::Entity(env.entity_id));
        }
    }

    // Seed roots: all Hard refs of all live extension records.
    for rec in &extensions.records {
        for &r in &rec.refs {
            push_hard_typed_ref(&mut worklist, r);
        }
    }

    let mut reachable = ReachableRefs::default();

    while let Some(node) = worklist.pop() {
        match node {
            ReachNode::Layer(lid) => {
                if reachable.layers.insert(lid) {
                    if let Some(&ltid) = layer_linetype.get(&lid) {
                        worklist.push(ReachNode::Linetype(ltid));
                    }
                }
            }
            ReachNode::Block(bid) => {
                if reachable.blocks.insert(bid) {
                    if let Some(&sid) = block_space.get(&bid) {
                        if let Some(eids) = core_entities_by_space.get(&sid) {
                            for &eid in eids {
                                worklist.push(ReachNode::Entity(eid));
                            }
                        }
                        if let Some(eids) = custom_entities_by_space.get(&sid) {
                            for &eid in eids {
                                worklist.push(ReachNode::Entity(eid));
                            }
                        }
                    }
                }
            }
            ReachNode::Linetype(ltid) => {
                reachable.linetypes.insert(ltid);
            }
            ReachNode::TextStyle(tsid) => {
                reachable.text_styles.insert(tsid);
            }
            ReachNode::DimStyle(dsid) => {
                reachable.dim_styles.insert(dsid);
            }
            ReachNode::Blob(blob_id) => {
                reachable.blobs.insert(blob_id);
            }
            ReachNode::Entity(eid) => {
                if !reachable.entities.insert(eid) {
                    continue;
                }
                if let Some(core) = core_entity_map.get(&eid) {
                    worklist.push(ReachNode::Layer(core.common.layer_id));
                    if let Some(ltid) = core.common.linetype_id {
                        worklist.push(ReachNode::Linetype(ltid));
                    }
                    match &core.geometry {
                        EntityGeometry::Text { style_id, .. }
                        | EntityGeometry::MText { style_id, .. } => {
                            worklist.push(ReachNode::TextStyle(*style_id));
                        }
                        EntityGeometry::BlockInsert { block_id, .. } => {
                            worklist.push(ReachNode::Block(*block_id));
                        }
                        _ => {}
                    }
                }
                if let Some(env) = custom_entity_map.get(&eid) {
                    worklist.push(ReachNode::Layer(env.layer_id));
                    for &r in &env.refs {
                        push_hard_typed_ref(&mut worklist, r);
                    }
                }
                if let Some(rec_indices) = records_by_target.get(&eid) {
                    for &idx in rec_indices {
                        if let Some(rec) = extensions.records.get(idx) {
                            for &r in &rec.refs {
                                push_hard_typed_ref(&mut worklist, r);
                            }
                        }
                    }
                }
            }
        }
    }

    reachable
}

/// Space-aware `PURGE` that seeds reachability from layout spaces rather than entities inside
/// unreferenced [`crate::tables::BlockDefinition`] spaces.
pub fn purge_unreferenced_tables_by_space(
    tables: &mut CoreTables,
    spaces: &BTreeMap<SpaceId, Vec<Entity>>,
    extensions: &ExtensionStore,
) -> PurgeReport {
    let reachable = compute_hard_reachable_refs_by_space(tables, spaces, extensions);
    let mut report = PurgeReport {
        reachable,
        ..PurgeReport::default()
    };

    tables.layers.retain(|layer| {
        if report.reachable.layers.contains(&layer.id) {
            true
        } else {
            report.purged_layers.push(layer.id);
            false
        }
    });

    tables.blocks.retain(|block| {
        if report.reachable.blocks.contains(&block.id) {
            true
        } else {
            report.purged_blocks.push(block.id);
            false
        }
    });

    tables.linetypes.retain(|lt| {
        if report.reachable.linetypes.contains(&lt.id) {
            true
        } else {
            report.purged_linetypes.push(lt.id);
            false
        }
    });

    tables.text_styles.retain(|ts| {
        if report.reachable.text_styles.contains(&ts.id) {
            true
        } else {
            report.purged_text_styles.push(ts.id);
            false
        }
    });

    report
}

/// Referential integrity violation reported by [`verify_referential_integrity`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntegrityIssue {
    /// A [`crate::tables::Layer`] references a missing [`LinetypeId`].
    LayerMissingLinetype {
        /// Layer carrying the dangling reference.
        layer_id: LayerId,
        /// Missing linetype identifier.
        linetype_id: LinetypeId,
    },
    /// A core [`Entity`] references a missing [`LayerId`].
    CoreEntityMissingLayer {
        /// Core entity identifier.
        entity_id: EntityId,
        /// Missing layer identifier.
        layer_id: LayerId,
    },
    /// A core [`Entity`] references a missing [`LinetypeId`].
    CoreEntityMissingLinetype {
        /// Core entity identifier.
        entity_id: EntityId,
        /// Missing linetype identifier.
        linetype_id: LinetypeId,
    },
    /// A `Text` or `MText` entity references a missing [`TextStyleId`].
    CoreEntityMissingTextStyle {
        /// Core entity identifier.
        entity_id: EntityId,
        /// Missing text style identifier.
        style_id: TextStyleId,
    },
    /// A `BlockInsert` entity references a missing [`BlockId`].
    CoreEntityMissingBlock {
        /// Core entity identifier.
        entity_id: EntityId,
        /// Missing block definition identifier.
        block_id: BlockId,
    },
    /// `extensions_required` references an extension ID absent from `extensions_used`.
    UndeclaredRequiredExtension {
        /// Undeclared extension identifier.
        extension_id: u16,
    },
    /// A [`CustomEntityEnvelope`] references an undeclared `extension_id`.
    CustomEntityUndeclaredExtension {
        /// Custom entity identifier.
        entity_id: EntityId,
        /// Undeclared extension identifier.
        extension_id: u16,
    },
    /// A [`CustomEntityEnvelope`] references a missing [`LayerId`].
    CustomEntityMissingLayer {
        /// Custom entity identifier.
        entity_id: EntityId,
        /// Missing layer identifier.
        layer_id: LayerId,
    },
    /// A `Hard` [`TypedRef`] on a [`CustomEntityEnvelope`] points to a missing target.
    CustomEntityDanglingHardRef {
        /// Custom entity identifier.
        entity_id: EntityId,
        /// Dangling typed reference.
        typed_ref: TypedRef,
    },
    /// An [`ExtensionRecord`] references an undeclared `extension_id`.
    ExtensionRecordUndeclaredExtension {
        /// Extension record identifier.
        record_id: u64,
        /// Undeclared extension identifier.
        extension_id: u16,
    },
    /// An [`ExtensionRecord`] binding references a deleted/missing entity (without `OrphanPreserve`).
    ExtensionRecordDanglingBinding {
        /// Extension record identifier.
        record_id: u64,
        /// Missing target entity identifier.
        target_id: EntityId,
    },
    /// A `MultiEntityAttached` binding has mismatched `target_ids` and `target_fingerprints` lengths.
    ExtensionRecordMalformedMultiBinding {
        /// Extension record identifier.
        record_id: u64,
    },
    /// A `Hard` [`TypedRef`] on an [`ExtensionRecord`] points to a missing target.
    ExtensionRecordDanglingHardRef {
        /// Extension record identifier.
        record_id: u64,
        /// Dangling typed reference.
        typed_ref: TypedRef,
    },
}

/// Verifies O(E) referential integrity across core tables, core entities, custom entity envelopes,
/// and unknown extension records without needing to understand extension schemas.
#[must_use]
pub fn verify_referential_integrity(
    tables: &CoreTables,
    core_entities: &[Entity],
    extensions: &ExtensionStore,
    live_blobs: &BTreeSet<u64>,
) -> Vec<IntegrityIssue> {
    let layer_ids: BTreeSet<LayerId> = tables.layers.iter().map(|l| l.id).collect();
    let linetype_ids: BTreeSet<LinetypeId> = tables.linetypes.iter().map(|lt| lt.id).collect();
    let text_style_ids: BTreeSet<TextStyleId> = tables.text_styles.iter().map(|ts| ts.id).collect();
    let block_ids: BTreeSet<BlockId> = tables.blocks.iter().map(|b| b.id).collect();

    let mut live_entity_ids: BTreeSet<EntityId> =
        core_entities.iter().map(|e| e.common.entity_id).collect();
    let core_entity_ids = live_entity_ids.clone();
    for env in &extensions.custom_entities {
        live_entity_ids.insert(env.entity_id);
    }

    let declared_ext_ids: BTreeSet<u16> = extensions.extensions_used.iter().map(|e| e.id).collect();

    let mut issues = Vec::new();

    // 1. Core tables internal integrity
    for layer in &tables.layers {
        if !linetype_ids.contains(&layer.linetype_id) {
            issues.push(IntegrityIssue::LayerMissingLinetype {
                layer_id: layer.id,
                linetype_id: layer.linetype_id,
            });
        }
    }

    // 2. Core entity referential integrity
    for entity in core_entities {
        let eid = entity.common.entity_id;
        if !layer_ids.contains(&entity.common.layer_id) {
            issues.push(IntegrityIssue::CoreEntityMissingLayer {
                entity_id: eid,
                layer_id: entity.common.layer_id,
            });
        }
        if let Some(ltid) = entity.common.linetype_id {
            if !linetype_ids.contains(&ltid) {
                issues.push(IntegrityIssue::CoreEntityMissingLinetype {
                    entity_id: eid,
                    linetype_id: ltid,
                });
            }
        }
        match &entity.geometry {
            EntityGeometry::Text { style_id, .. } | EntityGeometry::MText { style_id, .. } => {
                if !text_style_ids.contains(style_id) {
                    issues.push(IntegrityIssue::CoreEntityMissingTextStyle {
                        entity_id: eid,
                        style_id: *style_id,
                    });
                }
            }
            EntityGeometry::BlockInsert { block_id, .. } if !block_ids.contains(block_id) => {
                issues.push(IntegrityIssue::CoreEntityMissingBlock {
                    entity_id: eid,
                    block_id: *block_id,
                });
            }
            _ => {}
        }
    }

    // 3. Extension declarations subset check
    for &req_id in &extensions.extensions_required {
        if !declared_ext_ids.contains(&req_id) {
            issues.push(IntegrityIssue::UndeclaredRequiredExtension {
                extension_id: req_id,
            });
        }
    }

    let is_hard_ref_alive = |r: TypedRef| -> bool {
        match r.kind {
            RefKind::Layer => u32::try_from(r.target_id)
                .ok()
                .is_some_and(|id| layer_ids.contains(&LayerId(id))),
            RefKind::BlockDef => u32::try_from(r.target_id)
                .ok()
                .is_some_and(|id| block_ids.contains(&BlockId(id))),
            RefKind::Linetype => u32::try_from(r.target_id)
                .ok()
                .is_some_and(|id| linetype_ids.contains(&LinetypeId(id))),
            RefKind::TextStyle => u32::try_from(r.target_id)
                .ok()
                .is_some_and(|id| text_style_ids.contains(&TextStyleId(id))),
            RefKind::DimStyle | RefKind::Unknown(_) => true,
            RefKind::Entity => r.target_id != 0 && live_entity_ids.contains(&EntityId(r.target_id)),
            RefKind::BlobHash => live_blobs.contains(&r.target_id),
        }
    };

    // 4. CustomEntityEnvelope integrity
    for env in &extensions.custom_entities {
        if !declared_ext_ids.contains(&env.extension_id) {
            issues.push(IntegrityIssue::CustomEntityUndeclaredExtension {
                entity_id: env.entity_id,
                extension_id: env.extension_id,
            });
        }
        if !layer_ids.contains(&env.layer_id) {
            issues.push(IntegrityIssue::CustomEntityMissingLayer {
                entity_id: env.entity_id,
                layer_id: env.layer_id,
            });
        }
        for &r in &env.refs {
            if r.strength == RefStrength::Hard && !is_hard_ref_alive(r) {
                issues.push(IntegrityIssue::CustomEntityDanglingHardRef {
                    entity_id: env.entity_id,
                    typed_ref: r,
                });
            }
        }
    }

    // 5. ExtensionRecord integrity
    for rec in &extensions.records {
        if !declared_ext_ids.contains(&rec.extension_id) {
            issues.push(IntegrityIssue::ExtensionRecordUndeclaredExtension {
                record_id: rec.record_id,
                extension_id: rec.extension_id,
            });
        }
        match &rec.binding {
            BindingKind::DocumentScoped => {}
            BindingKind::EntityAttached {
                target_id,
                on_delete,
                ..
            } => {
                if *on_delete != OnDeletePolicy::OrphanPreserve
                    && !core_entity_ids.contains(target_id)
                {
                    issues.push(IntegrityIssue::ExtensionRecordDanglingBinding {
                        record_id: rec.record_id,
                        target_id: *target_id,
                    });
                }
            }
            BindingKind::MultiEntityAttached {
                target_ids,
                on_any_delete,
                target_fingerprints,
                ..
            } => {
                if target_ids.len() != target_fingerprints.len() {
                    issues.push(IntegrityIssue::ExtensionRecordMalformedMultiBinding {
                        record_id: rec.record_id,
                    });
                }
                if *on_any_delete != OnDeletePolicy::OrphanPreserve {
                    for &tid in target_ids {
                        if !core_entity_ids.contains(&tid) {
                            issues.push(IntegrityIssue::ExtensionRecordDanglingBinding {
                                record_id: rec.record_id,
                                target_id: tid,
                            });
                        }
                    }
                }
            }
        }
        for &r in &rec.refs {
            if r.strength == RefStrength::Hard && !is_hard_ref_alive(r) {
                issues.push(IntegrityIssue::ExtensionRecordDanglingHardRef {
                    record_id: rec.record_id,
                    typed_ref: r,
                });
            }
        }
    }

    issues
}

fn validate_finite_matrix4(matrix: [f64; 16], label: &'static str) -> Result<()> {
    for v in matrix {
        validate_finite_f64(v, label)?;
    }
    Ok(())
}

fn mat4_mul_finite(lhs: [f64; 16], rhs: [f64; 16]) -> Result<[f64; 16]> {
    let mut out = [0.0f64; 16];
    for row in 0..4 {
        for col in 0..4 {
            let mut sum = 0.0f64;
            for k in 0..4 {
                sum += lhs[row * 4 + k] * rhs[k * 4 + col];
            }
            validate_finite_f64(sum, "envelope_transform.product")?;
            out[row * 4 + col] = sum;
        }
    }
    Ok(out)
}

fn transform_point_mat4(p: [f64; 3], m: [f64; 16]) -> Result<[f64; 3]> {
    let x = m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3];
    let y = m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7];
    let z = m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11];
    let w = m[12] * p[0] + m[13] * p[1] + m[14] * p[2] + m[15];
    validate_finite_f64(w, "transform.w")?;
    if w == 0.0 {
        return Err(Error::InvalidData(
            "transform produced homogeneous w == 0.0",
        ));
    }
    let pt = if w == 1.0 {
        [x, y, z]
    } else {
        [x / w, y / w, z / w]
    };
    validate_finite_f64(pt[0], "transform.x")?;
    validate_finite_f64(pt[1], "transform.y")?;
    validate_finite_f64(pt[2], "transform.z")?;
    Ok(pt)
}

fn transform_aabb_by_mat4(aabb: &Aabb3, m: [f64; 16]) -> Result<Aabb3> {
    let xs = [aabb.min[0], aabb.max[0]];
    let ys = [aabb.min[1], aabb.max[1]];
    let zs = [aabb.min[2], aabb.max[2]];
    let mut corners = [[0.0f64; 3]; 8];
    let mut idx = 0;
    for &x in &xs {
        for &y in &ys {
            for &z in &zs {
                corners[idx] = transform_point_mat4([x, y, z], m)?;
                idx += 1;
            }
        }
    }
    Aabb3::from_points(&corners)
}

fn encode_typed_refs(refs: &[TypedRef], out: &mut Vec<u8>) -> Result<()> {
    let count =
        u32::try_from(refs.len()).map_err(|_| Error::InvalidData("refs count exceeds u32"))?;
    out.extend_from_slice(&count.to_le_bytes());
    for r in refs {
        out.push(r.kind.to_u8());
        out.push(r.strength.to_u8());
        out.extend_from_slice(&r.target_id.to_le_bytes());
    }
    Ok(())
}

fn decode_typed_refs(cursor: &mut ExtCursor<'_>, budget: &mut WorkBudget) -> Result<Vec<TypedRef>> {
    let count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
    if count > MAX_REFS_PER_ITEM {
        return Err(Error::BudgetExceeded {
            resource: "typed_refs",
            limit: MAX_REFS_PER_ITEM as u64,
            requested: count as u64,
        });
    }
    budget.pay(count as u64)?;
    let mut refs = try_vec_with_capacity::<TypedRef>(count)?;
    for _ in 0..count {
        let kind = RefKind::from_u8(cursor.read_u8()?);
        let strength = RefStrength::from_u8(cursor.read_u8()?)?;
        let target_id = cursor.read_u64()?;
        refs.push(TypedRef {
            kind,
            strength,
            target_id,
        });
    }
    Ok(refs)
}

fn encode_binding(binding: &BindingKind, out: &mut Vec<u8>) -> Result<()> {
    match binding {
        BindingKind::DocumentScoped => {
            out.push(0);
        }
        BindingKind::EntityAttached {
            target_id,
            on_delete,
            target_fingerprint,
            on_target_modify,
        } => {
            out.push(1);
            out.extend_from_slice(&target_id.0.to_le_bytes());
            out.push(on_delete.to_u8());
            out.push(on_target_modify.to_u8());
            out.extend_from_slice(&target_fingerprint.to_le_bytes());
        }
        BindingKind::MultiEntityAttached {
            target_ids,
            on_any_delete,
            target_fingerprints,
            on_target_modify,
        } => {
            out.push(2);
            out.push(on_any_delete.to_u8());
            out.push(on_target_modify.to_u8());
            let count = u32::try_from(target_ids.len())
                .map_err(|_| Error::InvalidData("multi target count exceeds u32"))?;
            out.extend_from_slice(&count.to_le_bytes());
            for (&tid, &fp) in target_ids.iter().zip(target_fingerprints.iter()) {
                out.extend_from_slice(&tid.0.to_le_bytes());
                out.extend_from_slice(&fp.to_le_bytes());
            }
        }
    }
    Ok(())
}

fn decode_binding(cursor: &mut ExtCursor<'_>, budget: &mut WorkBudget) -> Result<BindingKind> {
    match cursor.read_u8()? {
        0 => Ok(BindingKind::DocumentScoped),
        1 => {
            let target_id = EntityId::new(cursor.read_u64()?)?;
            let on_delete = OnDeletePolicy::from_u8(cursor.read_u8()?)?;
            let on_target_modify = OnTargetModifyPolicy::from_u8(cursor.read_u8()?)?;
            let target_fingerprint = cursor.read_u64()?;
            Ok(BindingKind::EntityAttached {
                target_id,
                on_delete,
                target_fingerprint,
                on_target_modify,
            })
        }
        2 => {
            let on_any_delete = OnDeletePolicy::from_u8(cursor.read_u8()?)?;
            let on_target_modify = OnTargetModifyPolicy::from_u8(cursor.read_u8()?)?;
            let count = try_u64_to_usize(u64::from(cursor.read_u32()?))?;
            if count == 0 {
                return Err(Error::InvalidData(
                    "MultiEntityAttached must reference at least one target_id",
                ));
            }
            if count > MAX_MULTI_TARGETS {
                return Err(Error::BudgetExceeded {
                    resource: "multi_entity_targets",
                    limit: MAX_MULTI_TARGETS as u64,
                    requested: count as u64,
                });
            }
            budget.pay(count as u64)?;
            let mut target_ids = try_vec_with_capacity::<EntityId>(count)?;
            let mut target_fingerprints = try_vec_with_capacity::<u64>(count)?;
            for _ in 0..count {
                target_ids.push(EntityId::new(cursor.read_u64()?)?);
                target_fingerprints.push(cursor.read_u64()?);
            }
            Ok(BindingKind::MultiEntityAttached {
                target_ids,
                on_any_delete,
                target_fingerprints,
                on_target_modify,
            })
        }
        _ => Err(Error::InvalidData("invalid BindingKind tag")),
    }
}

struct ExtCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ExtCursor<'a> {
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
