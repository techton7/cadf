//! Structured error and diagnostic types for CADF host adapters.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use cadf::{BlockId, EntityId, SpaceId};

/// Result alias using [`AdapterError`].
pub type AdapterResult<T> = core::result::Result<T, AdapterError>;

/// Severity level for an [`AdapterDiagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticSeverity {
    /// Informational notice.
    Info,
    /// Non-fatal degradation or fallback warning.
    Warning,
    /// Fatal error diagnostic.
    Error,
}

/// Machine-readable diagnostic code emitted during adapter translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiagnosticCode {
    /// A `Spline` entity was lowered to a sampled `Polyline3d`.
    SplineLowered,
    /// An `Ellipse` entity was lowered to a sampled `Polyline3d`.
    EllipseLowered,
    /// A `Hatch` entity was lowered to boundary contour `LwPolyline` entities.
    HatchLowered,
    /// `LwPolyline` bulge arcs were subdivided into planar straight segments.
    BulgeSubdivided,
    /// A `BlockInsert` `MINSERT` grid was expanded into individual `BlockInsert` instances.
    MinsertExpanded,
    /// A `CustomEntityEnvelope` was degraded to its proxy geometry.
    CustomEntityProxied,
    /// A host `$INSUNITS` code had no direct CADF `Units` mapping and fell back to `Unitless`.
    UnmappedUnitFallback,
    /// An extension or metadata property could not be preserved by the host.
    UnmappedPropertyDropped,
    /// A host-synthesized default entry was filtered during conformance checking.
    HostDefaultSynthesized,
    /// General adapter diagnostic.
    Other,
}

/// Structured diagnostic emitted during host read/write translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterDiagnostic {
    /// Severity of the diagnostic.
    pub severity: DiagnosticSeverity,
    /// Machine-readable diagnostic code.
    pub code: DiagnosticCode,
    /// Optional entity identifier associated with this diagnostic.
    pub entity_id: Option<EntityId>,
    /// Human-readable diagnostic message.
    pub message: String,
}

impl AdapterDiagnostic {
    /// Creates a new warning diagnostic.
    #[must_use]
    pub fn warning(
        code: DiagnosticCode,
        entity_id: Option<EntityId>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Warning,
            code,
            entity_id,
            message: message.into(),
        }
    }

    /// Creates a new informational diagnostic.
    #[must_use]
    pub fn info(
        code: DiagnosticCode,
        entity_id: Option<EntityId>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            severity: DiagnosticSeverity::Info,
            code,
            entity_id,
            message: message.into(),
        }
    }
}

impl fmt::Display for AdapterDiagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.entity_id {
            Some(eid) => write!(
                f,
                "[{:?}:{:?}] entity={}: {}",
                self.severity, self.code, eid.0, self.message
            ),
            None => write!(f, "[{:?}:{:?}] {}", self.severity, self.code, self.message),
        }
    }
}

/// Error type returned by `cadf-adapter` validation, lowering, and host I/O pipelines.
#[derive(Debug)]
pub enum AdapterError {
    /// Underlying `cadf` core error.
    Cadf(cadf::Error),
    /// Block definition dependency graph contains a cycle.
    CyclicBlockReference {
        /// Sorted list of block IDs participating in or blocked by the cycle.
        cycle: Vec<BlockId>,
    },
    /// A `SpaceId` is used by both a `BlockDefinition` and a `Layout`.
    SpaceIdConflict {
        /// Conflicting space identifier.
        space_id: SpaceId,
    },
    /// An `EntityId` appears more than once across the document.
    DuplicateEntityId {
        /// Duplicate entity identifier.
        entity_id: EntityId,
    },
    /// Host lacks capability for a feature and `FallbackPolicy::StrictReject` is active.
    UnsupportedFeature {
        /// Name of the unsupported feature.
        feature: &'static str,
        /// Optional entity identifier that required the feature.
        entity_id: Option<EntityId>,
    },
    /// Invalid geometry or configuration parameter encountered during lowering.
    InvalidGeometry {
        /// Optional entity identifier.
        entity_id: Option<EntityId>,
        /// Static explanation of the invalidity.
        reason: &'static str,
    },
    /// Host-side I/O or database error.
    HostIo(String),
    /// Operation was cancelled via [`crate::ports::ProgressPort`].
    Cancelled,
    /// Other adapter error.
    Other(String),
}

impl fmt::Display for AdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cadf(err) => write!(f, "cadf error: {err}"),
            Self::CyclicBlockReference { cycle } => {
                write!(f, "cyclic block reference involving blocks: {cycle:?}")
            }
            Self::SpaceIdConflict { space_id } => {
                write!(
                    f,
                    "space_id {} is shared by both a BlockDefinition and a Layout",
                    space_id.0
                )
            }
            Self::DuplicateEntityId { entity_id } => {
                write!(f, "duplicate entity_id {} across document", entity_id.0)
            }
            Self::UnsupportedFeature { feature, entity_id } => match entity_id {
                Some(eid) => write!(
                    f,
                    "host does not support feature '{feature}' (entity={})",
                    eid.0
                ),
                None => write!(f, "host does not support feature '{feature}'"),
            },
            Self::InvalidGeometry { entity_id, reason } => match entity_id {
                Some(eid) => write!(f, "invalid geometry on entity {}: {reason}", eid.0),
                None => write!(f, "invalid geometry: {reason}"),
            },
            Self::HostIo(msg) => write!(f, "host I/O error: {msg}"),
            Self::Cancelled => write!(f, "adapter operation cancelled"),
            Self::Other(msg) => write!(f, "adapter error: {msg}"),
        }
    }
}

impl core::error::Error for AdapterError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Cadf(err) => Some(err),
            _ => None,
        }
    }
}

impl From<cadf::Error> for AdapterError {
    fn from(err: cadf::Error) -> Self {
        Self::Cadf(err)
    }
}
