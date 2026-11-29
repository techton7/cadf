//! Host-specific round-trip conformance policy helpers.
//!
//! Host-specific tolerance profiles and synthesized default filters (such as empty
//! host-created layouts or standard symbol table entries) live strictly here in
//! `cadf-adapter` and NEVER in `cadf` core or CLI.

use alloc::collections::BTreeSet;
use alloc::string::{String, ToString};

use cadf::{diff_documents_semantic, Document, SemanticDiffOptions, SemanticDiffReport};

use crate::error::{AdapterResult, DiagnosticCode};

/// Identifies a target CAD host family for conformance policy selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostProfile {
    /// Strict host-neutral profile with zero synthesized defaults tolerated.
    Generic,
    /// AutoCAD (ARX) host profile tolerating empty default layouts and built-in table defaults.
    AutoCad,
    /// BricsCAD (BRX) host profile tolerating empty default layouts and built-in table defaults.
    BricsCad,
}

/// Host-specific conformance policy applied during round-trip verification.
#[derive(Debug, Clone, PartialEq)]
pub struct HostConformancePolicy {
    /// Target host profile.
    pub profile: HostProfile,
    /// Host-neutral semantic diff options forwarded to [`cadf::diff_documents_semantic`].
    pub diff_options: SemanticDiffOptions,
    /// Empty layout names that a host may synthesize automatically on blank drawing open.
    pub tolerated_synthesized_layouts: BTreeSet<String>,
    /// Unreferenced layer names that a host may synthesize automatically.
    pub tolerated_synthesized_layers: BTreeSet<String>,
    /// Unreferenced linetype names that a host may synthesize automatically.
    pub tolerated_synthesized_linetypes: BTreeSet<String>,
    /// Unreferenced text style names that a host may synthesize automatically.
    pub tolerated_synthesized_text_styles: BTreeSet<String>,
    /// Diagnostic warning codes acceptable for this host profile.
    pub allowed_warning_codes: BTreeSet<DiagnosticCode>,
}

impl Default for HostConformancePolicy {
    fn default() -> Self {
        Self::for_profile(HostProfile::Generic)
    }
}

impl HostConformancePolicy {
    /// Builds a recommended [`HostConformancePolicy`] for `profile`.
    #[must_use]
    pub fn for_profile(profile: HostProfile) -> Self {
        match profile {
            HostProfile::Generic => Self {
                profile,
                diff_options: SemanticDiffOptions::default(),
                tolerated_synthesized_layouts: BTreeSet::new(),
                tolerated_synthesized_layers: BTreeSet::new(),
                tolerated_synthesized_linetypes: BTreeSet::new(),
                tolerated_synthesized_text_styles: BTreeSet::new(),
                allowed_warning_codes: BTreeSet::new(),
            },
            HostProfile::AutoCad | HostProfile::BricsCad => {
                let mut layouts = BTreeSet::new();
                layouts.insert("Layout1".to_string());
                layouts.insert("Layout2".to_string());

                let mut layers = BTreeSet::new();
                layers.insert("0".to_string());
                layers.insert("Defpoints".to_string());

                let mut linetypes = BTreeSet::new();
                linetypes.insert("ByBlock".to_string());
                linetypes.insert("ByLayer".to_string());
                linetypes.insert("Continuous".to_string());
                linetypes.insert("CONTINUOUS".to_string());

                let mut text_styles = BTreeSet::new();
                text_styles.insert("Standard".to_string());
                text_styles.insert("STANDARD".to_string());

                Self {
                    profile,
                    diff_options: SemanticDiffOptions {
                        tol: 1e-9,
                        ignore_metadata_timestamps: true,
                        ignore_unreferenced_tables: true,
                    },
                    tolerated_synthesized_layouts: layouts,
                    tolerated_synthesized_layers: layers,
                    tolerated_synthesized_linetypes: linetypes,
                    tolerated_synthesized_text_styles: text_styles,
                    allowed_warning_codes: BTreeSet::new(),
                }
            }
        }
    }
}

/// Returns a filtered clone of `candidate` with empty host-synthesized defaults (listed in
/// `policy`) removed when they do not exist in `reference` and hold zero entities.
#[must_use]
pub fn filter_document_for_conformance(
    reference: &Document,
    candidate: &Document,
    policy: &HostConformancePolicy,
) -> Document {
    let mut filtered = candidate.clone();

    let ref_layout_names: BTreeSet<&str> = reference
        .tables
        .layouts
        .iter()
        .filter_map(|l| reference.strings.get(l.name))
        .collect();

    let mut dropped_spaces = BTreeSet::new();
    filtered.tables.layouts.retain(|layout| {
        let Some(name) = candidate.strings.get(layout.name) else {
            return true;
        };
        if !ref_layout_names.contains(name)
            && policy.tolerated_synthesized_layouts.contains(name)
            && candidate
                .spaces
                .get(&layout.space_id)
                .is_none_or(|ents| ents.is_empty())
            && !candidate
                .extensions
                .custom_entities
                .iter()
                .any(|ce| ce.space_id == layout.space_id)
        {
            dropped_spaces.insert(layout.space_id);
            return false;
        }
        true
    });

    for sp in dropped_spaces {
        filtered.spaces.remove(&sp);
    }

    filtered
}

/// Verifies a host round-trip by applying `policy` conformance filtering to `candidate` and
/// running host-neutral [`cadf::diff_documents_semantic`] against `reference`.
pub fn verify_host_roundtrip(
    reference: &Document,
    candidate: &Document,
    policy: &HostConformancePolicy,
) -> AdapterResult<SemanticDiffReport> {
    let normalized = filter_document_for_conformance(reference, candidate, policy);
    let report = diff_documents_semantic(reference, &normalized, &policy.diff_options)?;
    Ok(report)
}
