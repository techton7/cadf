//! Comprehensive integration tests for `cadf-adapter` (Slice S1 Section 6.3).

use std::collections::BTreeMap;
use std::f64::consts::PI;

use cadf::{
    Aabb3, BlockDefinition, BlockId, Color, CommonProps, CoreTables, CustomEntityEnvelope,
    Document, Entity, EntityGeometry, EntityId, ExtensionDecl, ExtensionRecord, ExtensionStore,
    HatchLoop, IdGenerator, Layer, LayerFlags, LayerId, Layout, LayoutKind, Linetype, LinetypeId,
    Metadata, OnDeletePolicy, OnTargetModifyPolicy, SpaceId, StringPool, TransformPolicy, Units,
    IDENTITY_TRANSFORM,
};
use cadf_adapter::{
    arbitrary_axis_basis, cadf_units_to_insunits, insunits_to_cadf_units, normalize_unit_extrusion,
    ocs_to_wcs, read_document_from_host, toposort_blocks, validate_global_entity_id_uniqueness,
    validate_space_id_disjointness, verify_host_roundtrip, wcs_to_ocs, write_document_to_host,
    AdapterError, AdapterResult, CustomEntityPort, DiagnosticCode, DrawOrderPort,
    ExtensionDataPort, FallbackPolicy, HostCapabilities, HostConformancePolicy, HostProfile,
    HostReader, HostWriter, IdMap, ProgressPort,
};

fn base_doc() -> Document {
    let mut doc = Document::new();
    let l0 = doc.strings.intern("0").unwrap();
    let lt0 = doc.strings.intern("CONTINUOUS").unwrap();
    let ltd = doc.strings.intern("Solid").unwrap();
    let model = doc.strings.intern("Model").unwrap();
    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: lt0,
        description: ltd,
        dashes: Vec::new(),
    });
    doc.tables.layers.push(Layer {
        id: LayerId(0),
        name: l0,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });
    doc.tables.layouts.push(Layout {
        space_id: SpaceId(0),
        name: model,
        kind: LayoutKind::ModelSpace,
        extents: Aabb3::new([0.0, 0.0, 0.0], [100.0, 100.0, 0.0]).unwrap(),
        active: true,
    });
    doc
}

#[test]
fn toposort_rejects_cycle_and_orders_nested_blocks_leaf_first() {
    let mut doc = base_doc();
    let na = doc.strings.intern("BlockA").unwrap();
    let nb = doc.strings.intern("BlockB").unwrap();
    let aabb = Aabb3::from_point([0.0, 0.0, 0.0]).unwrap();
    doc.tables.blocks.push(BlockDefinition {
        id: BlockId(1),
        name: na,
        base_point: [0.0, 0.0, 0.0],
        local_aabb: aabb,
        space_id: SpaceId(10),
    });
    doc.tables.blocks.push(BlockDefinition {
        id: BlockId(2),
        name: nb,
        base_point: [0.0, 0.0, 0.0],
        local_aabb: aabb,
        space_id: SpaceId(11),
    });

    let mut ids = IdGenerator::new(1);
    // A -> B
    doc.spaces.entry(SpaceId(10)).or_default().push(Entity {
        common: CommonProps::new(ids.next_id(), 0, LayerId(0)),
        geometry: EntityGeometry::BlockInsert {
            block_id: BlockId(2),
            position: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            rotation: 0.0,
            rows: 1,
            cols: 1,
            row_spacing: 0.0,
            col_spacing: 0.0,
            extrusion: None,
        },
    });

    // Acyclic: B must come before A.
    let order = toposort_blocks(&doc.tables.blocks, &doc.spaces).unwrap();
    assert_eq!(order, vec![BlockId(2), BlockId(1)]);

    // Now add B -> A cycle.
    doc.spaces.entry(SpaceId(11)).or_default().push(Entity {
        common: CommonProps::new(ids.next_id(), 0, LayerId(0)),
        geometry: EntityGeometry::BlockInsert {
            block_id: BlockId(1),
            position: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            rotation: 0.0,
            rows: 1,
            cols: 1,
            row_spacing: 0.0,
            col_spacing: 0.0,
            extrusion: None,
        },
    });
    let err = toposort_blocks(&doc.tables.blocks, &doc.spaces).unwrap_err();
    match err {
        AdapterError::CyclicBlockReference { cycle } => {
            assert_eq!(cycle, vec![BlockId(1), BlockId(2)]);
        }
        other => panic!("expected CyclicBlockReference, got {other:?}"),
    }
}

#[test]
fn toposort_handles_deep_chain_iteratively() {
    let mut doc = base_doc();
    let aabb = Aabb3::from_point([0.0, 0.0, 0.0]).unwrap();
    let mut ids = IdGenerator::new(99);
    let depth = 500u32;
    for i in 0..depth {
        let name = doc.strings.intern(&format!("B{i}")).unwrap();
        doc.tables.blocks.push(BlockDefinition {
            id: BlockId(i + 1),
            name,
            base_point: [0.0, 0.0, 0.0],
            local_aabb: aabb,
            space_id: SpaceId(100 + i),
        });
        if i + 1 < depth {
            doc.spaces
                .entry(SpaceId(100 + i))
                .or_default()
                .push(Entity {
                    common: CommonProps::new(ids.next_id(), 0, LayerId(0)),
                    geometry: EntityGeometry::BlockInsert {
                        block_id: BlockId(i + 2),
                        position: [0.0, 0.0, 0.0],
                        scale: [1.0, 1.0, 1.0],
                        rotation: 0.0,
                        rows: 1,
                        cols: 1,
                        row_spacing: 0.0,
                        col_spacing: 0.0,
                        extrusion: None,
                    },
                });
        }
    }
    let order = toposort_blocks(&doc.tables.blocks, &doc.spaces).unwrap();
    assert_eq!(order.len(), depth as usize);
    assert_eq!(order[0], BlockId(depth));
    assert_eq!(order[order.len() - 1], BlockId(1));
}

#[test]
fn rejects_overlapping_block_and_layout_space_id_and_duplicate_entity_id() {
    let mut doc = base_doc();
    let nb = doc.strings.intern("ConflictBlock").unwrap();
    doc.tables.blocks.push(BlockDefinition {
        id: BlockId(1),
        name: nb,
        base_point: [0.0, 0.0, 0.0],
        local_aabb: Aabb3::from_point([0.0, 0.0, 0.0]).unwrap(),
        space_id: SpaceId(0), // Collides with ModelSpace layout!
    });
    let err = validate_space_id_disjointness(&doc.tables).unwrap_err();
    assert!(matches!(
        err,
        AdapterError::SpaceIdConflict {
            space_id: SpaceId(0)
        }
    ));

    // Fix space_id, test duplicate EntityId across spaces.
    doc.tables.blocks[0].space_id = SpaceId(50);
    validate_space_id_disjointness(&doc.tables).unwrap();

    let dup_id = EntityId::new(777).unwrap();
    doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
        common: CommonProps::new(dup_id, 0, LayerId(0)),
        geometry: EntityGeometry::Point([0.0, 0.0, 0.0]),
    });
    doc.spaces.entry(SpaceId(50)).or_default().push(Entity {
        common: CommonProps::new(dup_id, 0, LayerId(0)),
        geometry: EntityGeometry::Point([1.0, 0.0, 0.0]),
    });
    let err = validate_global_entity_id_uniqueness(&doc).unwrap_err();
    assert!(matches!(err, AdapterError::DuplicateEntityId { entity_id } if entity_id == dup_id));
}

#[test]
fn insunits_bijective_mapping_all_15_variants() {
    let all_units = [
        (Units::Unitless, 0u16),
        (Units::Inches, 1),
        (Units::Feet, 2),
        (Units::Miles, 3),
        (Units::Millimeters, 4),
        (Units::Centimeters, 5),
        (Units::Meters, 6),
        (Units::Kilometers, 7),
        (Units::Microinches, 8),
        (Units::Mils, 9),
        (Units::Yards, 10),
        (Units::Microns, 13),
        (Units::Decimeters, 14),
        (Units::Decameters, 15),
        (Units::Hectometers, 16),
    ];
    for (unit, expected_ins) in all_units {
        assert_eq!(cadf_units_to_insunits(unit), expected_ins);
        assert_eq!(insunits_to_cadf_units(expected_ins), Some(unit));
    }
    // Angstroms (11), Nanometers (12), and >16 must return None.
    assert_eq!(insunits_to_cadf_units(11), None);
    assert_eq!(insunits_to_cadf_units(12), None);
    assert_eq!(insunits_to_cadf_units(17), None);
}

#[test]
fn arbitrary_axis_math_and_extrusion_normalization() {
    assert_eq!(normalize_unit_extrusion([0.0, 0.0, 1.0], 1e-12), None);
    assert_eq!(normalize_unit_extrusion([0.0, 0.0, 5.0], 1e-12), None);
    assert_eq!(normalize_unit_extrusion([0.0, 0.0, 0.0], 1e-12), None);
    let tilted = normalize_unit_extrusion([0.0, 3.0, 4.0], 1e-12).unwrap();
    assert!((tilted[1] - 0.6).abs() < 1e-12);
    assert!((tilted[2] - 0.8).abs() < 1e-12);

    let normals = [
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.001, 0.002, 1.0],
        [1.0, 2.0, 3.0],
    ];
    let pt = [12.5, -7.25, 3.5];
    for n in normals {
        let (u, v, w) = arbitrary_axis_basis(n);
        let dot_uv = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
        let dot_uw = u[0] * w[0] + u[1] * w[1] + u[2] * w[2];
        let dot_vw = v[0] * w[0] + v[1] * w[1] + v[2] * w[2];
        assert!(dot_uv.abs() < 1e-12);
        assert!(dot_uw.abs() < 1e-12);
        assert!(dot_vw.abs() < 1e-12);

        let wcs = ocs_to_wcs(pt, n);
        let back = wcs_to_ocs(wcs, n);
        assert!((back[0] - pt[0]).abs() < 1e-12);
        assert!((back[1] - pt[1]).abs() < 1e-12);
        assert!((back[2] - pt[2]).abs() < 1e-12);
    }
}

#[test]
fn id_map_bidirectional_and_deterministic() {
    let mut map = IdMap::new(42);
    let e1 = map.get_or_allocate(0x100);
    assert_eq!(map.get_or_allocate(0x100), e1);
    assert_eq!(map.handle_for_entity(e1), Some(0x100));
    assert_eq!(map.entity_for_handle(0x100), Some(e1));

    let e2 = EntityId::new(500).unwrap();
    map.insert(0x200, e2).unwrap();
    assert_eq!(map.entity_for_handle(0x200), Some(e2));
    // Conflicting handle for same EntityId fails.
    assert!(map.insert(0x300, e2).is_err());
}

struct MockHost {
    caps: HostCapabilities,
    metadata: Option<Metadata>,
    tables: Option<CoreTables>,
    entities: BTreeMap<SpaceId, Vec<Entity>>,
    draw_orders: BTreeMap<SpaceId, Vec<EntityId>>,
    extensions: ExtensionStore,
    custom_entities: Vec<CustomEntityEnvelope>,
    cancelled: bool,
    stages: Vec<String>,
}

impl MockHost {
    fn new(caps: HostCapabilities) -> Self {
        Self {
            caps,
            metadata: None,
            tables: None,
            entities: BTreeMap::new(),
            draw_orders: BTreeMap::new(),
            extensions: ExtensionStore::default(),
            custom_entities: Vec::new(),
            cancelled: false,
            stages: Vec::new(),
        }
    }
}

impl DrawOrderPort for MockHost {
    fn read_draw_order(&mut self, space_id: SpaceId) -> AdapterResult<Vec<EntityId>> {
        Ok(self.draw_orders.get(&space_id).cloned().unwrap_or_default())
    }

    fn write_draw_order(
        &mut self,
        space_id: SpaceId,
        ordered_ids: &[EntityId],
    ) -> AdapterResult<()> {
        self.draw_orders.insert(space_id, ordered_ids.to_vec());
        Ok(())
    }
}

impl ExtensionDataPort for MockHost {
    fn read_extensions(&mut self) -> AdapterResult<ExtensionStore> {
        Ok(self.extensions.clone())
    }

    fn write_extensions(&mut self, store: &ExtensionStore) -> AdapterResult<()> {
        self.extensions = store.clone();
        Ok(())
    }
}

impl CustomEntityPort for MockHost {
    fn read_custom_entities(&mut self) -> AdapterResult<Vec<CustomEntityEnvelope>> {
        Ok(self.custom_entities.clone())
    }

    fn write_custom_entities(&mut self, envelopes: &[CustomEntityEnvelope]) -> AdapterResult<()> {
        self.custom_entities = envelopes.to_vec();
        Ok(())
    }
}

impl ProgressPort for MockHost {
    fn on_progress(&mut self, _completed: u64, _total: u64, stage: &str) {
        self.stages.push(stage.to_string());
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

impl HostWriter for MockHost {
    fn capabilities(&self) -> HostCapabilities {
        self.caps
    }
    fn begin_write(&mut self) -> AdapterResult<()> {
        Ok(())
    }
    fn write_metadata(&mut self, metadata: &Metadata, _strings: &StringPool) -> AdapterResult<()> {
        self.metadata = Some(metadata.clone());
        Ok(())
    }
    fn write_tables(&mut self, tables: &CoreTables, _strings: &StringPool) -> AdapterResult<()> {
        self.tables = Some(tables.clone());
        Ok(())
    }
    fn write_entities(
        &mut self,
        space_id: SpaceId,
        entities: &[Entity],
        _strings: &StringPool,
    ) -> AdapterResult<()> {
        self.entities
            .entry(space_id)
            .or_default()
            .extend(entities.iter().cloned());
        Ok(())
    }
    fn finish_write(&mut self) -> AdapterResult<()> {
        Ok(())
    }
    fn draw_order_port(&mut self) -> Option<&mut dyn DrawOrderPort> {
        self.caps.supports_draw_order.then_some(self)
    }
    fn extension_data_port(&mut self) -> Option<&mut dyn ExtensionDataPort> {
        self.caps.supports_extensions.then_some(self)
    }
    fn custom_entity_port(&mut self) -> Option<&mut dyn CustomEntityPort> {
        self.caps.supports_custom_entities.then_some(self)
    }
    fn progress_port(&mut self) -> Option<&mut dyn ProgressPort> {
        Some(self)
    }
}

impl HostReader for MockHost {
    fn capabilities(&self) -> HostCapabilities {
        self.caps
    }
    fn read_metadata(&mut self, _strings: &mut StringPool) -> AdapterResult<Metadata> {
        Ok(self.metadata.clone().unwrap_or_default())
    }
    fn read_tables(&mut self, _strings: &mut StringPool) -> AdapterResult<CoreTables> {
        Ok(self.tables.clone().unwrap_or_default())
    }
    fn read_entities(
        &mut self,
        _strings: &mut StringPool,
        batch_size: usize,
        sink: &mut dyn FnMut(SpaceId, Vec<Entity>) -> AdapterResult<()>,
    ) -> AdapterResult<()> {
        for (&sp, ents) in &self.entities {
            for chunk in ents.chunks(batch_size.max(1)) {
                sink(sp, chunk.to_vec())?;
            }
        }
        Ok(())
    }
    fn draw_order_port(&mut self) -> Option<&mut dyn DrawOrderPort> {
        self.caps.supports_draw_order.then_some(self)
    }
    fn extension_data_port(&mut self) -> Option<&mut dyn ExtensionDataPort> {
        self.caps.supports_extensions.then_some(self)
    }
    fn custom_entity_port(&mut self) -> Option<&mut dyn CustomEntityPort> {
        self.caps.supports_custom_entities.then_some(self)
    }
    fn progress_port(&mut self) -> Option<&mut dyn ProgressPort> {
        Some(self)
    }
}

fn build_complex_doc() -> Document {
    let mut doc = base_doc();
    let pat = doc.strings.intern("SOLID").unwrap();
    let blk_name = doc.strings.intern("TileBlock").unwrap();
    doc.tables.blocks.push(BlockDefinition {
        id: BlockId(1),
        name: blk_name,
        base_point: [0.0, 0.0, 0.0],
        local_aabb: Aabb3::from_point([0.0, 0.0, 0.0]).unwrap(),
        space_id: SpaceId(20),
    });

    let mut ids = IdGenerator::new(7);
    let e_spline = ids.next_id();
    let e_ellipse = ids.next_id();
    let e_hatch = ids.next_id();
    let e_bulge = ids.next_id();
    let e_minsert = ids.next_id();
    let e_custom = ids.next_id();

    doc.spaces.entry(SpaceId(0)).or_default().extend([
        Entity {
            common: CommonProps::new(e_spline, 1, LayerId(0)),
            geometry: EntityGeometry::Spline {
                degree: 2,
                knots: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
                control_points: vec![[0.0, 0.0, 0.0], [5.0, 10.0, 0.0], [10.0, 0.0, 0.0]],
                weights: Vec::new(),
                closed: false,
            },
        },
        Entity {
            common: CommonProps::new(e_ellipse, 2, LayerId(0)),
            geometry: EntityGeometry::Ellipse {
                center: [0.0, 0.0, 0.0],
                major_axis: [10.0, 0.0, 0.0],
                minor_ratio: 0.5,
                start_param: 0.0,
                end_param: 2.0 * PI,
                extrusion: None,
            },
        },
        Entity {
            common: CommonProps::new(e_hatch, 3, LayerId(0)),
            geometry: EntityGeometry::Hatch {
                loops: vec![HatchLoop {
                    vertices: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
                    bulges: Vec::new(),
                }],
                pattern_name: pat,
                solid: true,
                angle: 0.0,
                scale: 1.0,
                elevation: 0.0,
                extrusion: None,
            },
        },
        Entity {
            common: CommonProps::new(e_bulge, 4, LayerId(0)),
            geometry: EntityGeometry::LwPolyline {
                vertices: vec![[0.0, 0.0], [10.0, 0.0]],
                bulges: vec![(0, 1.0)], // semicircle
                widths: Vec::new(),
                closed: false,
                elevation: 0.0,
                extrusion: None,
            },
        },
        Entity {
            common: CommonProps::new(e_minsert, 5, LayerId(0)),
            geometry: EntityGeometry::BlockInsert {
                block_id: BlockId(1),
                position: [0.0, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                rotation: 0.0,
                rows: 2,
                cols: 3,
                row_spacing: 5.0,
                col_spacing: 4.0,
                extrusion: None,
            },
        },
    ]);

    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        version_major: 1,
        version_minor: 0,
        name: "cadf.test.custom".to_string(),
    });
    doc.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: e_custom,
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(0),
        draw_order: 6,
        aabb: Aabb3::new([0.0, 0.0, 0.0], [5.0, 5.0, 5.0]).unwrap(),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Rigid2D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![1, 2, 3, 4],
    });
    doc.extensions.records.push(ExtensionRecord {
        record_id: 1,
        extension_id: 1,
        binding: cadf::BindingKind::EntityAttached {
            target_id: e_spline,
            on_delete: OnDeletePolicy::CascadeDelete,
            target_fingerprint: 0,
            on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
        },
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![9, 8, 7],
    });
    doc
}

#[test]
fn degrade_with_warning_vs_strict_reject_for_all_fallbacks() {
    let doc = build_complex_doc();

    // DegradeWithWarning on minimal host lowers all 6 features and emits warnings.
    let mut minimal_host = MockHost::new(HostCapabilities::minimal());
    let report = write_document_to_host(&doc, &mut minimal_host, 16).unwrap();
    let codes: Vec<DiagnosticCode> = report.diagnostics.iter().map(|d| d.code).collect();
    assert!(codes.contains(&DiagnosticCode::SplineLowered));
    assert!(codes.contains(&DiagnosticCode::EllipseLowered));
    assert!(codes.contains(&DiagnosticCode::HatchLowered));
    assert!(codes.contains(&DiagnosticCode::BulgeSubdivided));
    assert!(codes.contains(&DiagnosticCode::MinsertExpanded));
    assert!(codes.contains(&DiagnosticCode::CustomEntityProxied));

    let written = minimal_host.entities.get(&SpaceId(0)).unwrap();
    // 1 spline + 1 ellipse + 1 hatch loop + 1 bulge poly + 6 expanded minserts + 1 custom proxy = 11
    assert_eq!(written.len(), 11);

    // StrictReject aborts with UnsupportedFeature.
    let mut strict_caps = HostCapabilities::minimal();
    strict_caps.fallback_policy = FallbackPolicy::StrictReject;
    let mut strict_host = MockHost::new(strict_caps);
    let err = write_document_to_host(&doc, &mut strict_host, 16).unwrap_err();
    assert!(matches!(err, AdapterError::UnsupportedFeature { .. }));
}

#[test]
fn full_host_pipeline_roundtrip_and_cancellation() {
    let doc = build_complex_doc();
    let mut host = MockHost::new(HostCapabilities::full());
    let write_report = write_document_to_host(&doc, &mut host, 2).unwrap();
    assert!(write_report.diagnostics.is_empty());
    assert_eq!(write_report.entities_processed, 5);
    assert_eq!(write_report.custom_entities_processed, 1);

    let (read_doc, read_report) = read_document_from_host(&mut host, 2).unwrap();
    assert_eq!(read_report.entities_processed, 5);
    assert_eq!(read_report.custom_entities_processed, 1);
    assert_eq!(read_doc.extensions.custom_entities.len(), 1);
    assert_eq!(read_doc.extensions.records.len(), 1);

    // Cancellation stops pipeline immediately.
    host.cancelled = true;
    let err = write_document_to_host(&doc, &mut host, 2).unwrap_err();
    assert!(matches!(err, AdapterError::Cancelled));
}

#[test]
fn conformance_policy_tolerates_synthesized_layout1_only_for_host_profile() {
    let reference = base_doc();
    let mut candidate = base_doc();
    let layout1 = candidate.strings.intern("Layout1").unwrap();
    candidate.tables.layouts.push(Layout {
        space_id: SpaceId(1),
        name: layout1,
        kind: LayoutKind::PaperSpace,
        extents: Aabb3::from_point([0.0, 0.0, 0.0]).unwrap(),
        active: false,
    });

    // Generic profile rejects extra Layout1.
    let generic = HostConformancePolicy::for_profile(HostProfile::Generic);
    let rep_generic = verify_host_roundtrip(&reference, &candidate, &generic).unwrap();
    assert!(!rep_generic.is_empty());

    // AutoCad and BricsCad profiles tolerate empty synthesized Layout1.
    for profile in [HostProfile::AutoCad, HostProfile::BricsCad] {
        let policy = HostConformancePolicy::for_profile(profile);
        let rep = verify_host_roundtrip(&reference, &candidate, &policy).unwrap();
        assert!(
            rep.is_empty(),
            "unexpected diffs for {profile:?}: {:?}",
            rep.entries
        );
    }
}

struct MissingExtensionPortHost {
    inner: MockHost,
}

impl HostWriter for MissingExtensionPortHost {
    fn capabilities(&self) -> HostCapabilities {
        HostWriter::capabilities(&self.inner)
    }
    fn begin_write(&mut self) -> AdapterResult<()> {
        self.inner.begin_write()
    }
    fn write_metadata(&mut self, metadata: &Metadata, strings: &StringPool) -> AdapterResult<()> {
        self.inner.write_metadata(metadata, strings)
    }
    fn write_tables(&mut self, tables: &CoreTables, strings: &StringPool) -> AdapterResult<()> {
        self.inner.write_tables(tables, strings)
    }
    fn write_entities(
        &mut self,
        space_id: SpaceId,
        entities: &[Entity],
        strings: &StringPool,
    ) -> AdapterResult<()> {
        self.inner.write_entities(space_id, entities, strings)
    }
    fn finish_write(&mut self) -> AdapterResult<()> {
        self.inner.finish_write()
    }
    fn extension_data_port(&mut self) -> Option<&mut dyn ExtensionDataPort> {
        None
    }
}

#[test]
fn supports_extensions_true_with_none_port_routes_to_fallback_policy() {
    let mut doc = base_doc();
    let mut ids = IdGenerator::new(33);
    let e1 = ids.next_id();
    doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
        common: CommonProps::new(e1, 1, LayerId(0)),
        geometry: EntityGeometry::Point([1.0, 2.0, 0.0]),
    });
    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        version_major: 1,
        version_minor: 0,
        name: "cadf.test.ext".to_string(),
    });
    doc.extensions.records.push(ExtensionRecord {
        record_id: 1,
        extension_id: 1,
        binding: cadf::BindingKind::EntityAttached {
            target_id: e1,
            on_delete: OnDeletePolicy::CascadeDelete,
            target_fingerprint: 0,
            on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
        },
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![1, 2, 3],
    });

    // DegradeWithWarning emits UnmappedPropertyDropped instead of silently dropping.
    let mut warn_caps = HostCapabilities::full();
    warn_caps.supports_extensions = true;
    warn_caps.fallback_policy = FallbackPolicy::DegradeWithWarning;
    let mut warn_host = MissingExtensionPortHost {
        inner: MockHost::new(warn_caps),
    };
    let report = write_document_to_host(&doc, &mut warn_host, 16).unwrap();
    assert!(report
        .diagnostics
        .iter()
        .any(|d| d.code == DiagnosticCode::UnmappedPropertyDropped));

    // StrictReject returns AdapterError::UnsupportedFeature.
    let mut strict_caps = HostCapabilities::full();
    strict_caps.supports_extensions = true;
    strict_caps.fallback_policy = FallbackPolicy::StrictReject;
    let mut strict_host = MissingExtensionPortHost {
        inner: MockHost::new(strict_caps),
    };
    let err = write_document_to_host(&doc, &mut strict_host, 16).unwrap_err();
    assert!(matches!(
        err,
        AdapterError::UnsupportedFeature {
            feature: "ExtensionRecord",
            ..
        }
    ));
}

#[test]
fn conformance_filter_preserves_tolerated_layout_with_custom_entity() {
    let reference = base_doc();
    let mut candidate = base_doc();
    let layout1 = candidate.strings.intern("Layout1").unwrap();
    candidate.tables.layouts.push(Layout {
        space_id: SpaceId(1),
        name: layout1,
        kind: LayoutKind::PaperSpace,
        extents: Aabb3::from_point([0.0, 0.0, 0.0]).unwrap(),
        active: false,
    });
    candidate.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        version_major: 1,
        version_minor: 0,
        name: "cadf.test.custom".to_string(),
    });
    candidate
        .extensions
        .custom_entities
        .push(CustomEntityEnvelope {
            entity_id: EntityId::new(900).unwrap(),
            extension_id: 1,
            space_id: SpaceId(1),
            layer_id: LayerId(0),
            draw_order: 1,
            aabb: Aabb3::new([0.0, 0.0, 0.0], [5.0, 5.0, 0.0]).unwrap(),
            envelope_transform: IDENTITY_TRANSFORM,
            transform_policy: TransformPolicy::Rigid2D,
            proxy_geometry_ref: None,
            flags: 0,
            refs: Vec::new(),
            payload_bytes: vec![0xAA, 0xBB],
        });

    let policy = HostConformancePolicy::for_profile(HostProfile::AutoCad);
    let filtered = cadf_adapter::filter_document_for_conformance(&reference, &candidate, &policy);
    assert!(
        filtered
            .tables
            .layouts
            .iter()
            .any(|l| l.space_id == SpaceId(1)),
        "Layout1 holding a CustomEntityEnvelope must not be dropped"
    );
}
