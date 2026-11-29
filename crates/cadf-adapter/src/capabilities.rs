//! Host capability flags, fallback policies, and geometric lowering configuration.

use core::f64::consts::PI;

use crate::error::{AdapterError, AdapterResult};

/// Policy governing how unsupported CADF entities/features are handled when writing to a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FallbackPolicy {
    /// Deterministically lower unsupported features to simpler primitives and emit warnings.
    #[default]
    DegradeWithWarning,
    /// Abort translation immediately with [`AdapterError::UnsupportedFeature`].
    StrictReject,
}

/// Configuration controlling deterministic geometric subdivision during fallback lowering.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoweringConfig {
    /// Maximum chordal deviation allowed when sampling curved primitives (`> 0.0`, finite).
    pub chord_tolerance: f64,
    /// Maximum angular sweep per segment in radians (`> 0.0`, finite).
    pub max_angle_step: f64,
    /// Minimum segments generated for curved primitives (`>= 1`).
    pub min_segments: usize,
    /// Hard upper bound on segments generated per curve or arc span (`>= min_segments`).
    pub max_segments: usize,
    /// Number of sample segments per non-empty knot span when lowering a `Spline` (`>= 1`).
    pub spline_samples_per_span: usize,
}

impl Default for LoweringConfig {
    fn default() -> Self {
        Self {
            chord_tolerance: 1e-3,
            max_angle_step: PI / 18.0,
            min_segments: 4,
            max_segments: 256,
            spline_samples_per_span: 16,
        }
    }
}

impl LoweringConfig {
    /// Validates all numeric bounds on this [`LoweringConfig`].
    pub fn validate(&self) -> AdapterResult<()> {
        if !self.chord_tolerance.is_finite() || self.chord_tolerance <= 0.0 {
            return Err(AdapterError::InvalidGeometry {
                entity_id: None,
                reason: "chord_tolerance must be finite and > 0",
            });
        }
        if !self.max_angle_step.is_finite() || self.max_angle_step <= 0.0 {
            return Err(AdapterError::InvalidGeometry {
                entity_id: None,
                reason: "max_angle_step must be finite and > 0",
            });
        }
        if self.min_segments == 0 {
            return Err(AdapterError::InvalidGeometry {
                entity_id: None,
                reason: "min_segments must be >= 1",
            });
        }
        if self.max_segments < self.min_segments {
            return Err(AdapterError::InvalidGeometry {
                entity_id: None,
                reason: "max_segments must be >= min_segments",
            });
        }
        if self.spline_samples_per_span == 0 {
            return Err(AdapterError::InvalidGeometry {
                entity_id: None,
                reason: "spline_samples_per_span must be >= 1",
            });
        }
        Ok(())
    }
}

/// Capabilities advertised by a CAD host adapter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostCapabilities {
    /// Whether the host natively supports `EntityGeometry::Spline`.
    pub supports_spline: bool,
    /// Whether the host natively supports `EntityGeometry::Ellipse`.
    pub supports_ellipse: bool,
    /// Whether the host natively supports `EntityGeometry::Hatch`.
    pub supports_hatch: bool,
    /// Whether the host natively supports non-zero bulges on `EntityGeometry::LwPolyline`.
    pub supports_lwpolyline_bulge: bool,
    /// Whether the host natively supports `BlockInsert` `MINSERT` grids (`rows > 1 || cols > 1`).
    pub supports_minsert: bool,
    /// Whether the host supports preserving `CustomEntityEnvelope` payloads via `CustomEntityPort`.
    pub supports_custom_entities: bool,
    /// Whether the host supports preserving `ExtensionRecord` payloads via `ExtensionDataPort`.
    pub supports_extensions: bool,
    /// Whether the host supports per-space relative draw order via `DrawOrderPort`.
    pub supports_draw_order: bool,
    /// Whether the host supports persistent handle mapping via `PersistentHandlePort`.
    pub supports_persistent_handles: bool,
    /// Fallback policy when a feature is not supported.
    pub fallback_policy: FallbackPolicy,
    /// Geometric lowering parameters for fallback subdivision.
    pub lowering: LoweringConfig,
}

impl Default for HostCapabilities {
    fn default() -> Self {
        Self::full()
    }
}

impl HostCapabilities {
    /// Returns capabilities advertising full native support for all CADF v0.1 features.
    #[must_use]
    pub fn full() -> Self {
        Self {
            supports_spline: true,
            supports_ellipse: true,
            supports_hatch: true,
            supports_lwpolyline_bulge: true,
            supports_minsert: true,
            supports_custom_entities: true,
            supports_extensions: true,
            supports_draw_order: true,
            supports_persistent_handles: true,
            fallback_policy: FallbackPolicy::DegradeWithWarning,
            lowering: LoweringConfig::default(),
        }
    }

    /// Returns minimal capabilities where complex primitives require fallback lowering.
    #[must_use]
    pub fn minimal() -> Self {
        Self {
            supports_spline: false,
            supports_ellipse: false,
            supports_hatch: false,
            supports_lwpolyline_bulge: false,
            supports_minsert: false,
            supports_custom_entities: false,
            supports_extensions: false,
            supports_draw_order: false,
            supports_persistent_handles: false,
            fallback_policy: FallbackPolicy::DegradeWithWarning,
            lowering: LoweringConfig::default(),
        }
    }
}
