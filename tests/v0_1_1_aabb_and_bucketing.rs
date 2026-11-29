//! CADF v0.1.1 regression & conformance tests:
//! 1. Exact analytical bulge arc AABB for `LwPolyline` (open, closed, semicircle, quarter-arc,
//!    major arc, positive/negative bulge) and `Hatch` bulged boundary loops.
//! 2. `BlockInsert` context-aware AABB (single insert with non-origin `base_point`, scale,
//!    rotation, and MINSERT grid) + `PackedRTree::query_bbox` hit far from `position`.
//! 3. `Text` context-aware AABB (string length + `TextStyle::width_factor` + `90°`/`180°`
//!    rotation) + `PackedRTree::query_bbox` hit at the far end of the rotated text.
//! 4. Wire-compatible stable Hilbert prefix bucketing + `save_reusing_from_source` verifying
//!    >= 75% verbatim reuse of untouched spatial tiles after localized insert and delete.

use cadf::{
    spatial_index_chunk_id, verify_container, Aabb3, BlockDefinition, BlockId, ChunkKind, Color,
    CommonProps, ContainerReader, Document, Entity, EntityGeometry, HatchLoop, IdGenerator, Layer,
    LayerFlags, LayerId, Limits, Linetype, LinetypeId, PackedRTree, PartitionConfig,
    ReconcileOptions, SliceSource, SnapshotWriteOptions, SpaceId, StringId, TextStyle, TextStyleId,
    WorkBudget,
};

#[cfg(feature = "lz4")]
const DEFAULT_TEST_CODEC: cadf::CodecId = cadf::CodecId::ByteStreamSplitLz4;
#[cfg(not(feature = "lz4"))]
const DEFAULT_TEST_CODEC: cadf::CodecId = cadf::CodecId::Raw;

/// Samples `samples` points along the exact 2D CAD bulge arc from `p0` to `p1`.
fn sample_bulge_arc(p0: [f64; 2], p1: [f64; 2], bulge: f64, samples: usize) -> Vec<[f64; 2]> {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let chord = dx.hypot(dy);
    assert!(chord > 0.0);
    let theta = 4.0 * bulge.atan();
    let k = 0.25 * (1.0 / bulge - bulge);
    let mx = p0[0] + 0.5 * dx;
    let my = p0[1] + 0.5 * dy;
    let cx = mx - dy * k;
    let cy = my + dx * k;
    let r = 0.25 * chord * (1.0 / bulge.abs() + bulge.abs());
    let start_angle = (p0[1] - cy).atan2(p0[0] - cx);

    (0..=samples)
        .map(|i| {
            let t = (i as f64) / (samples as f64);
            let a = start_angle + theta * t;
            [cx + r * a.cos(), cy + r * a.sin()]
        })
        .collect()
}

fn assert_aabb_encloses_2d(aabb: &Aabb3, pts: &[[f64; 2]], tol: f64) {
    for &[x, y] in pts {
        assert!(
            x >= aabb.min[0] - tol && x <= aabb.max[0] + tol,
            "x={x} outside [{}, {}]",
            aabb.min[0],
            aabb.max[0]
        );
        assert!(
            y >= aabb.min[1] - tol && y <= aabb.max[1] + tol,
            "y={y} outside [{}, {}]",
            aabb.min[1],
            aabb.max[1]
        );
    }
}

#[test]
fn bulge_aabb_covers_semicircle_quarter_major_closed_and_hatch() {
    let mut ids = IdGenerator::new(0xB016_0001);
    let quarter_bulge = (core::f64::consts::FRAC_PI_8).tan();

    // 1. Open LwPolyline: semicircle (+1.0, -1.0), quarter-arc, major arc (+2.5, -2.5).
    for &bulge in &[1.0, -1.0, quarter_bulge, -quarter_bulge, 2.5, -2.5] {
        let p0 = [0.0, 0.0];
        let p1 = [10.0, 0.0];
        let poly = Entity {
            common: CommonProps::new(ids.next_id(), 1, LayerId(0)),
            geometry: EntityGeometry::LwPolyline {
                vertices: vec![p0, p1],
                bulges: vec![(0, bulge)],
                widths: vec![],
                closed: false,
                elevation: 3.5,
                extrusion: None,
            },
        };
        let aabb = poly.aabb().expect("bulge aabb");
        let sampled = sample_bulge_arc(p0, p1, bulge, 512);
        assert_aabb_encloses_2d(&aabb, &sampled, 1e-11);
        assert!((aabb.min[2] - 3.5).abs() < 1e-12);
        assert!((aabb.max[2] - 3.5).abs() < 1e-12);

        // Must strictly extend beyond the chord vertices [0..10, 0..0].
        let y_span = aabb.max[1] - aabb.min[1];
        assert!(
            y_span > 1.0,
            "expected bulged polyline (b={bulge}) to extend outside chord, got {aabb:?}"
        );
        if bulge.abs() > 1.0 {
            // Major arc must bulge past both x < 0 and x > 10!
            assert!(
                aabb.min[0] < -1.0 && aabb.max[0] > 11.0,
                "major arc (b={bulge}) must exceed chord x-span [0, 10], got {aabb:?}"
            );
        }
    }

    // 2. Closed LwPolyline with bulge on the closing segment (last vertex -> first vertex).
    let closed_verts = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let closed_poly = Entity {
        common: CommonProps::new(ids.next_id(), 2, LayerId(0)),
        geometry: EntityGeometry::LwPolyline {
            vertices: closed_verts.clone(),
            bulges: vec![(3, 1.0)], // CCW semicircle from (0,10) -> (0,0) bulges to x = -5.0
            widths: vec![],
            closed: true,
            elevation: 0.0,
            extrusion: None,
        },
    };
    let closed_aabb = closed_poly.aabb().expect("closed bulge aabb");
    let closing_samples = sample_bulge_arc(closed_verts[3], closed_verts[0], 1.0, 256);
    assert_aabb_encloses_2d(&closed_aabb, &closing_samples, 1e-11);
    assert!(
        (closed_aabb.min[0] - (-5.0)).abs() < 1e-11,
        "closing semicircle must reach x=-5.0, got {closed_aabb:?}"
    );

    // 3. Hatch with bulged boundary loop (including closing-segment major arc).
    let hatch_verts = vec![[20.0, 20.0], [30.0, 20.0], [30.0, 30.0]];
    let hatch = Entity {
        common: CommonProps::new(ids.next_id(), 3, LayerId(0)),
        geometry: EntityGeometry::Hatch {
            loops: vec![HatchLoop {
                vertices: hatch_verts.clone(),
                bulges: vec![(0, -1.0), (2, 2.0)],
            }],
            pattern_name: StringId(0),
            solid: true,
            angle: 0.0,
            scale: 1.0,
            elevation: 1.0,
            extrusion: None,
        },
    };
    let hatch_aabb = hatch.aabb().expect("hatch bulge aabb");
    let s0 = sample_bulge_arc(hatch_verts[0], hatch_verts[1], -1.0, 256);
    let s2 = sample_bulge_arc(hatch_verts[2], hatch_verts[0], 2.0, 256);
    assert_aabb_encloses_2d(&hatch_aabb, &s0, 1e-11);
    assert_aabb_encloses_2d(&hatch_aabb, &s2, 1e-11);
    assert!(
        hatch_aabb.max[1] > 35.0,
        "hatch major bulge loop must extend well beyond chord vertices, got {hatch_aabb:?}"
    );
}

#[test]
fn block_insert_context_aabb_and_rtree_query_far_from_position() {
    let mut doc = Document::new();
    let s_layer0 = doc.strings.intern("0").expect("intern");
    let s_lt = doc.strings.intern("CONTINUOUS").expect("intern");
    let s_blk = doc.strings.intern("LONG_BEAM").expect("intern");
    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: s_lt,
        description: s_lt,
        dashes: vec![],
    });
    doc.tables.layers.push(Layer {
        id: LayerId(0),
        name: s_layer0,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });

    // Block with non-origin base_point [10, 5, 0] and local_aabb [10..110, 5..25, 0..10].
    // Relative to base_point, the block spans [0..100, 0..20, 0..10].
    let block_def = BlockDefinition {
        id: BlockId(1),
        name: s_blk,
        base_point: [10.0, 5.0, 0.0],
        local_aabb: Aabb3::new([10.0, 5.0, 0.0], [110.0, 25.0, 10.0]).expect("block aabb"),
        space_id: SpaceId(100),
    };
    doc.tables.blocks.push(block_def.clone());

    let mut ids = IdGenerator::new(0xB10C_0001);
    let rot = core::f64::consts::FRAC_PI_4; // 45 deg
    let single_insert = Entity {
        common: CommonProps::new(ids.next_id(), 10, LayerId(0)),
        geometry: EntityGeometry::BlockInsert {
            block_id: BlockId(1),
            position: [1000.0, 2000.0, 0.0],
            scale: [2.0, 1.5, 1.0],
            rotation: rot,
            rows: 1,
            cols: 1,
            row_spacing: 0.0,
            col_spacing: 0.0,
            extrusion: None,
        },
    };

    let single_aabb = single_insert
        .aabb_with_context(&doc.tables, &doc.strings)
        .expect("single block insert aabb");

    // Must NOT be a degenerate point AABB at [1000, 2000, 0].
    assert!(single_aabb.diagonal() > 100.0);

    // Verify all 8 transformed corners of local_aabb are enclosed.
    let (sin_r, cos_r) = rot.sin_cos();
    for &lx in &[0.0_f64, 100.0] {
        for &ly in &[0.0_f64, 20.0] {
            for &lz in &[0.0_f64, 10.0] {
                let sx = lx * 2.0;
                let sy = ly * 1.5;
                let wx = 1000.0 + sx * cos_r - sy * sin_r;
                let wy = 2000.0 + sx * sin_r + sy * cos_r;
                let wz = lz;
                assert!(wx >= single_aabb.min[0] - 1e-9 && wx <= single_aabb.max[0] + 1e-9);
                assert!(wy >= single_aabb.min[1] - 1e-9 && wy <= single_aabb.max[1] + 1e-9);
                assert!(wz >= single_aabb.min[2] - 1e-9 && wz <= single_aabb.max[2] + 1e-9);
            }
        }
    }

    // Also test MINSERT grid (3 rows x 4 cols).
    let minsert = Entity {
        common: CommonProps::new(ids.next_id(), 20, LayerId(0)),
        geometry: EntityGeometry::BlockInsert {
            block_id: BlockId(1),
            position: [0.0, 0.0, 0.0],
            scale: [1.0, 1.0, 1.0],
            rotation: rot,
            rows: 3,
            cols: 4,
            row_spacing: 50.0,
            col_spacing: 120.0,
            extrusion: None,
        },
    };
    let minsert_aabb = minsert
        .aabb_with_context(&doc.tables, &doc.strings)
        .expect("minsert aabb");
    // Far corner of instance (row=2, col=3): local offset (360, 100) + block far corner (100, 20) = (460, 120).
    let far_x = 460.0 * cos_r - 120.0 * sin_r;
    let far_y = 460.0 * sin_r + 120.0 * cos_r;
    assert!(far_x >= minsert_aabb.min[0] - 1e-9 && far_x <= minsert_aabb.max[0] + 1e-9);
    assert!(far_y >= minsert_aabb.min[1] - 1e-9 && far_y <= minsert_aabb.max[1] + 1e-9);

    // Save document and verify PackedRTree::query_bbox hits a viewport far from `position` [1000, 2000].
    doc.spaces
        .entry(SpaceId(0))
        .or_default()
        .push(single_insert);
    let (bytes, _) = doc
        .encode_to_vec(DEFAULT_TEST_CODEC, &SnapshotWriteOptions::default())
        .expect("encode doc");
    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    assert!(report.ok, "verify failed: {}", report.format_text());

    let mut reader =
        ContainerReader::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("open");
    let rtree_bytes = reader
        .read_decoded_chunk(spatial_index_chunk_id(SpaceId(0)))
        .expect("read rtree");
    let mut budget = WorkBudget::new(Limits::default().max_work_units);
    let rtree = PackedRTree::decode(&rtree_bytes, &Limits::default(), &mut budget).expect("rtree");

    // Far tip of scaled+rotated block is around [1000 + 200*cos(45°), 2000 + 200*sin(45°)] ≈ [1141.4, 2141.4].
    let far_viewport = Aabb3::new([1135.0, 2135.0, -1.0], [1145.0, 2145.0, 11.0]).expect("vp");
    let hits = rtree
        .query_bbox(&far_viewport, |_| true)
        .expect("query far viewport");
    assert!(
        !hits.is_empty(),
        "PackedRTree must hit BlockInsert far from insertion point"
    );
}

#[test]
fn text_context_aabb_rotated_90_and_180_and_rtree_hit_at_far_end() {
    let mut doc = Document::new();
    let s_layer0 = doc.strings.intern("0").expect("intern");
    let s_lt = doc.strings.intern("CONTINUOUS").expect("intern");
    let s_style = doc.strings.intern("WIDE").expect("intern");
    let s_font = doc.strings.intern("arial.ttf").expect("intern");
    let s_long = doc
        .strings
        .intern("12345678901234567890") // 20 chars
        .expect("intern");

    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: s_lt,
        description: s_lt,
        dashes: vec![],
    });
    doc.tables.layers.push(Layer {
        id: LayerId(0),
        name: s_layer0,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });
    doc.tables.text_styles.push(TextStyle {
        id: TextStyleId(1),
        name: s_style,
        font: s_font,
        fixed_height: 0.0,
        width_factor: 1.5,
        oblique_angle: 0.0,
    });

    // est_width = 20 * 10.0 * 1.5 * 1.25 = 375.0
    let mut ids = IdGenerator::new(0x7E57_0001);
    let text_90 = Entity {
        common: CommonProps::new(ids.next_id(), 10, LayerId(0)),
        geometry: EntityGeometry::Text {
            position: [100.0, 100.0, 0.0],
            align_point: None,
            height: 10.0,
            rotation: core::f64::consts::FRAC_PI_2, // 90 deg -> extends in +Y by ~375
            text: s_long,
            style_id: TextStyleId(1),
            h_align: 0,
            v_align: 0,
            extrusion: None,
        },
    };
    let text_180 = Entity {
        common: CommonProps::new(ids.next_id(), 20, LayerId(0)),
        geometry: EntityGeometry::Text {
            position: [1000.0, 100.0, 0.0],
            align_point: None,
            height: 10.0,
            rotation: core::f64::consts::PI, // 180 deg -> extends in -X by ~375
            text: s_long,
            style_id: TextStyleId(1),
            h_align: 0,
            v_align: 0,
            extrusion: None,
        },
    };

    let aabb_90 = text_90
        .aabb_with_context(&doc.tables, &doc.strings)
        .expect("text 90 aabb");
    assert!(
        aabb_90.max[1] >= 474.9,
        "90-deg rotated 20-char text must reach y >= 475, got {aabb_90:?}"
    );
    assert!(
        aabb_90.min[0] <= 87.6 && aabb_90.max[0] >= 103.4,
        "90-deg rotated text height band must cover x in [87.5, 103.5], got {aabb_90:?}"
    );

    let aabb_180 = text_180
        .aabb_with_context(&doc.tables, &doc.strings)
        .expect("text 180 aabb");
    assert!(
        aabb_180.min[0] <= 625.1,
        "180-deg rotated 20-char text must reach x <= 625, got {aabb_180:?}"
    );

    doc.spaces
        .entry(SpaceId(0))
        .or_default()
        .extend([text_90, text_180]);

    let cfg = PartitionConfig {
        target_tile_entities: 1,
        stable_cell_size: Some(256.0),
        ..PartitionConfig::default()
    };
    let (bytes, _) = doc
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("encode text doc");
    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    assert!(report.ok, "verify failed: {}", report.format_text());

    let mut reader =
        ContainerReader::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("open");
    let rtree_bytes = reader
        .read_decoded_chunk(spatial_index_chunk_id(SpaceId(0)))
        .expect("read rtree");
    let mut budget = WorkBudget::new(Limits::default().max_work_units);
    let rtree = PackedRTree::decode(&rtree_bytes, &Limits::default(), &mut budget).expect("rtree");

    // Query far end of the 90-deg text around (100, 460) and 180-deg text around (640, 100).
    let vp_90 = Aabb3::new([95.0, 455.0, -1.0], [105.0, 465.0, 1.0]).expect("vp 90");
    let vp_180 = Aabb3::new([635.0, 95.0, -1.0], [645.0, 105.0, 1.0]).expect("vp 180");
    assert!(
        !rtree.query_bbox(&vp_90, |_| true).expect("q90").is_empty(),
        "R-tree must hit 90-deg text at its far end"
    );
    assert!(
        !rtree
            .query_bbox(&vp_180, |_| true)
            .expect("q180")
            .is_empty(),
        "R-tree must hit 180-deg text at its far end"
    );
}

#[test]
fn stable_hilbert_bucketing_reuses_untouched_spatial_tiles_on_insert_and_delete() {
    let mut doc = Document::new();
    let s_layer0 = doc.strings.intern("0").expect("intern");
    let s_lt = doc.strings.intern("CONTINUOUS").expect("intern");
    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: s_lt,
        description: s_lt,
        dashes: vec![],
    });
    doc.tables.layers.push(Layer {
        id: LayerId(0),
        name: s_layer0,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });

    // Populate 16 distinct 100x100 grid cells (4x4) with 10 small lines each (160 entities total).
    let mut ids = IdGenerator::new(0x57AB_1E01);
    let mut entities = Vec::new();
    let mut cell0_first_id = None;
    let mut draw_order: u32 = 1;
    for gy in 0..4 {
        for gx in 0..4 {
            let base_x = (gx * 100) as f64;
            let base_y = (gy * 100) as f64;
            for k in 0..10 {
                let eid = ids.next_id();
                if gx == 0 && gy == 0 && k == 0 {
                    cell0_first_id = Some(eid);
                }
                let x = base_x + 10.0 + (k as f64) * 2.0;
                let y = base_y + 10.0;
                entities.push(Entity {
                    common: CommonProps::new(eid, draw_order, LayerId(0)),
                    geometry: EntityGeometry::Line {
                        start: [x, y, 0.0],
                        end: [x + 1.0, y + 1.0, 0.0],
                    },
                });
                draw_order += 1;
            }
        }
    }
    doc.spaces.insert(SpaceId(0), entities);

    // Auto-snapped power-of-2 cell size (`stable_cell_size: None`) with target 10 entities/tile.
    let cfg = PartitionConfig {
        target_tile_entities: 10,
        ..PartitionConfig::default()
    };

    let (bytes_v1, stats_v1) = doc
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("save v1");
    let v1_report = verify_container(&SliceSource::new(&bytes_v1), Limits::default());
    assert!(
        v1_report.ok,
        "v1 verify failed: {}",
        v1_report.format_text()
    );

    let reader_v1 =
        ContainerReader::open(SliceSource::new(&bytes_v1), Limits::default(), &[]).expect("open");
    let spatial_tile_count_v1 = reader_v1
        .toc()
        .chunks
        .iter()
        .filter(|c| c.kind == ChunkKind::SpatialTile)
        .count();
    assert!(
        spatial_tile_count_v1 >= 8,
        "expected >= 8 spatial tiles, got {spatial_tile_count_v1}"
    );
    assert_eq!(stats_v1.chunks_reused_verbatim, 0);

    // Case 1: Insert 1 new entity inside cell (0, 0) and save via save_reusing_from_source.
    let mut doc_ins = Document::open(SliceSource::new(&bytes_v1), Limits::default(), &[])
        .expect("reopen for insert");
    doc_ins.spaces.entry(SpaceId(0)).or_default().push(Entity {
        common: CommonProps::new(ids.next_id(), 9999, LayerId(0)),
        geometry: EntityGeometry::Line {
            start: [15.0, 15.0, 0.0],
            end: [16.0, 16.0, 0.0],
        },
    });

    let (bytes_ins, stats_ins) = doc_ins
        .save_reusing_from_source_with_config(
            &reader_v1,
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions {
                generation: 2,
                max_disposable_bytes: None,
            },
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("save after insert");
    let ins_report = verify_container(&SliceSource::new(&bytes_ins), Limits::default());
    assert!(
        ins_report.ok,
        "insert verify failed: {}",
        ins_report.format_text()
    );

    // Only 1 touched tile + 1 SpatialIndex should be re-encoded; Strings/Metadata/Tables +
    // >= 75% (actually ~94%) of spatial tiles must be reused verbatim!
    let reused_spatial_min = (spatial_tile_count_v1 * 3).div_ceil(4);
    assert!(
        stats_ins.chunks_reused_verbatim >= reused_spatial_min + 3,
        "insert reuse too low: reused={} encoded={} total_tiles={}",
        stats_ins.chunks_reused_verbatim,
        stats_ins.chunks_encoded,
        spatial_tile_count_v1
    );
    assert!(
        stats_ins.chunks_encoded <= 2,
        "expected <= 2 re-encoded chunks (1 touched tile + 1 R-tree), got {}",
        stats_ins.chunks_encoded
    );

    // Case 2: Delete 1 entity inside cell (0, 0) and save via save_reusing_from_source.
    let mut doc_del = Document::open(SliceSource::new(&bytes_v1), Limits::default(), &[])
        .expect("reopen for delete");
    let remove_id = cell0_first_id.expect("cell0_first_id");
    doc_del
        .spaces
        .get_mut(&SpaceId(0))
        .expect("space 0")
        .retain(|e| e.common.entity_id != remove_id);

    let (bytes_del, stats_del) = doc_del
        .save_reusing_from_source_with_config(
            &reader_v1,
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions {
                generation: 2,
                max_disposable_bytes: None,
            },
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("save after delete");
    let del_report = verify_container(&SliceSource::new(&bytes_del), Limits::default());
    assert!(
        del_report.ok,
        "delete verify failed: {}",
        del_report.format_text()
    );
    assert!(
        stats_del.chunks_reused_verbatim >= reused_spatial_min + 3,
        "delete reuse too low: reused={} encoded={} total_tiles={}",
        stats_del.chunks_reused_verbatim,
        stats_del.chunks_encoded,
        spatial_tile_count_v1
    );
    assert!(
        stats_del.chunks_encoded <= 2,
        "expected <= 2 re-encoded chunks (1 touched tile + 1 R-tree), got {}",
        stats_del.chunks_encoded
    );
}

#[test]
fn text_context_aabb_uses_style_fixed_height_when_text_height_is_zero() {
    let mut doc = Document::new();
    let style_name = doc.strings.intern("FIXED_12").expect("intern");
    let font_name = doc.strings.intern("txt.shx").expect("intern");
    let text_str = doc.strings.intern("HELLO").expect("intern");
    doc.tables.text_styles.push(TextStyle {
        id: TextStyleId(5),
        name: style_name,
        font: font_name,
        fixed_height: 12.0,
        width_factor: 1.5,
        oblique_angle: 0.0,
    });

    let text = EntityGeometry::Text {
        position: [100.0, 200.0, 0.0],
        align_point: None,
        height: 0.0,
        rotation: 0.0,
        text: text_str,
        style_id: TextStyleId(5),
        h_align: 0,
        v_align: 0,
        extrusion: None,
    };

    let aabb = text
        .aabb_with_context(&doc.tables, &doc.strings)
        .expect("aabb_with_context");
    let ext = aabb.extent();
    // 5 chars * 12.0 fixed_height * 1.5 width_factor * 1.25 = 112.5
    assert!(
        ext[0] >= 112.0,
        "expected non-degenerate X extent from style.fixed_height, got {}",
        ext[0]
    );
    // (1.25 - (-0.35)) * 12.0 = 19.2
    assert!(
        ext[1] >= 19.0,
        "expected non-degenerate Y extent from style.fixed_height, got {}",
        ext[1]
    );
}

#[test]
fn block_insert_missing_block_fallback_covers_rotated_and_extruded_minsert() {
    let doc = Document::new();
    let insert = EntityGeometry::BlockInsert {
        block_id: BlockId(999),
        position: [10.0, 20.0, 30.0],
        scale: [1.0, 1.0, 1.0],
        rotation: core::f64::consts::FRAC_PI_4,
        rows: 3,
        cols: 4,
        row_spacing: 10.0,
        col_spacing: 20.0,
        extrusion: Some([0.0, 1.0, 0.0]),
    };

    // r_span = 2 * 10 = 20, c_span = 3 * 20 = 60 -> diagonal hypot(20, 60) = sqrt(4000) ~= 63.24555
    let expected_span = (20.0_f64).hypot(60.0);
    let aabb = insert
        .aabb_with_context(&doc.tables, &doc.strings)
        .expect("missing block fallback");

    assert!((aabb.min[0] - (10.0 - expected_span)).abs() < 1e-9);
    assert!((aabb.max[0] - (10.0 + expected_span)).abs() < 1e-9);
    assert!((aabb.min[1] - (20.0 - expected_span)).abs() < 1e-9);
    assert!((aabb.max[1] - (20.0 + expected_span)).abs() < 1e-9);
    // Non-default extrusion must expand Z by +/- span as well.
    assert!((aabb.min[2] - (30.0 - expected_span)).abs() < 1e-9);
    assert!((aabb.max[2] - (30.0 + expected_span)).abs() < 1e-9);
}
