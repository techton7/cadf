//! Host-neutral CADF custom adapter SDK.
//!
//! Provides:
//! - Core host traits ([`HostReader`], [`HostWriter`]) and optional capability ports
//! - Pre-write safety guards (iterative Kahn block topological sort, space ID disjointness,
//!   global `EntityId` uniqueness)
//! - Deterministic fallback lowering (`Spline`, `Ellipse`, `Hatch`, `LwPolyline` bulges,
//!   `MINSERT` grids, `CustomEntityEnvelope` proxy geometry)
//! - Pure `no_std` Arbitrary Axis Algorithm coordinate math (OCS <-> WCS)
//! - Explicit bidirectional `$INSUNITS` <-> [`cadf::Units`] lookup table
//! - Host-specific round-trip conformance policy helpers kept strictly outside `cadf` core

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]
#![warn(missing_docs)]
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod capabilities;
pub mod conformance;
pub mod error;
pub mod fallback;
pub mod id_map;
pub mod math;
pub mod pipeline;
pub mod ports;
pub mod units;
pub mod validate;

pub use capabilities::{FallbackPolicy, HostCapabilities, LoweringConfig};
pub use conformance::{
    filter_document_for_conformance, verify_host_roundtrip, HostConformancePolicy, HostProfile,
};
pub use error::{
    AdapterDiagnostic, AdapterError, AdapterResult, DiagnosticCode, DiagnosticSeverity,
};
pub use fallback::{
    apply_fallbacks_for_entity, expand_minsert, lower_custom_entity_to_proxy, lower_ellipse,
    lower_hatch, lower_lwpolyline_bulges, lower_spline,
};
pub use id_map::IdMap;
pub use math::{arbitrary_axis_basis, normalize_unit_extrusion, ocs_to_wcs, wcs_to_ocs};
pub use pipeline::{read_document_from_host, write_document_to_host, AdapterReport};
pub use ports::{
    CustomEntityPort, DrawOrderPort, ExtensionDataPort, HostReader, HostWriter,
    PersistentHandlePort, ProgressPort,
};
pub use units::{cadf_units_to_insunits, insunits_to_cadf_units};
pub use validate::{
    toposort_blocks, validate_document_for_host_write, validate_global_entity_id_uniqueness,
    validate_space_id_disjointness,
};
