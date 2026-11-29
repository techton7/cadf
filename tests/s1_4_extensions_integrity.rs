//! Slice 1.4 failure-mode verification tests:
//! - O(1) required-extension gating before reading entity chunks
//! - Stale R-tree defense on foreign-transformed `CustomEntityEnvelope`
//! - Orphan GC (`CascadeDelete`, `OrphanPreserve`, `RejectDelete`) & unreferenced blob detection
//! - Stale binding detection (`PreserveAndFlagStale`, `DropExtension`, `LockTargetGeometry`)
//! - Iterative, cycle-safe `PURGE` protection across cyclic hard-owner graphs and 5,000-node chains
//! - O(E) referential integrity verification & deterministic binary codec roundtrip

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use cadf::{
    canonical_geometry_fingerprint, decode_extensions_chunk, detect_stale_bindings,
    encode_extensions_chunk, partition_space_with_custom_entities, purge_unreferenced_tables,
    reconcile_extensions_on_save, verify_referential_integrity, Aabb3, BindingKind,
    BlockDefinition, BlockId, ChunkFlags, ChunkInput, ChunkKind, ChunkSource, CodecId, Color,
    CommonProps, ContainerReader, CoreTables, CustomEntityEnvelope, Entity, EntityGeometry,
    EntityId, Error, ExtensionDecl, ExtensionRecord, ExtensionStore, IntegrityIssue, Layer,
    LayerFlags, LayerId, Limits, Linetype, LinetypeId, OnDeletePolicy, OnTargetModifyPolicy,
    PartitionConfig, ReconcileOptions, RefKind, RefStrength, Result, SliceSource, SnapshotWriter,
    SpaceId, StringId, TextStyle, TextStyleId, TransformPolicy, TypedRef, WorkBudget,
    CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, CUSTOM_ENTITY_FLAG_INVALIDATED,
    EXTENSION_FLAG_STALE_BINDING, IDENTITY_TRANSFORM,
};

fn make_line(id: u64, layer: u32, draw_order: u32, start: [f64; 3], end: [f64; 3]) -> Entity {
    Entity {
        common: CommonProps::new(EntityId(id), draw_order, LayerId(layer)),
        geometry: EntityGeometry::Line { start, end },
    }
}

fn translate_mat4(tx: f64, ty: f64, tz: f64) -> [f64; 16] {
    [
        1.0, 0.0, 0.0, tx, //
        0.0, 1.0, 0.0, ty, //
        0.0, 0.0, 1.0, tz, //
        0.0, 0.0, 0.0, 1.0,
    ]
}

fn make_ext_decl(id: u16, name: &str) -> ExtensionDecl {
    ExtensionDecl {
        id,
        name: name.to_string(),
        version_major: 1,
        version_minor: 0,
    }
}

#[derive(Debug)]
struct CountingSliceSource<'a> {
    inner: SliceSource<'a>,
    read_calls: AtomicUsize,
    forbidden_range: (u64, u64),
    forbidden_hits: AtomicUsize,
}

impl<'a> CountingSliceSource<'a> {
    fn new(data: &'a [u8], forbidden_range: (u64, u64)) -> Self {
        Self {
            inner: SliceSource::new(data),
            read_calls: AtomicUsize::new(0),
            forbidden_range,
            forbidden_hits: AtomicUsize::new(0),
        }
    }
}

impl ChunkSource for &CountingSliceSource<'_> {
    fn len(&self) -> Result<u64> {
        self.inner.len()
    }

    fn read_range(&self, offset: u64, buf: &mut [u8]) -> Result<()> {
        self.read_calls.fetch_add(1, Ordering::SeqCst);
        let end = offset.saturating_add(buf.len() as u64);
        if offset < self.forbidden_range.1 && end > self.forbidden_range.0 {
            self.forbidden_hits.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.read_range(offset, buf)
    }
}

#[test]
fn required_extension_gating_fails_closed_in_o1_before_reading_entity_chunks() {
    let mut writer = SnapshotWriter::new();
    writer.add_extension(make_ext_decl(7, "cadf.ext.bim.walls"), true);
    writer.add_chunk(ChunkInput::New {
        chunk_id: 1,
        kind: ChunkKind::SpatialTile,
        flags: ChunkFlags::NONE,
        codec_id: CodecId::Raw,
        split_width: 1,
        data: &[0x55; 1024],
        dependencies: vec![],
    });
    let (bytes, _) = writer.write_to_vec().expect("write container");

    // Open with supported extension first to find exact entity chunk byte range.
    let ok_reader = ContainerReader::open(
        SliceSource::new(&bytes),
        Limits::default(),
        &["cadf.ext.bim.walls"],
    )
    .expect("supported extension must open");
    let tile_entry = ok_reader.chunk_entry(1).expect("tile chunk exists");
    let forbidden = (
        tile_entry.offset,
        tile_entry.offset + tile_entry.compressed_len,
    );

    // Reopen without supporting the required extension: must fail closed in O(1) without touching entity chunk.
    let counting = CountingSliceSource::new(&bytes, forbidden);
    let err = ContainerReader::open(&counting, Limits::default(), &[])
        .expect_err("unknown required extension must fail closed");
    assert!(matches!(
        err,
        Error::UnsupportedRequiredExtension { id: 7, ref name } if name == "cadf.ext.bim.walls"
    ));
    assert_eq!(counting.read_calls.load(Ordering::SeqCst), 2);
    assert_eq!(counting.forbidden_hits.load(Ordering::SeqCst), 0);
}

#[test]
fn custom_entity_envelope_foreign_transform_rebuilds_rtree_and_protects_immutable() {
    let space = SpaceId(0);
    let original_payload = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01, 0x02, 0x03, 0x04];

    // Core entities live around [0..5, 0..5] and [100..105, 100..105], away from [10..20] and [5000..5010].
    let core_entities = vec![
        make_line(1, 0, 10, [0.0, 0.0, 0.0], [5.0, 5.0, 0.0]),
        make_line(2, 0, 20, [100.0, 100.0, 0.0], [105.0, 105.0, 0.0]),
    ];

    let mut movable = CustomEntityEnvelope {
        entity_id: EntityId(100),
        extension_id: 1,
        space_id: space,
        layer_id: LayerId(5),
        draw_order: 15,
        aabb: Aabb3::new([10.0, 10.0, 0.0], [20.0, 20.0, 1.0]).expect("valid aabb"),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Affine3D,
        proxy_geometry_ref: Some(500),
        flags: 0,
        refs: vec![TypedRef {
            kind: RefKind::Layer,
            strength: RefStrength::Hard,
            target_id: 5,
        }],
        payload_bytes: original_payload.clone(),
    };

    let config = PartitionConfig {
        target_tile_entities: 1,
        oversized_diagonal_multiplier: 1000.0,
        explicit_tile_extent: Some(100.0),
        ..PartitionConfig::default()
    };

    // Before transform: R-tree finds custom entity at old AABB and NOT at new AABB.
    let old_box = Aabb3::new([10.0, 10.0, 0.0], [20.0, 20.0, 1.0]).expect("old box");
    let new_box = Aabb3::new([5000.0, 5000.0, 0.0], [5010.0, 5010.0, 1.0]).expect("new box");

    let initial_part = partition_space_with_custom_entities(
        space,
        core_entities.clone(),
        vec![movable.clone()],
        &config,
    )
    .expect("initial partition");
    let initial_rtree = initial_part.build_rtree(1000).expect("initial rtree");
    let old_hits_before = initial_rtree
        .query_bbox(&old_box, |_| true)
        .expect("query old");
    let new_hits_before = initial_rtree
        .query_bbox(&new_box, |_| true)
        .expect("query new");
    assert_eq!(old_hits_before.len(), 1);
    assert!(new_hits_before.is_empty());

    // Simulated older editor transforms the envelope by (+4990, +4990, 0).
    let tx = translate_mat4(4990.0, 4990.0, 0.0);
    movable
        .apply_foreign_transform(tx, None)
        .expect("affine transform must succeed");

    assert_eq!(movable.payload_bytes, original_payload);
    assert_ne!(movable.flags & CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, 0);
    assert_eq!(movable.flags & CUSTOM_ENTITY_FLAG_INVALIDATED, 0);
    assert_eq!(movable.aabb, new_box);
    assert_eq!(movable.envelope_transform, tx);

    // Round-trip through ExtensionStore binary codec before rebuilding R-tree.
    let store = ExtensionStore {
        extensions_used: vec![make_ext_decl(1, "cadf.ext.custom.door")],
        extensions_required: vec![],
        custom_entities: vec![movable],
        records: vec![],
    };
    let encoded = encode_extensions_chunk(&store).expect("encode extensions");
    let mut budget = WorkBudget::new(1_000_000);
    let decoded =
        decode_extensions_chunk(&encoded, &Limits::default(), &mut budget).expect("decode");
    assert_eq!(decoded, store);
    assert_eq!(decoded.custom_entities[0].payload_bytes, original_payload);

    // Re-partition and rebuild PackedRTree on re-save.
    let updated_part = partition_space_with_custom_entities(
        space,
        core_entities,
        decoded.custom_entities,
        &config,
    )
    .expect("updated partition");
    let updated_rtree = updated_part.build_rtree(1000).expect("updated rtree");

    let old_hits_after = updated_rtree
        .query_bbox(&old_box, |_| true)
        .expect("query old after");
    let new_hits_after = updated_rtree
        .query_bbox(&new_box, |_| true)
        .expect("query new after");
    assert!(
        old_hits_after.is_empty(),
        "transformed custom entity must no longer appear at old AABB"
    );
    assert_eq!(
        new_hits_after.len(),
        1,
        "transformed custom entity must be found at new AABB"
    );

    // Immutable envelope rejects foreign transform cleanly without mutating state.
    let mut immutable = CustomEntityEnvelope {
        entity_id: EntityId(101),
        extension_id: 1,
        space_id: space,
        layer_id: LayerId(5),
        draw_order: 16,
        aabb: old_box,
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Immutable,
        proxy_geometry_ref: None,
        flags: 0,
        refs: vec![],
        payload_bytes: original_payload.clone(),
    };
    let immutable_before = immutable.clone();
    assert!(immutable.apply_foreign_transform(tx, None).is_err());
    assert_eq!(immutable, immutable_before);

    // InvalidateOnTransform sets both FOREIGN_TRANSFORMED and INVALIDATED while preserving payload.
    let mut inv = CustomEntityEnvelope {
        transform_policy: TransformPolicy::InvalidateOnTransform,
        ..immutable_before
    };
    inv.apply_foreign_transform(tx, None)
        .expect("invalidate-on-transform succeeds");
    assert_eq!(inv.payload_bytes, original_payload);
    assert_ne!(inv.flags & CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, 0);
    assert_ne!(inv.flags & CUSTOM_ENTITY_FLAG_INVALIDATED, 0);
    assert_eq!(inv.aabb, new_box);

    // Non-finite transform matrix is rejected.
    let mut bad_mat = IDENTITY_TRANSFORM;
    bad_mat[3] = f64::NAN;
    assert!(inv.apply_foreign_transform(bad_mat, None).is_err());
}

#[test]
fn orphan_gc_enforces_cascade_orphan_and_reject_delete_policies() {
    let e1 = make_line(1, 0, 1, [0.0, 0.0, 0.0], [10.0, 0.0, 0.0]);
    let e2 = make_line(2, 0, 2, [0.0, 10.0, 0.0], [10.0, 10.0, 0.0]);
    let e3 = make_line(3, 0, 3, [0.0, 20.0, 0.0], [10.0, 20.0, 0.0]);

    let mut store = ExtensionStore {
        extensions_used: vec![make_ext_decl(1, "cadf.ext.annotations")],
        extensions_required: vec![],
        custom_entities: vec![],
        records: vec![
            ExtensionRecord {
                record_id: 1,
                extension_id: 1,
                binding: BindingKind::EntityAttached {
                    target_id: e1.common.entity_id,
                    on_delete: OnDeletePolicy::CascadeDelete,
                    target_fingerprint: canonical_geometry_fingerprint(&e1),
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![
                    TypedRef {
                        kind: RefKind::BlobHash,
                        strength: RefStrength::Hard,
                        target_id: 9001, // exclusively referenced by record 1
                    },
                    TypedRef {
                        kind: RefKind::BlobHash,
                        strength: RefStrength::Hard,
                        target_id: 9002, // shared with record 2
                    },
                ],
                payload_bytes: b"cascade-payload".to_vec(),
            },
            ExtensionRecord {
                record_id: 2,
                extension_id: 1,
                binding: BindingKind::EntityAttached {
                    target_id: e2.common.entity_id,
                    on_delete: OnDeletePolicy::OrphanPreserve,
                    target_fingerprint: canonical_geometry_fingerprint(&e2),
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![TypedRef {
                    kind: RefKind::BlobHash,
                    strength: RefStrength::Hard,
                    target_id: 9002,
                }],
                payload_bytes: b"orphan-payload".to_vec(),
            },
            ExtensionRecord {
                record_id: 3,
                extension_id: 1,
                binding: BindingKind::EntityAttached {
                    target_id: e3.common.entity_id,
                    on_delete: OnDeletePolicy::RejectDelete,
                    target_fingerprint: canonical_geometry_fingerprint(&e3),
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![],
                payload_bytes: b"reject-payload".to_vec(),
            },
        ],
    };

    // Deleting e3 must fail atomically without mutating store.
    let snapshot_before = store.clone();
    let err = reconcile_extensions_on_save(
        &[e1.clone(), e2.clone()],
        &mut store,
        ReconcileOptions::default(),
    )
    .expect_err("RejectDelete must block deletion");
    assert!(matches!(err, Error::InvalidData(_)));
    assert_eq!(store, snapshot_before);

    // Keeping e3 while deleting e1 and e2 drops record 1 + flags blob 9001 unreferenced,
    // preserves record 2 (and blob 9002), and keeps record 3.
    let report = reconcile_extensions_on_save(&[e3], &mut store, ReconcileOptions::default())
        .expect("reconcile should succeed");
    assert_eq!(report.dropped_records, vec![1]);
    assert!(report.stale_flagged_records.is_empty());
    assert_eq!(report.dropped_unreferenced_blob_ids, vec![9001]);
    assert_eq!(store.records.len(), 2);
    assert_eq!(store.records[0].record_id, 2);
    assert_eq!(store.records[1].record_id, 3);
}

#[test]
fn stale_binding_detection_and_target_modify_policies() {
    let l1 = make_line(10, 0, 1, [0.0, 0.0, 0.0], [10.0, 0.0, 0.0]);
    let l2 = make_line(20, 0, 2, [0.0, 5.0, 0.0], [10.0, 5.0, 0.0]);
    let l3 = make_line(30, 0, 3, [0.0, 10.0, 0.0], [10.0, 10.0, 0.0]);

    let fp1 = canonical_geometry_fingerprint(&l1);
    let fp2 = canonical_geometry_fingerprint(&l2);
    let fp3 = canonical_geometry_fingerprint(&l3);

    let initial_store = ExtensionStore {
        extensions_used: vec![make_ext_decl(2, "cadf.ext.constraints")],
        extensions_required: vec![],
        custom_entities: vec![],
        records: vec![
            ExtensionRecord {
                record_id: 100,
                extension_id: 2,
                binding: BindingKind::EntityAttached {
                    target_id: l1.common.entity_id,
                    on_delete: OnDeletePolicy::CascadeDelete,
                    target_fingerprint: fp1,
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![],
                payload_bytes: b"parametric-v1".to_vec(),
            },
            ExtensionRecord {
                record_id: 200,
                extension_id: 2,
                binding: BindingKind::EntityAttached {
                    target_id: l2.common.entity_id,
                    on_delete: OnDeletePolicy::CascadeDelete,
                    target_fingerprint: fp2,
                    on_target_modify: OnTargetModifyPolicy::DropExtension,
                },
                flags: 0,
                refs: vec![TypedRef {
                    kind: RefKind::BlobHash,
                    strength: RefStrength::Hard,
                    target_id: 777,
                }],
                payload_bytes: b"drop-on-edit".to_vec(),
            },
            ExtensionRecord {
                record_id: 300,
                extension_id: 2,
                binding: BindingKind::EntityAttached {
                    target_id: l3.common.entity_id,
                    on_delete: OnDeletePolicy::CascadeDelete,
                    target_fingerprint: fp3,
                    on_target_modify: OnTargetModifyPolicy::LockTargetGeometry,
                },
                flags: 0,
                refs: vec![],
                payload_bytes: b"locked-geom".to_vec(),
            },
        ],
    };

    // Non-geometric metadata edit (layer_id, draw_order) does NOT trigger stale binding.
    let mut meta_only = l1.clone();
    meta_only.common.draw_order = 999;
    meta_only.common.layer_id = LayerId(42);
    assert_eq!(canonical_geometry_fingerprint(&meta_only), fp1);

    // Modifying locked target l3 fails without override.
    let l3_mod = make_line(30, 0, 3, [0.0, 10.0, 0.0], [25.0, 10.0, 0.0]);
    let mut locked_store = initial_store.clone();
    assert!(reconcile_extensions_on_save(
        &[l1.clone(), l2.clone(), l3_mod.clone()],
        &mut locked_store,
        ReconcileOptions::default(),
    )
    .is_err());
    assert_eq!(locked_store, initial_store);

    // Explicit override allows modifying locked target and flags it stale.
    let override_report = reconcile_extensions_on_save(
        &[l1.clone(), l2.clone(), l3_mod],
        &mut locked_store,
        ReconcileOptions {
            override_locked_targets: true,
        },
    )
    .expect("override should succeed");
    assert_eq!(override_report.stale_flagged_records, vec![300]);

    // Modify l1 (PreserveAndFlagStale) and l2 (DropExtension), keep l3 unchanged.
    let l1_mod = make_line(10, 0, 1, [0.0, 0.0, 0.0], [50.0, 0.0, 0.0]);
    let l2_mod = make_line(20, 0, 2, [0.0, 5.0, 0.0], [50.0, 5.0, 0.0]);
    let mut store = initial_store;
    let report = reconcile_extensions_on_save(
        &[l1_mod.clone(), l2_mod.clone(), l3.clone()],
        &mut store,
        ReconcileOptions::default(),
    )
    .expect("reconcile should succeed");

    assert_eq!(report.stale_flagged_records, vec![100]);
    assert_eq!(report.dropped_records, vec![200]);
    assert_eq!(report.dropped_unreferenced_blob_ids, vec![777]);

    // Record 100 preserves payload_bytes AND original target_fingerprint, with STALE_BINDING set.
    let rec100 = store
        .records
        .iter()
        .find(|r| r.record_id == 100)
        .expect("record 100 survives");
    assert_eq!(rec100.payload_bytes, b"parametric-v1");
    assert_ne!(rec100.flags & EXTENSION_FLAG_STALE_BINDING, 0);
    if let BindingKind::EntityAttached {
        target_fingerprint, ..
    } = rec100.binding
    {
        assert_eq!(target_fingerprint, fp1);
        assert_ne!(target_fingerprint, canonical_geometry_fingerprint(&l1_mod));
    } else {
        panic!("expected EntityAttached binding");
    }

    // Round-trip binary codec (simulating reopen) and verify stale binding detection.
    let encoded = encode_extensions_chunk(&store).expect("encode");
    let mut budget = WorkBudget::new(1_000_000);
    let reopened =
        decode_extensions_chunk(&encoded, &Limits::default(), &mut budget).expect("decode");
    let stale_ids = detect_stale_bindings(&[l1_mod, l2_mod, l3], &reopened);
    assert_eq!(stale_ids, vec![100]);
}

#[test]
fn purge_protection_retains_hard_refs_across_cycles_and_5000_node_chain() {
    let mut tables = CoreTables {
        layers: vec![
            Layer {
                id: LayerId(0),
                name: StringId(0),
                color: Color::ByLayer,
                linetype_id: LinetypeId(0),
                lineweight: 0,
                flags: LayerFlags::PLOTTABLE,
            },
            Layer {
                id: LayerId(10),
                name: StringId(1),
                color: Color::Index(1),
                linetype_id: LinetypeId(10),
                lineweight: 25,
                flags: LayerFlags::PLOTTABLE,
            },
            Layer {
                id: LayerId(99), // soft-referenced only: MUST be purged
                name: StringId(2),
                color: Color::Index(2),
                linetype_id: LinetypeId(100),
                lineweight: 0,
                flags: LayerFlags::NONE,
            },
            Layer {
                id: LayerId(100), // unreferenced: MUST be purged
                name: StringId(3),
                color: Color::Index(3),
                linetype_id: LinetypeId(100),
                lineweight: 0,
                flags: LayerFlags::NONE,
            },
        ],
        linetypes: vec![
            Linetype {
                id: LinetypeId(0),
                name: StringId(10),
                description: StringId(11),
                dashes: vec![],
            },
            Linetype {
                id: LinetypeId(10),
                name: StringId(12),
                description: StringId(13),
                dashes: vec![5.0, -2.5],
            },
            Linetype {
                id: LinetypeId(100), // unreferenced: MUST be purged
                name: StringId(14),
                description: StringId(15),
                dashes: vec![1.0, -1.0],
            },
        ],
        text_styles: vec![TextStyle {
            id: TextStyleId(100), // unreferenced: MUST be purged
            name: StringId(20),
            font: StringId(21),
            fixed_height: 0.0,
            width_factor: 1.0,
            oblique_angle: 0.0,
        }],
        blocks: vec![
            BlockDefinition {
                id: BlockId(20), // hard-referenced by unknown extension: MUST be retained
                name: StringId(30),
                base_point: [0.0, 0.0, 0.0],
                local_aabb: Aabb3::new([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]).expect("aabb"),
                space_id: SpaceId(20),
            },
            BlockDefinition {
                id: BlockId(100), // unreferenced: MUST be purged
                name: StringId(31),
                base_point: [0.0, 0.0, 0.0],
                local_aabb: Aabb3::new([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]).expect("aabb"),
                space_id: SpaceId(100),
            },
        ],
        layouts: vec![],
    };

    let core_entities = vec![make_line(1, 0, 1, [0.0, 0.0, 0.0], [10.0, 0.0, 0.0])];

    // Build a 5,000-node deep hard-owner chain plus a cycle:
    // Record 1 -> Hard Entity(10_000) -> ... -> Entity(14_999) -> Hard Layer(10) + cycle back to Entity(10_000).
    // All chain envelopes live in Block(20)'s space so they are ONLY reached via the Hard ref traversal!
    let chain_len: u64 = 5_000;
    let base_eid: u64 = 10_000;
    let unit_aabb = Aabb3::new([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]).expect("aabb");
    let mut custom_entities = Vec::with_capacity(chain_len as usize);
    for i in 0..chain_len {
        let eid = base_eid + i;
        let mut refs = Vec::new();
        if i + 1 < chain_len {
            refs.push(TypedRef {
                kind: RefKind::Entity,
                strength: RefStrength::Hard,
                target_id: eid + 1,
            });
        } else {
            // Tail of 5,000-node chain closes a cycle back to head AND hard-references Layer(10).
            refs.push(TypedRef {
                kind: RefKind::Entity,
                strength: RefStrength::Hard,
                target_id: base_eid,
            });
            refs.push(TypedRef {
                kind: RefKind::Layer,
                strength: RefStrength::Hard,
                target_id: 10,
            });
        }
        // Also create a local 2-node cycle on the first pair.
        if i == 1 {
            refs.push(TypedRef {
                kind: RefKind::Entity,
                strength: RefStrength::Hard,
                target_id: base_eid,
            });
        }

        custom_entities.push(CustomEntityEnvelope {
            entity_id: EntityId(eid),
            extension_id: 1,
            space_id: SpaceId(20),
            layer_id: LayerId(0),
            draw_order: 0,
            aabb: unit_aabb,
            envelope_transform: IDENTITY_TRANSFORM,
            transform_policy: TransformPolicy::Immutable,
            proxy_geometry_ref: None,
            flags: 0,
            refs,
            payload_bytes: vec![],
        });
    }

    let store = ExtensionStore {
        extensions_used: vec![make_ext_decl(1, "cadf.ext.unknown.graph")],
        extensions_required: vec![],
        custom_entities,
        records: vec![ExtensionRecord {
            record_id: 1,
            extension_id: 1,
            binding: BindingKind::DocumentScoped,
            flags: 0,
            refs: vec![
                TypedRef {
                    kind: RefKind::BlockDef,
                    strength: RefStrength::Hard,
                    target_id: 20,
                },
                TypedRef {
                    kind: RefKind::Entity,
                    strength: RefStrength::Hard,
                    target_id: base_eid,
                },
                TypedRef {
                    kind: RefKind::Layer,
                    strength: RefStrength::Soft,
                    target_id: 99, // Soft ref MUST NOT protect Layer(99) from PURGE
                },
                TypedRef {
                    kind: RefKind::BlobHash,
                    strength: RefStrength::Hard,
                    target_id: 4242,
                },
            ],
            payload_bytes: b"opaque-graph-root".to_vec(),
        }],
    };

    let report = purge_unreferenced_tables(&mut tables, &core_entities, &store);

    // Retained tables: Layer(0), Layer(10), Linetype(0), Linetype(10), Block(20).
    let remaining_layers: Vec<LayerId> = tables.layers.iter().map(|l| l.id).collect();
    let remaining_blocks: Vec<BlockId> = tables.blocks.iter().map(|b| b.id).collect();
    let remaining_linetypes: Vec<LinetypeId> = tables.linetypes.iter().map(|lt| lt.id).collect();
    assert_eq!(remaining_layers, vec![LayerId(0), LayerId(10)]);
    assert_eq!(remaining_blocks, vec![BlockId(20)]);
    assert_eq!(remaining_linetypes, vec![LinetypeId(0), LinetypeId(10)]);
    assert!(tables.text_styles.is_empty());

    assert_eq!(report.purged_layers, vec![LayerId(99), LayerId(100)]);
    assert_eq!(report.purged_blocks, vec![BlockId(100)]);
    assert_eq!(report.purged_linetypes, vec![LinetypeId(100)]);
    assert_eq!(report.purged_text_styles, vec![TextStyleId(100)]);
    assert!(report.reachable.blobs.contains(&4242));

    // O(E) referential integrity passes cleanly after PURGE when blob 4242 is live.
    let mut live_blobs = BTreeSet::new();
    live_blobs.insert(4242);
    let issues = verify_referential_integrity(&tables, &core_entities, &store, &live_blobs);
    assert!(issues.is_empty(), "expected zero issues, got {issues:?}");

    // Removing blob 4242 is caught immediately by verify_referential_integrity.
    live_blobs.clear();
    let missing_blob_issues =
        verify_referential_integrity(&tables, &core_entities, &store, &live_blobs);
    assert_eq!(
        missing_blob_issues,
        vec![IntegrityIssue::ExtensionRecordDanglingHardRef {
            record_id: 1,
            typed_ref: TypedRef {
                kind: RefKind::BlobHash,
                strength: RefStrength::Hard,
                target_id: 4242,
            },
        }]
    );
}

#[test]
fn extensions_chunk_roundtrip_determinism_and_validation() {
    let e1 = make_line(11, 0, 1, [0.0, 0.0, 0.0], [1.0, 0.0, 0.0]);
    let e2 = make_line(22, 0, 2, [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]);

    let store_a = ExtensionStore {
        extensions_used: vec![
            make_ext_decl(5, "cadf.ext.b"),
            make_ext_decl(2, "cadf.ext.a"),
        ],
        extensions_required: vec![5, 2],
        custom_entities: vec![],
        records: vec![
            ExtensionRecord {
                record_id: 20,
                extension_id: 5,
                binding: BindingKind::MultiEntityAttached {
                    target_ids: vec![e1.common.entity_id, e2.common.entity_id],
                    on_any_delete: OnDeletePolicy::CascadeDelete,
                    target_fingerprints: vec![
                        canonical_geometry_fingerprint(&e1),
                        canonical_geometry_fingerprint(&e2),
                    ],
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![TypedRef {
                    kind: RefKind::Unknown(200),
                    strength: RefStrength::Soft,
                    target_id: 999,
                }],
                payload_bytes: vec![1, 2, 3],
            },
            ExtensionRecord {
                record_id: 10,
                extension_id: 2,
                binding: BindingKind::DocumentScoped,
                flags: 0,
                refs: vec![],
                payload_bytes: vec![4, 5],
            },
        ],
    };

    // Reversed insertion order must produce byte-identical canonical encoding.
    let mut store_b = store_a.clone();
    store_b.extensions_used.reverse();
    store_b.extensions_required.reverse();
    store_b.records.reverse();

    let bytes_a = encode_extensions_chunk(&store_a).expect("encode A");
    let bytes_b = encode_extensions_chunk(&store_b).expect("encode B");
    assert_eq!(bytes_a, bytes_b);

    let mut budget = WorkBudget::new(1_000_000);
    let decoded =
        decode_extensions_chunk(&bytes_a, &Limits::default(), &mut budget).expect("decode");
    assert_eq!(decoded.extensions_used[0].id, 2);
    assert_eq!(decoded.extensions_used[1].id, 5);
    assert_eq!(decoded.extensions_required, vec![2, 5]);
    assert_eq!(decoded.records[0].record_id, 10);
    assert_eq!(decoded.records[1].record_id, 20);

    // extensions_required referencing undeclared extension must fail validation.
    let invalid_store = ExtensionStore {
        extensions_used: vec![make_ext_decl(1, "cadf.ext.only")],
        extensions_required: vec![99],
        custom_entities: vec![],
        records: vec![],
    };
    assert!(encode_extensions_chunk(&invalid_store).is_err());
}
