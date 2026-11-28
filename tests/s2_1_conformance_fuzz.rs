//! Slice 2.1 Conformance, Deterministic Mutation Fuzz, Mixed-Version Cross-Editor Round-Trip,
//! Verbatim Reuse, and Zero-Dep CLI Integration Tests.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

use cadf::{
    canonical_geometry_fingerprint, detect_stale_bindings, diff_containers, doctor_container,
    encode_dual_superblock, inspect_container, local_tile_chunk_id, select_active_superblock,
    spatial_index_chunk_id, verify_container, xxh3_64, Aabb3, ActiveSlot, BindingKind,
    BlockDefinition, BlockId, ChunkSource, Color, CommonProps, ContainerReader, CoreTables,
    CustomEntityEnvelope, Document, Entity, EntityGeometry, EntityId, ExtensionDecl,
    ExtensionRecord, ExtensionStore, HatchLoop, IdGenerator, IssueSeverity, Layer, LayerFlags,
    LayerId, Layout, LayoutKind, Limits, Linetype, LinetypeId, Metadata, OnDeletePolicy,
    OnTargetModifyPolicy, PackedRTree, PartitionConfig, ReconcileOptions, RefKind, RefStrength,
    SliceSource, SlotHealth, SnapshotWriteOptions, SpaceId, StringPool, SuperblockSlot, TextStyle,
    TextStyleId, Toc, TransformPolicy, TypedRef, Units, WorkBudget,
    CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, EXTENSION_FLAG_STALE_BINDING, IDENTITY_TRANSFORM,
    SUPERBLOCK_TOTAL_LEN,
};

#[cfg(feature = "lz4")]
const DEFAULT_TEST_CODEC: cadf::CodecId = cadf::CodecId::ByteStreamSplitLz4;
#[cfg(not(feature = "lz4"))]
const DEFAULT_TEST_CODEC: cadf::CodecId = cadf::CodecId::Raw;

/// Deterministic zero-dependency xorshift64 PRNG.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % (n as u64)) as usize
        }
    }
}

thread_local! {
    static PANICS: Cell<u64> = const { Cell::new(0) };
}

fn install_panic_counter() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            PANICS.with(|p| p.set(p.get() + 1));
            prev(info);
        }));
    });
}

fn build_rich_fixture_document() -> (
    Document,
    EntityId, // linked_line_id (PreserveAndFlagStale)
    EntityId, // cascade_target_id (CascadeDelete)
    EntityId, // custom_wall_id (CustomEntityEnvelope)
    u64,      // cascade_blob_id
    LayerId,  // hard_ref_layer_id
    BlockId,  // hard_ref_block_id
    LayerId,  // unreferenced_layer_id
    BlockId,  // unreferenced_block_id
) {
    let mut strings = StringPool::new();
    let s_author_k = strings.intern("author").expect("intern");
    let s_author_v = strings.intern("EditorA").expect("intern");
    let s_layer0 = strings.intern("0").expect("intern");
    let s_layer_hard = strings.intern("BIM_WALL_HARD").expect("intern");
    let s_layer_unused = strings.intern("UNUSED_LAYER").expect("intern");
    let s_lt_cont = strings.intern("CONTINUOUS").expect("intern");
    let s_lt_desc = strings.intern("Solid line").expect("intern");
    let s_ts_std = strings.intern("STANDARD").expect("intern");
    let s_ts_font = strings.intern("simplex.shx").expect("intern");
    let s_blk_core = strings.intern("DOOR_CORE").expect("intern");
    let s_blk_hard = strings.intern("BIM_SYMBOL_HARD").expect("intern");
    let s_blk_unused = strings.intern("UNUSED_BLOCK").expect("intern");
    let s_model = strings.intern("Model").expect("intern");
    let s_paper = strings.intern("Sheet1").expect("intern");
    let s_hatch_pat = strings.intern("ANSI31").expect("intern");
    let s_text_body = strings.intern("WALL-01").expect("intern");
    let s_mtext_body = strings.intern("Notes:\\PLine 2").expect("intern");

    let mut metadata = Metadata {
        units: Units::Millimeters,
        linear_precision: 4,
        angular_precision: 2,
        default_ltscale: 1.0,
        default_text_height: 2.5,
        properties: BTreeMap::new(),
    };
    metadata.properties.insert(s_author_k, s_author_v);

    let layer0 = LayerId(0);
    let hard_ref_layer_id = LayerId(10);
    let unreferenced_layer_id = LayerId(99);
    let lt_cont = LinetypeId(0);
    let ts_std = TextStyleId(0);
    let blk_core = BlockId(1);
    let hard_ref_block_id = BlockId(2);
    let unreferenced_block_id = BlockId(99);
    let model_space = SpaceId(0);
    let paper_space = SpaceId(1);

    let tables = CoreTables {
        layers: vec![
            Layer {
                id: layer0,
                name: s_layer0,
                color: Color::Index(7),
                linetype_id: lt_cont,
                lineweight: 25,
                flags: LayerFlags::PLOTTABLE,
            },
            Layer {
                id: hard_ref_layer_id,
                name: s_layer_hard,
                color: Color::TrueColor {
                    r: 180,
                    g: 90,
                    b: 40,
                },
                linetype_id: lt_cont,
                lineweight: 35,
                flags: LayerFlags::PLOTTABLE,
            },
            Layer {
                id: unreferenced_layer_id,
                name: s_layer_unused,
                color: Color::Index(8),
                linetype_id: lt_cont,
                lineweight: 18,
                flags: LayerFlags::NONE,
            },
        ],
        linetypes: vec![Linetype {
            id: lt_cont,
            name: s_lt_cont,
            description: s_lt_desc,
            dashes: vec![],
        }],
        text_styles: vec![TextStyle {
            id: ts_std,
            name: s_ts_std,
            font: s_ts_font,
            fixed_height: 0.0,
            width_factor: 1.0,
            oblique_angle: 0.0,
        }],
        blocks: vec![
            BlockDefinition {
                id: blk_core,
                name: s_blk_core,
                base_point: [0.0, 0.0, 0.0],
                local_aabb: Aabb3::new([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]).expect("aabb"),
                space_id: SpaceId(100),
            },
            BlockDefinition {
                id: hard_ref_block_id,
                name: s_blk_hard,
                base_point: [0.0, 0.0, 0.0],
                local_aabb: Aabb3::new([0.0, 0.0, 0.0], [2.0, 2.0, 0.0]).expect("aabb"),
                space_id: SpaceId(101),
            },
            BlockDefinition {
                id: unreferenced_block_id,
                name: s_blk_unused,
                base_point: [0.0, 0.0, 0.0],
                local_aabb: Aabb3::new([0.0, 0.0, 0.0], [1.0, 1.0, 0.0]).expect("aabb"),
                space_id: SpaceId(102),
            },
        ],
        layouts: vec![
            Layout {
                space_id: model_space,
                name: s_model,
                kind: LayoutKind::ModelSpace,
                extents: Aabb3::new([-100.0, -100.0, 0.0], [1000.0, 1000.0, 10.0]).expect("aabb"),
                active: true,
            },
            Layout {
                space_id: paper_space,
                name: s_paper,
                kind: LayoutKind::PaperSpace,
                extents: Aabb3::new([0.0, 0.0, 0.0], [297.0, 210.0, 0.0]).expect("aabb"),
                active: false,
            },
        ],
    };

    let mut id_gen = IdGenerator::new(0xCADE_2026);
    let mut model_entities = Vec::new();

    // All 12 core v0.1 entity kinds in ModelSpace:
    // 1. LwPolyline
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 10, layer0),
        geometry: EntityGeometry::LwPolyline {
            vertices: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 5.0]],
            bulges: vec![(0, 0.25)],
            widths: vec![(0, 0.1, 0.1)],
            closed: true,
            elevation: 0.0,
            extrusion: None,
        },
    });
    // 2. Hatch
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 20, layer0),
        geometry: EntityGeometry::Hatch {
            loops: vec![HatchLoop {
                vertices: vec![[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]],
                bulges: vec![],
            }],
            pattern_name: s_hatch_pat,
            solid: false,
            angle: core::f64::consts::FRAC_PI_4,
            scale: 1.0,
            elevation: 0.0,
            extrusion: None,
        },
    });
    // 3. Point (cascade delete target)
    let cascade_target_id = id_gen.next_id();
    model_entities.push(Entity {
        common: CommonProps::new(cascade_target_id, 30, layer0),
        geometry: EntityGeometry::Point([15.0, 20.0, 0.0]),
    });
    // 4. Line (PreserveAndFlagStale target)
    let linked_line_id = id_gen.next_id();
    let linked_line = Entity {
        common: CommonProps::new(linked_line_id, 40, layer0),
        geometry: EntityGeometry::Line {
            start: [0.0, 0.0, 0.0],
            end: [25.0, 0.0, 0.0],
        },
    };
    let linked_line_fp = canonical_geometry_fingerprint(&linked_line);
    model_entities.push(linked_line);
    // 5. Circle
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 50, layer0),
        geometry: EntityGeometry::Circle {
            center: [30.0, 10.0, 0.0],
            radius: 3.5,
            extrusion: None,
        },
    });
    // 6. Arc
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 60, layer0),
        geometry: EntityGeometry::Arc {
            center: [40.0, 10.0, 0.0],
            radius: 4.0,
            start_angle: 0.0,
            end_angle: core::f64::consts::FRAC_PI_2,
            extrusion: None,
        },
    });
    // 7. Ellipse
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 70, layer0),
        geometry: EntityGeometry::Ellipse {
            center: [50.0, 10.0, 0.0],
            major_axis: [5.0, 0.0, 0.0],
            minor_ratio: 0.5,
            start_param: 0.0,
            end_param: core::f64::consts::TAU,
            extrusion: None,
        },
    });
    // 8. Polyline3d
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 80, layer0),
        geometry: EntityGeometry::Polyline3d {
            vertices: vec![[60.0, 0.0, 0.0], [65.0, 5.0, 2.0], [70.0, 0.0, 4.0]],
            closed: false,
        },
    });
    // 9. Spline
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 90, layer0),
        geometry: EntityGeometry::Spline {
            degree: 2,
            knots: vec![0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            control_points: vec![[75.0, 0.0, 0.0], [80.0, 10.0, 0.0], [85.0, 0.0, 0.0]],
            weights: vec![1.0, 1.0, 1.0],
            closed: false,
        },
    });
    // 10. Text
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 100, layer0),
        geometry: EntityGeometry::Text {
            position: [90.0, 0.0, 0.0],
            align_point: None,
            height: 2.5,
            rotation: 0.0,
            text: s_text_body,
            style_id: ts_std,
            h_align: 0,
            v_align: 0,
            extrusion: None,
        },
    });
    // 11. MText
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 110, layer0),
        geometry: EntityGeometry::MText {
            position: [100.0, 0.0, 0.0],
            width: 20.0,
            height: 2.5,
            rotation: 0.0,
            text: s_mtext_body,
            style_id: ts_std,
            attachment: 1,
            extrusion: None,
        },
    });
    // 12. BlockInsert
    model_entities.push(Entity {
        common: CommonProps::new(id_gen.next_id(), 120, layer0),
        geometry: EntityGeometry::BlockInsert {
            block_id: blk_core,
            position: [110.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            rotation: 0.0,
            rows: 1,
            cols: 1,
            row_spacing: 0.0,
            col_spacing: 0.0,
            extrusion: None,
        },
    });

    // PaperSpace entity so we exercise multi-space containers
    let paper_entities = vec![Entity {
        common: CommonProps::new(id_gen.next_id(), 10, layer0),
        geometry: EntityGeometry::Line {
            start: [10.0, 10.0, 0.0],
            end: [287.0, 10.0, 0.0],
        },
    }];

    let mut spaces = BTreeMap::new();
    spaces.insert(model_space, model_entities);
    spaces.insert(paper_space, paper_entities);

    // Extension: techton.bim.wall (optional, not required so older Editor B can open & edit)
    let custom_wall_id = id_gen.next_id();
    let cascade_blob_id = 0xB10B_0001_u64;
    let cascade_target_fp = canonical_geometry_fingerprint(
        spaces[&model_space]
            .iter()
            .find(|e| e.common.entity_id == cascade_target_id)
            .expect("cascade target"),
    );

    let extensions = ExtensionStore {
        extensions_used: vec![ExtensionDecl {
            id: 1,
            name: "techton.bim.wall".to_string(),
            version_major: 1,
            version_minor: 0,
        }],
        extensions_required: vec![],
        custom_entities: vec![CustomEntityEnvelope {
            entity_id: custom_wall_id,
            extension_id: 1,
            space_id: model_space,
            layer_id: layer0,
            draw_order: 45,
            aabb: Aabb3::new([-500.0, -500.0, 0.0], [-490.0, -498.0, 3.0]).expect("wall aabb"),
            envelope_transform: IDENTITY_TRANSFORM,
            transform_policy: TransformPolicy::Rigid2D,
            proxy_geometry_ref: None,
            flags: 0,
            refs: vec![
                TypedRef {
                    kind: RefKind::Layer,
                    strength: RefStrength::Hard,
                    target_id: u64::from(hard_ref_layer_id.0),
                },
                TypedRef {
                    kind: RefKind::BlockDef,
                    strength: RefStrength::Hard,
                    target_id: u64::from(hard_ref_block_id.0),
                },
            ],
            payload_bytes: b"BIM_WALL_OPAQUE_V1_PAYLOAD".to_vec(),
        }],
        records: vec![
            ExtensionRecord {
                record_id: 1001,
                extension_id: 1,
                binding: BindingKind::EntityAttached {
                    target_id: linked_line_id,
                    on_delete: OnDeletePolicy::OrphanPreserve,
                    target_fingerprint: linked_line_fp,
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![],
                payload_bytes: b"BIM_WALL_AXIS_BINDING".to_vec(),
            },
            ExtensionRecord {
                record_id: 1002,
                extension_id: 1,
                binding: BindingKind::EntityAttached {
                    target_id: cascade_target_id,
                    on_delete: OnDeletePolicy::CascadeDelete,
                    target_fingerprint: cascade_target_fp,
                    on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
                },
                flags: 0,
                refs: vec![TypedRef {
                    kind: RefKind::BlobHash,
                    strength: RefStrength::Hard,
                    target_id: cascade_blob_id,
                }],
                payload_bytes: b"BIM_TEMP_ANALYSIS".to_vec(),
            },
        ],
    };

    let mut blobs = BTreeMap::new();
    blobs.insert(cascade_blob_id, vec![0xAB; 128]);

    let mut disposable_caches = BTreeMap::new();
    disposable_caches.insert(1, b"THUMBNAIL_PNG_BYTES_V1".to_vec());

    let doc = Document {
        strings,
        metadata,
        tables,
        spaces,
        extensions,
        blobs,
        disposable_caches,
        source_provenance: BTreeMap::new(),
    };

    (
        doc,
        linked_line_id,
        cascade_target_id,
        custom_wall_id,
        cascade_blob_id,
        hard_ref_layer_id,
        hard_ref_block_id,
        unreferenced_layer_id,
        unreferenced_block_id,
    )
}

/// Recomputes TOC checksum and Slot A superblock checksum after mutating a chunk payload in-place
/// so the mutation bypasses outer integrity checks and exercises the inner binary decoders.
fn build_inner_checksummed_mutations(good: &[u8], seed: u64) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rng = Rng::new(seed);
    let Ok(header_arr): Result<&[u8; SUPERBLOCK_TOTAL_LEN], _> =
        good[..SUPERBLOCK_TOTAL_LEN].try_into()
    else {
        return out;
    };
    let Ok(sb) = select_active_superblock(header_arr) else {
        return out;
    };
    let toc_start = sb.toc_offset as usize;
    let toc_end = toc_start + sb.toc_len as usize;
    let mut budget = WorkBudget::new(Limits::default().max_work_units);
    let Ok(toc) = Toc::decode(
        &good[toc_start..toc_end],
        good.len() as u64,
        sb.toc_offset,
        &Limits::default(),
        &mut budget,
    ) else {
        return out;
    };

    // 1. Mutate bytes inside EVERY chunk payload, recompute chunk checksum + TOC + Slot A.
    for (chunk_idx, entry) in toc.chunks.iter().enumerate() {
        let start = entry.offset as usize;
        let len = entry.compressed_len as usize;
        if len == 0 || start + len > good.len() {
            continue;
        }
        // Apply 8 distinct deterministic mutations per chunk.
        for m in 0..8 {
            let mut mutated = good.to_vec();
            let rel = if m < 4 && m < len {
                m // hit magic/version/header bytes
            } else {
                rng.below(len)
            };
            mutated[start + rel] = match m % 3 {
                0 => mutated[start + rel] ^ ((rng.next() >> 32) as u8 | 1),
                1 => 0x00,
                _ => 0xFF,
            };

            let new_chunk_checksum = xxh3_64(&mutated[start..start + len]);
            let mut new_toc = toc.clone();
            new_toc.chunks[chunk_idx].checksum = new_chunk_checksum;
            if let Ok(new_toc_bytes) = new_toc.encode() {
                if new_toc_bytes.len() == (toc_end - toc_start) {
                    mutated[toc_start..toc_end].copy_from_slice(&new_toc_bytes);
                    let new_toc_checksum = xxh3_64(&new_toc_bytes);
                    let new_sb = SuperblockSlot::new(
                        sb.generation,
                        sb.toc_offset,
                        sb.toc_len,
                        new_toc_checksum,
                        sb.flags,
                        sb.prev_toc_offset,
                    );
                    let header = encode_dual_superblock(Some(&new_sb), None);
                    mutated[..SUPERBLOCK_TOTAL_LEN].copy_from_slice(&header);
                    out.push(mutated);
                }
            }
        }
    }

    // 2. Mutate bytes directly inside the TOC and recompute TOC checksum + Slot A.
    let toc_len = toc_end - toc_start;
    for m in 0..32 {
        let mut mutated = good.to_vec();
        let rel = rng.below(toc_len);
        mutated[toc_start + rel] = match m % 3 {
            0 => mutated[toc_start + rel] ^ ((rng.next() >> 32) as u8 | 1),
            1 => 0x00,
            _ => 0xFF,
        };
        let new_toc_checksum = xxh3_64(&mutated[toc_start..toc_end]);
        let new_sb = SuperblockSlot::new(
            sb.generation,
            sb.toc_offset,
            sb.toc_len,
            new_toc_checksum,
            sb.flags,
            sb.prev_toc_offset,
        );
        let header = encode_dual_superblock(Some(&new_sb), None);
        mutated[..SUPERBLOCK_TOTAL_LEN].copy_from_slice(&header);
        out.push(mutated);
    }

    out
}

fn build_outer_mutations(good: &[u8], seed: u64) -> Vec<Vec<u8>> {
    const MAX_TRUNCATIONS: usize = 256;
    let mut out = Vec::new();
    let n = good.len();
    let mut rng = Rng::new(seed);

    if n <= MAX_TRUNCATIONS {
        out.extend((0..n).map(|k| good[..k].to_vec()));
    } else {
        let mut cuts: Vec<usize> = (0..64).chain(n - 64..n).collect();
        let mid = MAX_TRUNCATIONS - 128;
        cuts.extend((0..mid).map(|i| 64 + i * (n - 128) / mid));
        cuts.sort_unstable();
        cuts.dedup();
        out.extend(cuts.into_iter().map(|k| good[..k].to_vec()));
    }

    // Flipped, zeroed, and saturated bytes across header, body, and TOC.
    for i in 0..192 {
        let at = rng.below(n);
        let mut b = good.to_vec();
        b[at] = match i % 3 {
            0 => b[at] ^ ((rng.next() >> 32) as u8 | 1),
            1 => 0x00,
            _ => 0xFF,
        };
        out.push(b);
    }

    // Dropped, repeated, and swapped runs.
    for _ in 0..48 {
        let at = rng.below(n);
        let len = 1 + rng.below(64.min(n - at));
        let end = at + len;

        let mut dropped = good[..at].to_vec();
        dropped.extend_from_slice(&good[end..]);
        out.push(dropped);

        let mut repeated = good[..end].to_vec();
        repeated.extend_from_slice(&good[at..]);
        out.push(repeated);

        if end + len <= n {
            let mut swapped = good[..at].to_vec();
            swapped.extend_from_slice(&good[end..end + len]);
            swapped.extend_from_slice(&good[at..end]);
            swapped.extend_from_slice(&good[end + len..]);
            out.push(swapped);
        }
    }

    // Tail 4 KiB garbage, doubled file, reversed file.
    let mut tail = good.to_vec();
    tail.extend((0..4096).map(|_| (rng.next() >> 40) as u8));
    out.push(tail);
    out.push([good, good].concat());
    out.push(good.iter().rev().copied().collect());

    out
}

#[test]
fn deterministic_mutation_fuzzer_zero_panics_within_budget() {
    install_panic_counter();

    let (doc, ..) = build_rich_fixture_document();
    let partition_cfg = PartitionConfig {
        target_tile_entities: 4, // force multiple tiles per space
        ..PartitionConfig::default()
    };

    // Build Raw fixture (inner mutations directly hit decoded schema/table/rtree/ext bytes!)
    let (raw_bytes, _) = doc
        .encode_to_vec_with_config(
            cadf::CodecId::Raw,
            &SnapshotWriteOptions::default(),
            &partition_cfg,
            ReconcileOptions::default(),
        )
        .expect("encode raw fixture");
    assert!(verify_container(&SliceSource::new(&raw_bytes), Limits::default()).ok);

    let mut cases = build_outer_mutations(&raw_bytes, 0x51C2_0001);
    cases.extend(build_inner_checksummed_mutations(&raw_bytes, 0x51C2_0002));

    // Also include LZ4 inner-checksummed mutations when lz4 feature is enabled.
    #[cfg(feature = "lz4")]
    {
        let (lz4_bytes, _) = doc
            .encode_to_vec_with_config(
                cadf::CodecId::ByteStreamSplitLz4,
                &SnapshotWriteOptions::default(),
                &partition_cfg,
                ReconcileOptions::default(),
            )
            .expect("encode lz4 fixture");
        assert!(verify_container(&SliceSource::new(&lz4_bytes), Limits::default()).ok);
        cases.extend(build_inner_checksummed_mutations(&lz4_bytes, 0x51C2_0003));
    }

    let limits = Limits {
        max_file_size: 8 * 1024 * 1024,
        max_chunks: 4096,
        max_chunk_compressed_len: 4 * 1024 * 1024,
        max_chunk_uncompressed_len: 4 * 1024 * 1024,
        max_hydrated_bytes: 16 * 1024 * 1024,
        max_work_units: 10_000_000,
        max_depth: 32,
    };

    let panics_before = PANICS.with(Cell::get);
    let started = Instant::now();

    for (idx, mutated) in cases.iter().enumerate() {
        let src = SliceSource::new(mutated);
        let res = catch_unwind(AssertUnwindSafe(|| {
            let _ = verify_container(&src, limits);
            let _ = doctor_container(&src, limits);
            let _ = inspect_container(&src, limits);
            let _ = Document::open(src, limits, &["techton.bim.wall"]);
        }));
        assert!(res.is_ok(), "unwind panic on mutation case #{idx}");
    }

    let elapsed = started.elapsed();
    let panics_after = PANICS.with(Cell::get);

    assert_eq!(
        panics_after, panics_before,
        "caught or uncaught panics detected during mutation fuzzing (WASM parity violated)"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "mutation fuzz run ({} cases) exceeded 2s budget: {:?}",
        cases.len(),
        elapsed
    );
}

#[test]
fn end_to_end_mixed_version_cross_editor_roundtrip() {
    let (
        doc_a,
        linked_line_id,
        cascade_target_id,
        custom_wall_id,
        cascade_blob_id,
        hard_ref_layer_id,
        hard_ref_block_id,
        unreferenced_layer_id,
        unreferenced_block_id,
    ) = build_rich_fixture_document();

    // 1. Editor A saves full .cadf
    let (bytes_v1, _) = doc_a
        .encode_to_vec(DEFAULT_TEST_CODEC, &SnapshotWriteOptions::default())
        .expect("Editor A encode");
    let verify_v1 = verify_container(&SliceSource::new(&bytes_v1), Limits::default());
    assert!(
        verify_v1.ok,
        "v1 verify failed: {}",
        verify_v1.format_text()
    );
    assert_eq!(verify_v1.entity_count, 13); // 12 model + 1 paper
    assert_eq!(verify_v1.custom_entity_count, 1);
    assert_eq!(verify_v1.extension_count, 1);

    // 2. Editor B (unaware of `techton.bim.wall`) opens the document
    let mut doc_b =
        Document::open(SliceSource::new(&bytes_v1), Limits::default(), &[]).expect("Editor B open");

    // 2a. Editor B translates the CustomEntityEnvelope by (+1500, +1500, 0)
    let translate = [
        1.0, 0.0, 0.0, 1500.0, //
        0.0, 1.0, 0.0, 1500.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ];
    let wall_env = doc_b
        .extensions
        .custom_entities
        .iter_mut()
        .find(|c| c.entity_id == custom_wall_id)
        .expect("wall envelope");
    let old_aabb = wall_env.aabb;
    wall_env
        .apply_foreign_transform(translate, None)
        .expect("apply foreign transform");
    let new_aabb = wall_env.aabb;
    assert!(!old_aabb.intersects(&new_aabb));

    // 2b. Editor B modifies geometry of linked core entity (`PreserveAndFlagStale`)
    let model_entities = doc_b.spaces.get_mut(&SpaceId(0)).expect("model space");
    for e in model_entities.iter_mut() {
        if e.common.entity_id == linked_line_id {
            e.geometry = EntityGeometry::Line {
                start: [0.0, 0.0, 0.0],
                end: [42.0, 5.0, 0.0],
            };
        }
    }

    // 2c. Editor B deletes the `CascadeDelete` target entity
    model_entities.retain(|e| e.common.entity_id != cascade_target_id);

    // 2d. Editor B runs PURGE
    let purge_report = doc_b.purge();
    assert!(purge_report.purged_layers.contains(&unreferenced_layer_id));
    assert!(purge_report.purged_blocks.contains(&unreferenced_block_id));
    assert!(!purge_report.purged_layers.contains(&hard_ref_layer_id));
    assert!(!purge_report.purged_blocks.contains(&hard_ref_block_id));

    // 2e. Editor B re-saves with multi-tile partitioning so R-tree AABB migration is strict
    let multi_tile_cfg = PartitionConfig {
        target_tile_entities: 4,
        ..PartitionConfig::default()
    };
    let (bytes_v2, _) = doc_b
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions {
                generation: 2,
                max_disposable_bytes: None,
            },
            &multi_tile_cfg,
            ReconcileOptions::default(),
        )
        .expect("Editor B save");

    // 3. Verify passes with 0 errors and reports stale binding warning!
    let verify_v2 = verify_container(&SliceSource::new(&bytes_v2), Limits::default());
    assert!(
        verify_v2.ok,
        "v2 verify failed: {}",
        verify_v2.format_text()
    );
    assert!(verify_v2
        .issues
        .iter()
        .any(|i| i.severity == IssueSeverity::Warning && i.code == "stale_extension_binding"));

    // 4. Editor A reopens and checks every cross-version invariant
    let reopened = Document::open(
        SliceSource::new(&bytes_v2),
        Limits::default(),
        &["techton.bim.wall"],
    )
    .expect("Editor A reopen");

    // 4a. Custom entity payload intact + FLAG_FOREIGN_TRANSFORMED + rebuilt R-tree locates new AABB
    let reopened_wall = reopened
        .extensions
        .custom_entities
        .iter()
        .find(|c| c.entity_id == custom_wall_id)
        .expect("reopened wall");
    assert_eq!(reopened_wall.payload_bytes, b"BIM_WALL_OPAQUE_V1_PAYLOAD");
    assert_ne!(
        reopened_wall.flags & CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED,
        0
    );
    assert_eq!(reopened_wall.aabb, new_aabb);

    // Verify PackedRTree on disk locates the custom entity at new_aabb and NOT at old_aabb
    let mut reader_v2 =
        ContainerReader::open(SliceSource::new(&bytes_v2), Limits::default(), &[]).expect("open");
    let rtree_bytes = reader_v2
        .read_decoded_chunk(spatial_index_chunk_id(SpaceId(0)))
        .expect("read rtree");
    let mut budget = WorkBudget::new(Limits::default().max_work_units);
    let rtree = PackedRTree::decode(&rtree_bytes, &Limits::default(), &mut budget).expect("rtree");
    let hits_new = rtree
        .query_bbox(&new_aabb, |_| true)
        .expect("query new aabb");
    let hits_old = rtree
        .query_bbox(&old_aabb, |_| true)
        .expect("query old aabb");
    assert!(
        !hits_new.is_empty(),
        "rebuilt R-tree must locate transformed custom entity at new AABB"
    );
    assert!(
        hits_old.is_empty(),
        "rebuilt R-tree must no longer locate transformed custom entity at old AABB"
    );

    // 4b. Stale binding flagged + fingerprint mismatch detected
    let axis_rec = reopened
        .extensions
        .records
        .iter()
        .find(|r| r.record_id == 1001)
        .expect("axis binding preserved");
    assert_ne!(axis_rec.flags & EXTENSION_FLAG_STALE_BINDING, 0);
    let stale_ids = detect_stale_bindings(&reopened.all_core_entities(), &reopened.extensions);
    assert_eq!(stale_ids, vec![1001]);

    // 4c. Deleted target's CascadeDelete extension and unreferenced blob were GC'd
    assert!(reopened
        .extensions
        .records
        .iter()
        .all(|r| r.record_id != 1002));
    assert!(!reopened.blobs.contains_key(&cascade_blob_id));

    // 4d. Hard-referenced layer & block survived PURGE; unreferenced ones were purged
    assert!(reopened
        .tables
        .layers
        .iter()
        .any(|l| l.id == hard_ref_layer_id));
    assert!(reopened
        .tables
        .blocks
        .iter()
        .any(|b| b.id == hard_ref_block_id));
    assert!(reopened
        .tables
        .layers
        .iter()
        .all(|l| l.id != unreferenced_layer_id));
    assert!(reopened
        .tables
        .blocks
        .iter()
        .all(|b| b.id != unreferenced_block_id));
}

struct CountingSource<'a> {
    inner: SliceSource<'a>,
    reads: std::cell::RefCell<Vec<(u64, usize)>>,
}

impl<'a> CountingSource<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            inner: SliceSource::new(data),
            reads: std::cell::RefCell::new(Vec::new()),
        }
    }

    fn read_count(&self) -> usize {
        self.reads.borrow().len()
    }
}

impl ChunkSource for CountingSource<'_> {
    fn len(&self) -> cadf::Result<u64> {
        self.inner.len()
    }

    fn read_range(&self, offset: u64, buf: &mut [u8]) -> cadf::Result<()> {
        self.reads.borrow_mut().push((offset, buf.len()));
        self.inner.read_range(offset, buf)
    }
}

#[test]
fn deterministic_diff_ignores_disposable_caches_and_reuses_untouched_chunks_verbatim() {
    let (initial_doc, ..) = build_rich_fixture_document();
    let partition_cfg = PartitionConfig {
        target_tile_entities: 3, // multiple tiles in ModelSpace + PaperSpace
        ..PartitionConfig::default()
    };

    let (bytes_v1, stats_v1) = initial_doc
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &partition_cfg,
            ReconcileOptions::default(),
        )
        .expect("save v1");
    assert!(stats_v1.chunks_written > 4);
    assert_eq!(stats_v1.chunks_encoded, stats_v1.chunks_written);
    assert_eq!(stats_v1.chunks_reused_verbatim, 0);

    // Open via Document::open so source_provenance is populated for zero-recompression reuse.
    let mut doc = Document::open(SliceSource::new(&bytes_v1), Limits::default(), &[])
        .expect("open v1 document");
    assert_eq!(doc.source_provenance.len(), stats_v1.chunks_written);

    // 1. Unchanged save via save_reusing_from_source is byte-identical with 0 re-compressions
    //    and 100% verbatim reuse.
    let prev_reader = ContainerReader::open(CountingSource::new(&bytes_v1), Limits::default(), &[])
        .expect("open counting reader");
    let reads_after_open = prev_reader.source().read_count();
    let (bytes_same, stats_same) = doc
        .save_reusing_from_source_with_config(
            &prev_reader,
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &partition_cfg,
            ReconcileOptions::default(),
        )
        .expect("unchanged reuse save");
    assert_eq!(bytes_same, bytes_v1);
    assert_eq!(stats_same.chunks_written, 0);
    assert_eq!(stats_same.chunks_encoded, 0);
    assert_eq!(stats_same.chunks_reused_verbatim, stats_v1.chunks_written);
    // Exactly 1 raw range read per reused chunk (0 extra reads / 0 decompressions).
    assert_eq!(
        prev_reader.source().read_count() - reads_after_open,
        stats_v1.chunks_written
    );

    // 2. Modifying ONLY a disposable cache chunk produces ZERO diff in diff_containers
    let mut doc_cache_only = doc.clone();
    doc_cache_only
        .disposable_caches
        .insert(1, b"DIFFERENT_THUMBNAIL_BYTES_V2".to_vec());
    let (bytes_cache_only, stats_cache) = doc_cache_only
        .save_reusing_from_source_with_config(
            &prev_reader,
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &partition_cfg,
            ReconcileOptions::default(),
        )
        .expect("cache-only save");
    assert_eq!(stats_cache.chunks_written, 1);
    assert_eq!(stats_cache.chunks_encoded, 1);
    assert_eq!(
        stats_cache.chunks_reused_verbatim,
        stats_v1.chunks_written - 1
    );

    let diff_cache = diff_containers(
        &SliceSource::new(&bytes_v1),
        &SliceSource::new(&bytes_cache_only),
        Limits::default(),
    )
    .expect("diff cache only");
    assert!(
        diff_cache.identical,
        "disposable cache edit must produce empty diff, got: {:?}",
        diff_cache.lines
    );

    // 3. Modifying only PaperSpace preserves ModelSpace tiles, tables, strings, blobs verbatim
    //    with zero re-compression of untouched chunks.
    let paper_entities = doc.spaces.get_mut(&SpaceId(1)).expect("paper space");
    paper_entities[0].geometry = EntityGeometry::Line {
        start: [10.0, 10.0, 0.0],
        end: [250.0, 150.0, 0.0],
    };
    let (bytes_edited, stats_edited) = doc
        .save_reusing_from_source_with_config(
            &prev_reader,
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &partition_cfg,
            ReconcileOptions::default(),
        )
        .expect("paper edit save");
    assert!(stats_edited.chunks_reused_verbatim > 0);
    assert_eq!(stats_edited.chunks_encoded, stats_edited.chunks_written);
    assert!(stats_edited.chunks_encoded < stats_v1.chunks_written);
    assert!(verify_container(&SliceSource::new(&bytes_edited), Limits::default()).ok);

    let diff_edited = diff_containers(
        &SliceSource::new(&bytes_v1),
        &SliceSource::new(&bytes_edited),
        Limits::default(),
    )
    .expect("diff paper edit");
    assert!(!diff_edited.identical);
    assert!(diff_edited.lines.iter().any(|l| l.contains("space=1")));
}

#[test]
fn space_aware_purge_does_not_keep_unreferenced_block_space_entities_alive() {
    let (mut doc, .., unreferenced_layer_id, unreferenced_block_id) = build_rich_fixture_document();

    // Place a core entity INSIDE the unreferenced block's own space referencing unreferenced_layer_id.
    // Because unreferenced_block_id is never inserted in ModelSpace/PaperSpace or Hard-referenced,
    // space-aware Document::purge() must purge BOTH unreferenced_block_id and unreferenced_layer_id!
    let unref_block_space = doc
        .tables
        .blocks
        .iter()
        .find(|b| b.id == unreferenced_block_id)
        .expect("unreferenced block")
        .space_id;
    let mut ids = IdGenerator::new(0xBEEF_9999);
    doc.spaces
        .entry(unref_block_space)
        .or_default()
        .push(Entity {
            common: CommonProps::new(ids.next_id(), 1, unreferenced_layer_id),
            geometry: EntityGeometry::Point([1.0, 2.0, 3.0]),
        });

    let report = doc.purge();
    assert!(report.purged_blocks.contains(&unreferenced_block_id));
    assert!(report.purged_layers.contains(&unreferenced_layer_id));
}

#[cfg(feature = "lz4")]
#[test]
fn tile_coordinate_pools_use_byte_stream_split_f64_with_bit_exactness_and_compression() {
    use cadf::{
        decode_chunk_payload, decode_tile_entities, encode_chunk_payload, encode_tile_entities,
        CodecId,
    };

    let mut ids = IdGenerator::new(0x050A_7F64);
    let mut entities = Vec::new();
    for i in 0..256u32 {
        let base_x = 500_000.0 + f64::from(i) * 0.125;
        let base_y = 4_200_000.0 + f64::from(i) * 0.25;
        let z = if i == 0 {
            -0.0_f64
        } else if i == 1 {
            f64::from_bits(1) // smallest positive subnormal
        } else {
            100.0 + f64::from(i) * 0.0625
        };
        entities.push(Entity {
            common: CommonProps::new(ids.next_id(), i, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [base_x, base_y, z],
                end: [base_x + 1.5, base_y + 2.5, z],
            },
        });
    }

    let raw_tile = encode_tile_entities(&entities).expect("encode tile");
    let compressed =
        encode_chunk_payload(CodecId::ByteStreamSplitLz4, &raw_tile, 1).expect("lz4 compress");
    // Structured civil coordinates with 8-lane byte-stream-split compress strongly under LZ4.
    assert!(
        compressed.len() * 2 < raw_tile.len(),
        "expected >2x compression on byte-stream-split civil f64 tile: comp={} raw={}",
        compressed.len(),
        raw_tile.len()
    );

    let limits = Limits::default();
    let mut budget = WorkBudget::new(limits.max_work_units);
    let decompressed = decode_chunk_payload(
        CodecId::ByteStreamSplitLz4,
        &compressed,
        raw_tile.len() as u64,
        &limits,
        &mut budget,
    )
    .expect("lz4 decompress");
    let decoded = decode_tile_entities(&decompressed, &limits, &mut budget).expect("decode tile");
    assert_eq!(decoded.len(), entities.len());

    // Verify exact IEEE-754 bit patterns including -0.0 and subnormal.
    for (orig, dec) in entities.iter().zip(decoded.iter()) {
        match (&orig.geometry, &dec.geometry) {
            (
                EntityGeometry::Line { start: s1, end: e1 },
                EntityGeometry::Line { start: s2, end: e2 },
            ) => {
                for axis in 0..3 {
                    assert_eq!(s1[axis].to_bits(), s2[axis].to_bits());
                    assert_eq!(e1[axis].to_bits(), e2[axis].to_bits());
                }
            }
            _ => panic!("expected Line"),
        }
    }
}

#[test]
fn verify_catches_stale_rtree_bounding_box() {
    let (doc, ..) = build_rich_fixture_document();
    let (mut bytes, _) = doc
        .encode_to_vec(cadf::CodecId::Raw, &SnapshotWriteOptions::default())
        .expect("encode raw");

    // Corrupt the PackedRTree for ModelSpace by shifting its leaf AABB away from the tile AABB,
    // then recompute chunk/TOC/superblock checksums so outer integrity passes!
    let header_arr: &[u8; SUPERBLOCK_TOTAL_LEN] =
        bytes[..SUPERBLOCK_TOTAL_LEN].try_into().expect("header");
    let sb = select_active_superblock(header_arr).expect("sb");
    let toc_start = sb.toc_offset as usize;
    let toc_end = toc_start + sb.toc_len as usize;
    let mut budget = WorkBudget::new(Limits::default().max_work_units);
    let mut toc = Toc::decode(
        &bytes[toc_start..toc_end],
        bytes.len() as u64,
        sb.toc_offset,
        &Limits::default(),
        &mut budget,
    )
    .expect("toc");

    let rtree_chunk_id = spatial_index_chunk_id(SpaceId(0));
    let rtree_idx = toc
        .chunks
        .iter()
        .position(|c| c.chunk_id == rtree_chunk_id)
        .expect("rtree entry");
    let rtree_start = toc.chunks[rtree_idx].offset as usize;
    let rtree_len = toc.chunks[rtree_idx].compressed_len as usize;

    let orig_rtree = PackedRTree::decode(
        &bytes[rtree_start..rtree_start + rtree_len],
        &Limits::default(),
        &mut budget,
    )
    .expect("decode rtree");
    let mut leaves = orig_rtree.leaves();
    assert!(!leaves.is_empty());
    leaves[0].aabb = Aabb3::new([9000.0, 9000.0, 0.0], [9010.0, 9010.0, 0.0]).expect("stale aabb");
    let stale_rtree = PackedRTree::build(&leaves).expect("rebuild stale rtree");
    let stale_bytes = stale_rtree.encode().expect("encode stale rtree");
    assert_eq!(stale_bytes.len(), rtree_len);

    bytes[rtree_start..rtree_start + rtree_len].copy_from_slice(&stale_bytes);
    toc.chunks[rtree_idx].checksum = xxh3_64(&stale_bytes);
    let new_toc_bytes = toc.encode().expect("encode toc");
    assert_eq!(new_toc_bytes.len(), toc_end - toc_start);
    bytes[toc_start..toc_end].copy_from_slice(&new_toc_bytes);

    let new_sb = SuperblockSlot::new(
        sb.generation,
        sb.toc_offset,
        sb.toc_len,
        xxh3_64(&new_toc_bytes),
        sb.flags,
        sb.prev_toc_offset,
    );
    let header = encode_dual_superblock(Some(&new_sb), None);
    bytes[..SUPERBLOCK_TOTAL_LEN].copy_from_slice(&header);

    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    assert!(!report.ok);
    assert!(
        report
            .issues
            .iter()
            .any(|i| i.code == "rtree_leaf_aabb_mismatch"),
        "expected rtree_leaf_aabb_mismatch, got: {:?}",
        report.issues
    );

    // Ensure local_tile_chunk_id helper is exercised too
    assert_ne!(local_tile_chunk_id(SpaceId(0), 0), rtree_chunk_id);
}

#[test]
fn doctor_reports_slot_health_and_disposable_bytes() {
    let (doc, ..) = build_rich_fixture_document();
    let (bytes, _) = doc
        .encode_to_vec(DEFAULT_TEST_CODEC, &SnapshotWriteOptions::default())
        .expect("encode");

    let report = doctor_container(&SliceSource::new(&bytes), Limits::default());
    assert!(report.healthy);
    assert_eq!(report.active_slot, Some(ActiveSlot::SlotA));
    assert!(matches!(report.slot_a, SlotHealth::Valid { .. }));
    assert_eq!(report.slot_b, SlotHealth::Empty);
    assert_eq!(report.disposable_chunk_count, 1);
    assert!(report.disposable_bytes > 0);
    assert_eq!(report.dead_bytes, 0);
}

#[cfg(feature = "std")]
mod cli_tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use cadf::{SafeWriteOptions, SnapshotWriteOptions, SpaceId};

    use super::{build_rich_fixture_document, DEFAULT_TEST_CODEC};

    static CLI_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let seq = CLI_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("cadf_cli_{label}_{}_{}", std::process::id(), seq));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn cli_verify_doctor_inspect_diff_end_to_end() {
        let bin = env!("CARGO_BIN_EXE_cadf");
        let dir = temp_dir("e2e");

        let (mut doc_a, ..) = build_rich_fixture_document();
        let file_a = dir.join("a.cadf");
        doc_a
            .save_to_path(
                &file_a,
                DEFAULT_TEST_CODEC,
                &SnapshotWriteOptions::default(),
                &SafeWriteOptions::default(),
            )
            .expect("save a");

        // File B: only disposable cache changed -> `cadf diff` MUST exit 0 (identical)!
        let mut doc_cache = doc_a.clone();
        doc_cache
            .disposable_caches
            .insert(1, b"OTHER_THUMBNAIL".to_vec());
        let file_cache = dir.join("a_cache.cadf");
        doc_cache
            .save_to_path(
                &file_cache,
                DEFAULT_TEST_CODEC,
                &SnapshotWriteOptions::default(),
                &SafeWriteOptions::default(),
            )
            .expect("save a_cache");

        // File C: semantic entity edit -> `cadf diff` MUST exit 1!
        doc_a.spaces.get_mut(&SpaceId(1)).expect("paper").clear();
        let file_c = dir.join("c.cadf");
        doc_a
            .save_to_path(
                &file_c,
                DEFAULT_TEST_CODEC,
                &SnapshotWriteOptions::default(),
                &SafeWriteOptions::default(),
            )
            .expect("save c");

        // Corrupt file
        let mut corrupt_bytes = fs::read(&file_a).expect("read a");
        corrupt_bytes[0] ^= 0xFF; // corrupt Slot A magic & checksum (Slot B is zeroed)
        let file_corrupt = dir.join("corrupt.cadf");
        fs::write(&file_corrupt, &corrupt_bytes).expect("write corrupt");

        // 1. cadf verify valid -> exit 0
        let out = Command::new(bin)
            .args(["verify", file_a.to_str().expect("utf8")])
            .output()
            .expect("run verify");
        assert_eq!(out.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&out.stdout).contains("status: OK"));

        // 2. cadf verify corrupt -> exit 1
        let out = Command::new(bin)
            .args(["verify", file_corrupt.to_str().expect("utf8")])
            .output()
            .expect("run verify corrupt");
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stdout).contains("status: FAILED"));

        // 3. cadf doctor valid -> exit 0; corrupt -> exit 1
        let out = Command::new(bin)
            .args(["doctor", file_a.to_str().expect("utf8")])
            .output()
            .expect("run doctor");
        assert_eq!(out.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&out.stdout).contains("doctor_status: HEALTHY"));

        let out = Command::new(bin)
            .args(["doctor", file_corrupt.to_str().expect("utf8")])
            .output()
            .expect("run doctor corrupt");
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stdout).contains("doctor_status: UNHEALTHY"));

        // 4. cadf inspect valid -> deterministic output, exit 0
        let out1 = Command::new(bin)
            .args(["inspect", file_a.to_str().expect("utf8")])
            .output()
            .expect("run inspect 1");
        let out2 = Command::new(bin)
            .args(["inspect", file_a.to_str().expect("utf8")])
            .output()
            .expect("run inspect 2");
        assert_eq!(out1.status.code(), Some(0));
        assert_eq!(out1.stdout, out2.stdout);
        let inspect_txt = String::from_utf8_lossy(&out1.stdout);
        assert!(inspect_txt.contains("CADF 0.1"));
        assert!(inspect_txt.contains("volatile payload omitted"));

        // 5. cadf diff a vs a_cache -> exit 0 (disposable ignored)
        let out = Command::new(bin)
            .args([
                "diff",
                file_a.to_str().expect("utf8"),
                file_cache.to_str().expect("utf8"),
            ])
            .output()
            .expect("run diff cache");
        assert_eq!(out.status.code(), Some(0));

        // 6. cadf diff a vs c -> exit 1 (differences found)
        let out = Command::new(bin)
            .args([
                "diff",
                file_a.to_str().expect("utf8"),
                file_c.to_str().expect("utf8"),
            ])
            .output()
            .expect("run diff edited");
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stdout).contains("- entity space=1"));

        // 7. cadf diff a vs corrupt -> exit 2 (error)
        let out = Command::new(bin)
            .args([
                "diff",
                file_a.to_str().expect("utf8"),
                file_corrupt.to_str().expect("utf8"),
            ])
            .output()
            .expect("run diff corrupt");
        assert_eq!(out.status.code(), Some(2));

        let _ = fs::remove_dir_all(&dir);
    }
}
