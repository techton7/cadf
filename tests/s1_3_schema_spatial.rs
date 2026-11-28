//! Slice 1.3 failure-mode and round-trip verification tests:
//! - 7 core tables + canonical UTF-8 StringPool
//! - 12 core v0.1 entities (2D planar vs. 3D SoA split)
//! - IEEE-754 bit-exactness (`-0.0`, subnormals, large coordinates) and NaN/Inf rejection
//! - 2-Tier Hilbert spatial partitioning (10 km spanning entity -> Tier 0)
//! - Multi-tile K-way draw-order merge
//! - Packed Hilbert R-tree with LayerSummary frozen/hidden skipping

use std::collections::BTreeMap;

use cadf::{
    canonical_geometry_fingerprint, decode_tile_entities, encode_tile_entities,
    merge_visible_tiles, partition_space_entities, Aabb3, BlockDefinition, BlockId, Color,
    CommonProps, CoreTables, Entity, EntityGeometry, EntityId, Error, HatchLoop, IdGenerator,
    Layer, LayerFlags, LayerId, LayerSummary, Layout, LayoutKind, Limits, Linetype, LinetypeId,
    Metadata, PackedRTree, PartitionConfig, RTreeLeafEntry, SpaceId, SpatialTier, SpatialTile,
    StringId, StringPool, TextStyle, TextStyleId, Units, WorkBudget, ENTITY_FLAG_BY_LAYER,
    ENTITY_FLAG_VISIBLE,
};

#[test]
fn round_trip_all_seven_core_tables() {
    let mut pool = StringPool::new();
    let s_author_k = pool.intern("author").expect("intern");
    let s_author_v = pool.intern("TechtonCAD").expect("intern");
    let s_layer0 = pool.intern("0").expect("intern");
    let s_layer_wall = pool.intern("A-WALL").expect("intern");
    let s_lt_cont = pool.intern("Continuous").expect("intern");
    let s_lt_dash = pool.intern("DASHED").expect("intern");
    let s_lt_desc = pool.intern("Dashed __ __ __").expect("intern");
    let s_style_std = pool.intern("Standard").expect("intern");
    let s_font = pool.intern("txt.shx").expect("intern");
    let s_block_door = pool.intern("DOOR_900").expect("intern");
    let s_model = pool.intern("Model").expect("intern");
    let s_sheet = pool.intern("Layout1").expect("intern");

    // Verify canonical deduplication.
    assert_eq!(pool.intern("A-WALL").expect("dedup"), s_layer_wall);
    assert_eq!(pool.get(s_author_v), Some("TechtonCAD"));

    let limits = Limits::default();
    let mut budget = WorkBudget::new(limits.max_work_units);

    // 1. Strings chunk round-trip.
    let encoded_strings = pool.encode().expect("encode strings");
    let decoded_strings =
        StringPool::decode(&encoded_strings, &limits, &mut budget).expect("decode strings");
    assert_eq!(decoded_strings, pool);

    // 2. Metadata chunk round-trip.
    let mut props = BTreeMap::new();
    props.insert(s_author_k, s_author_v);
    let meta = Metadata {
        units: Units::Millimeters,
        linear_precision: 4,
        angular_precision: 2,
        default_ltscale: 1.5,
        default_text_height: 3.0,
        properties: props,
    };
    let encoded_meta = meta.encode().expect("encode metadata");
    let decoded_meta =
        Metadata::decode(&encoded_meta, &limits, &mut budget).expect("decode metadata");
    assert_eq!(decoded_meta, meta);

    // 3..7. Layer, Linetype, TextStyle, BlockDefinition, Layout round-trip.
    let tables = CoreTables {
        layers: vec![
            Layer {
                id: LayerId(0),
                name: s_layer0,
                color: Color::Index(7),
                linetype_id: LinetypeId(0),
                lineweight: -3,
                flags: LayerFlags::PLOTTABLE,
            },
            Layer {
                id: LayerId(10),
                name: s_layer_wall,
                color: Color::TrueColor {
                    r: 200,
                    g: 40,
                    b: 10,
                },
                linetype_id: LinetypeId(1),
                lineweight: 35,
                flags: LayerFlags::PLOTTABLE.union(LayerFlags::LOCKED),
            },
        ],
        linetypes: vec![
            Linetype {
                id: LinetypeId(0),
                name: s_lt_cont,
                description: s_lt_cont,
                dashes: vec![],
            },
            Linetype {
                id: LinetypeId(1),
                name: s_lt_dash,
                description: s_lt_desc,
                dashes: vec![12.7, -6.35, 0.0, -6.35],
            },
        ],
        text_styles: vec![TextStyle {
            id: TextStyleId(0),
            name: s_style_std,
            font: s_font,
            fixed_height: 0.0,
            width_factor: 1.0,
            oblique_angle: 0.0,
        }],
        blocks: vec![BlockDefinition {
            id: BlockId(1),
            name: s_block_door,
            base_point: [0.0, 0.0, 0.0],
            local_aabb: Aabb3::new([0.0, 0.0, 0.0], [900.0, 900.0, 0.0]).expect("aabb"),
            space_id: SpaceId(100),
        }],
        layouts: vec![
            Layout {
                space_id: SpaceId(0),
                name: s_model,
                kind: LayoutKind::ModelSpace,
                extents: Aabb3::new([-1000.0, -1000.0, 0.0], [1000.0, 1000.0, 500.0])
                    .expect("aabb"),
                active: true,
            },
            Layout {
                space_id: SpaceId(1),
                name: s_sheet,
                kind: LayoutKind::PaperSpace,
                extents: Aabb3::new([0.0, 0.0, 0.0], [420.0, 297.0, 0.0]).expect("aabb"),
                active: false,
            },
        ],
    };

    let encoded_tables = tables.encode().expect("encode tables");
    let decoded_tables =
        CoreTables::decode(&encoded_tables, &limits, &mut budget).expect("decode tables");
    assert_eq!(decoded_tables, tables);
}

#[test]
fn round_trip_all_twelve_core_entities_and_verify_2d_soa_overhead() {
    let mut ids = IdGenerator::new(0xCADF_0001);
    let mut props_override = CommonProps::new(ids.next_id(), 5, LayerId(2));
    props_override.color = Some(Color::TrueColor {
        r: 12,
        g: 34,
        b: 56,
    });
    props_override.linetype_id = Some(LinetypeId(3));
    props_override.lineweight = Some(25);
    props_override.ltscale = Some(2.0);
    props_override.transparency = Some(128);

    let entities = vec![
        // 1. LwPolyline (2D planar)
        Entity {
            common: props_override,
            geometry: EntityGeometry::LwPolyline {
                vertices: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
                bulges: vec![(1, 0.414_213_562_373_095_03)],
                widths: vec![(0, 0.5, 0.5)],
                closed: true,
                elevation: 12.5,
                extrusion: None,
            },
        },
        // 2. Hatch (2D planar)
        Entity {
            common: CommonProps::new(ids.next_id(), 10, LayerId(1)),
            geometry: EntityGeometry::Hatch {
                loops: vec![HatchLoop {
                    vertices: vec![[0.0, 0.0], [5.0, 0.0], [5.0, 5.0], [0.0, 5.0]],
                    bulges: vec![],
                }],
                pattern_name: StringId(0),
                solid: false,
                angle: core::f64::consts::FRAC_PI_4,
                scale: 1.0,
                elevation: 0.0,
                extrusion: Some([0.0, 1.0, 0.0]),
            },
        },
        // 3. Point
        Entity {
            common: CommonProps::new(ids.next_id(), 15, LayerId(0)),
            geometry: EntityGeometry::Point([1.0, 2.0, 3.0]),
        },
        // 4. Line
        Entity {
            common: CommonProps::new(ids.next_id(), 20, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [0.0, 0.0, 0.0],
                end: [100.0, 50.0, 25.0],
            },
        },
        // 5. Circle
        Entity {
            common: CommonProps::new(ids.next_id(), 25, LayerId(1)),
            geometry: EntityGeometry::Circle {
                center: [10.0, 20.0, 0.0],
                radius: 5.5,
                extrusion: None,
            },
        },
        // 6. Arc
        Entity {
            common: CommonProps::new(ids.next_id(), 30, LayerId(1)),
            geometry: EntityGeometry::Arc {
                center: [10.0, 20.0, 0.0],
                radius: 5.5,
                start_angle: 0.0,
                end_angle: core::f64::consts::FRAC_PI_2,
                extrusion: None,
            },
        },
        // 7. Ellipse
        Entity {
            common: CommonProps::new(ids.next_id(), 35, LayerId(2)),
            geometry: EntityGeometry::Ellipse {
                center: [0.0, 0.0, 0.0],
                major_axis: [10.0, 0.0, 0.0],
                minor_ratio: 0.5,
                start_param: 0.0,
                end_param: core::f64::consts::TAU,
                extrusion: None,
            },
        },
        // 8. Polyline3d
        Entity {
            common: CommonProps::new(ids.next_id(), 40, LayerId(2)),
            geometry: EntityGeometry::Polyline3d {
                vertices: vec![[0.0, 0.0, 0.0], [1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
                closed: false,
            },
        },
        // 9. Spline
        Entity {
            common: CommonProps::new(ids.next_id(), 45, LayerId(3)),
            geometry: EntityGeometry::Spline {
                degree: 3,
                knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                control_points: vec![
                    [0.0, 0.0, 0.0],
                    [1.0, 2.0, 0.0],
                    [3.0, 2.0, 1.0],
                    [4.0, 0.0, 0.0],
                ],
                weights: vec![1.0, 1.0, 2.0, 1.0],
                closed: false,
            },
        },
        // 10. Text
        Entity {
            common: CommonProps::new(ids.next_id(), 50, LayerId(4)),
            geometry: EntityGeometry::Text {
                position: [5.0, 6.0, 0.0],
                align_point: Some([6.0, 6.0, 0.0]),
                height: 2.5,
                rotation: 0.0,
                text: StringId(1),
                style_id: TextStyleId(0),
                h_align: 1,
                v_align: 2,
                extrusion: None,
            },
        },
        // 11. MText
        Entity {
            common: CommonProps::new(ids.next_id(), 55, LayerId(4)),
            geometry: EntityGeometry::MText {
                position: [15.0, 16.0, 0.0],
                width: 50.0,
                height: 3.0,
                rotation: 0.25,
                text: StringId(2),
                style_id: TextStyleId(0),
                attachment: 1,
                extrusion: None,
            },
        },
        // 12. BlockInsert
        Entity {
            common: CommonProps::new(ids.next_id(), 60, LayerId(5)),
            geometry: EntityGeometry::BlockInsert {
                block_id: BlockId(1),
                position: [100.0, 200.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                rotation: 1.57,
                rows: 2,
                cols: 3,
                row_spacing: 10.0,
                col_spacing: 20.0,
                extrusion: None,
            },
        },
    ];

    let limits = Limits::default();
    let mut budget = WorkBudget::new(limits.max_work_units);
    let encoded = encode_tile_entities(&entities).expect("encode 12 entities");
    let decoded = decode_tile_entities(&encoded, &limits, &mut budget).expect("decode 12 entities");
    assert_eq!(decoded, entities);

    // Verify 2D LwPolyline incurs zero Z column overhead vs 3D Polyline3d with 1000 vertices.
    let n = 1000usize;
    let lw = Entity {
        common: CommonProps::new(EntityId::new(1).expect("id"), 0, LayerId(0)),
        geometry: EntityGeometry::LwPolyline {
            vertices: (0..n).map(|i| [i as f64, (i * 2) as f64]).collect(),
            bulges: vec![],
            widths: vec![],
            closed: false,
            elevation: 5.0,
            extrusion: None,
        },
    };
    let p3d = Entity {
        common: CommonProps::new(EntityId::new(1).expect("id"), 0, LayerId(0)),
        geometry: EntityGeometry::Polyline3d {
            vertices: (0..n).map(|i| [i as f64, (i * 2) as f64, 5.0]).collect(),
            closed: false,
        },
    };
    let lw_bytes = encode_tile_entities(&[lw]).expect("encode lw");
    let p3d_bytes = encode_tile_entities(&[p3d]).expect("encode p3d");
    // 1000 vertices * 8 bytes/Z = 8000 bytes saved (minus 16 bytes for elevation + bulge/width counts).
    assert!(
        p3d_bytes.len() - lw_bytes.len() >= 7950,
        "expected ~8000 bytes saved by 2D planar SoA, got {} vs {}",
        lw_bytes.len(),
        p3d_bytes.len()
    );
}

#[test]
fn rejects_invalid_spline_degree_and_non_finite_coordinates() {
    let bad_spline_hi = Entity {
        common: CommonProps::new(EntityId::new(1).expect("id"), 0, LayerId(0)),
        geometry: EntityGeometry::Spline {
            degree: 65,
            knots: vec![0.0, 1.0],
            control_points: vec![[0.0, 0.0, 0.0]],
            weights: vec![],
            closed: false,
        },
    };
    assert!(matches!(
        encode_tile_entities(&[bad_spline_hi]),
        Err(Error::InvalidData(_))
    ));

    let bad_spline_zero = Entity {
        common: CommonProps::new(EntityId::new(2).expect("id"), 0, LayerId(0)),
        geometry: EntityGeometry::Spline {
            degree: 0,
            knots: vec![0.0, 1.0],
            control_points: vec![[0.0, 0.0, 0.0]],
            weights: vec![],
            closed: false,
        },
    };
    assert!(matches!(
        encode_tile_entities(&[bad_spline_zero]),
        Err(Error::InvalidData(_))
    ));

    for bad_val in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_pt = Entity {
            common: CommonProps::new(EntityId::new(3).expect("id"), 0, LayerId(0)),
            geometry: EntityGeometry::Point([bad_val, 0.0, 0.0]),
        };
        assert!(matches!(
            encode_tile_entities(&[bad_pt]),
            Err(Error::InvalidData(_))
        ));
    }

    // Also verify decode rejects NaN injected directly into raw wire bytes.
    let good = Entity {
        common: CommonProps::new(EntityId::new(4).expect("id"), 0, LayerId(0)),
        geometry: EntityGeometry::Point([1.0, 2.0, 3.0]),
    };
    let mut raw = encode_tile_entities(&[good]).expect("encode good");
    let target_bytes = 1.0_f64.to_le_bytes();
    let pos = raw
        .windows(8)
        .position(|w| w == target_bytes)
        .expect("find encoded 1.0 f64");
    raw[pos..pos + 8].copy_from_slice(&f64::NAN.to_le_bytes());

    let limits = Limits::default();
    let mut budget = WorkBudget::new(limits.max_work_units);
    assert!(matches!(
        decode_tile_entities(&raw, &limits, &mut budget),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn canonical_geometry_fingerprint_is_stable_and_ignores_metadata() {
    let mut e1 = Entity {
        common: CommonProps::new(EntityId::new(10).expect("id"), 1, LayerId(1)),
        geometry: EntityGeometry::Line {
            start: [0.0, 0.0, 0.0],
            end: [10.0, 20.0, 30.0],
        },
    };
    let h1 = canonical_geometry_fingerprint(&e1);

    // Changing draw_order, layer_id, or entity_id must not change geometry fingerprint.
    e1.common.draw_order = 999;
    e1.common.layer_id = LayerId(42);
    e1.common.entity_id = EntityId::new(20).expect("id");
    assert_eq!(canonical_geometry_fingerprint(&e1), h1);

    // Modifying geometry changes fingerprint.
    e1.geometry = EntityGeometry::Line {
        start: [0.0, 0.0, 0.0],
        end: [10.0, 20.0, 30.000_001],
    };
    assert_ne!(canonical_geometry_fingerprint(&e1), h1);
}

#[test]
fn ten_km_spanning_line_routes_to_tier0_without_bloating_local_tiles() {
    let mut ids = IdGenerator::new(0x1234_5678);
    let mut entities = Vec::new();

    // 400 dense 1 m local entities spread across a 100 m x 100 m grid.
    for row in 0..20 {
        for col in 0..20 {
            let x = (col * 5) as f64;
            let y = (row * 5) as f64;
            entities.push(Entity {
                common: CommonProps::new(ids.next_id(), (row * 20 + col) as u32, LayerId(1)),
                geometry: EntityGeometry::Line {
                    start: [x, y, 0.0],
                    end: [x + 1.0, y + 1.0, 0.0],
                },
            });
        }
    }

    // One 10 km spanning line.
    let spanning_id = ids.next_id();
    entities.push(Entity {
        common: CommonProps::new(spanning_id, 50, LayerId(1)),
        geometry: EntityGeometry::Line {
            start: [0.0, 0.0, 0.0],
            end: [10_000.0, 0.0, 0.0],
        },
    });

    let config = PartitionConfig {
        target_tile_entities: 25,
        ..PartitionConfig::default()
    };
    let partitioned =
        partition_space_entities(SpaceId(0), entities, &config).expect("partition space");

    // Spanning line must be in Tier 0.
    let tier0 = partitioned.oversized.expect("tier 0 must exist");
    assert_eq!(tier0.header.tier, SpatialTier::Oversized);
    assert_eq!(tier0.entities.len(), 1);
    assert_eq!(tier0.entities[0].common.entity_id, spanning_id);

    // Tier 1 tiles must NOT be bloated by the 10 km line (all max_x <= 100 m).
    assert!(partitioned.local_tiles.len() >= 16);
    for tile in &partitioned.local_tiles {
        assert_eq!(tile.header.tier, SpatialTier::LocalHilbert);
        assert!(
            tile.header.aabb.max[0] <= 105.0,
            "Tier 1 leaf MBR bloated: {:?}",
            tile.header.aabb
        );
        assert!(tile.header.aabb.diagonal() < 150.0);
    }

    // Build Packed Hilbert R-tree over Tier 1 tiles (with > 16 leaves -> multi-level tree).
    let leaf_entries: Vec<RTreeLeafEntry> = partitioned
        .local_tiles
        .iter()
        .enumerate()
        .map(|(i, tile)| RTreeLeafEntry {
            chunk_id: 1000 + i as u64,
            aabb: tile.header.aabb,
            layer_summary: tile.header.layer_summary.clone(),
        })
        .collect();
    let rtree = PackedRTree::build(&leaf_entries).expect("build rtree");

    // Verify R-tree binary round-trip.
    let limits = Limits::default();
    let mut budget = WorkBudget::new(limits.max_work_units);
    let encoded_rtree = rtree.encode().expect("encode rtree");
    let decoded_rtree =
        PackedRTree::decode(&encoded_rtree, &limits, &mut budget).expect("decode rtree");
    assert_eq!(decoded_rtree, rtree);

    // Local viewport around [0..10, 0..10] loads only a small subset of Tier 1 tiles.
    let viewport = Aabb3::new([0.0, 0.0, -1.0], [10.0, 10.0, 1.0]).expect("viewport");
    let hits = decoded_rtree
        .query_bbox(&viewport, |_| true)
        .expect("query viewport");
    assert!(!hits.is_empty());
    assert!(
        hits.len() < partitioned.local_tiles.len() / 2,
        "expected selective viewport culling, got {} of {} tiles",
        hits.len(),
        partitioned.local_tiles.len()
    );
}

#[test]
fn multi_tile_k_way_draw_order_merge_preserves_exact_order() {
    let mut ids = IdGenerator::new(0x9999);

    // Place Hatch (draw_order=10), Line (draw_order=20), and Masking LwPolyline (draw_order=30)
    // in different spatial locations so they land in distinct Tier 1 tiles.
    let hatch_id = ids.next_id();
    let line_id = ids.next_id();
    let mask_id = ids.next_id();

    let entities = vec![
        Entity {
            common: CommonProps::new(mask_id, 30, LayerId(1)),
            geometry: EntityGeometry::LwPolyline {
                vertices: vec![[100.0, 100.0], [101.0, 100.0], [101.0, 101.0]],
                bulges: vec![],
                widths: vec![],
                closed: true,
                elevation: 0.0,
                extrusion: None,
            },
        },
        Entity {
            common: CommonProps::new(hatch_id, 10, LayerId(1)),
            geometry: EntityGeometry::Hatch {
                loops: vec![HatchLoop {
                    vertices: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]],
                    bulges: vec![],
                }],
                pattern_name: StringId(0),
                solid: true,
                angle: 0.0,
                scale: 1.0,
                elevation: 0.0,
                extrusion: None,
            },
        },
        Entity {
            common: CommonProps::new(line_id, 20, LayerId(1)),
            geometry: EntityGeometry::Line {
                start: [50.0, 50.0, 0.0],
                end: [51.0, 51.0, 0.0],
            },
        },
    ];

    let config = PartitionConfig {
        target_tile_entities: 1,
        explicit_tile_extent: Some(10.0),
        ..PartitionConfig::default()
    };
    let partitioned = partition_space_entities(SpaceId(0), entities, &config).expect("partition");
    assert_eq!(partitioned.local_tiles.len(), 3);

    let tile_slices: Vec<&[Entity]> = partitioned
        .local_tiles
        .iter()
        .map(|t| t.entities.as_slice())
        .collect();
    let merged = merge_visible_tiles(&tile_slices);
    let draw_orders: Vec<u32> = merged.iter().map(|e| e.common.draw_order).collect();
    assert_eq!(draw_orders, vec![10, 20, 30]);
    assert_eq!(merged[0].common.entity_id, hatch_id);
    assert_eq!(merged[1].common.entity_id, line_id);
    assert_eq!(merged[2].common.entity_id, mask_id);
}

#[test]
fn layer_summary_skips_frozen_and_hidden_tiles_in_rtree_query() {
    let mut hidden_summary = LayerSummary::empty();
    hidden_summary.insert(LayerId(5));
    hidden_summary.insert(LayerId(300)); // overflow layer >= 256

    let mut visible_summary = LayerSummary::empty();
    visible_summary.insert(LayerId(5));
    visible_summary.insert(LayerId(7));

    let bbox = Aabb3::new([0.0, 0.0, 0.0], [10.0, 10.0, 0.0]).expect("bbox");
    let rtree = PackedRTree::build(&[
        RTreeLeafEntry {
            chunk_id: 101,
            aabb: bbox,
            layer_summary: hidden_summary,
        },
        RTreeLeafEntry {
            chunk_id: 102,
            aabb: bbox,
            layer_summary: visible_summary,
        },
    ])
    .expect("build rtree");

    // Layer 5 and Layer 300 are frozen/hidden; only Layer 7 is visible.
    let hits = rtree
        .query_bbox(&bbox, |layer_id| layer_id == LayerId(7))
        .expect("query");
    assert_eq!(hits, vec![102]);

    // When Layer 300 (overflow) is made visible, chunk 101 is returned too.
    let hits_with_overflow = rtree
        .query_bbox(&bbox, |layer_id| layer_id == LayerId(300))
        .expect("query overflow");
    assert_eq!(hits_with_overflow, vec![101]);
}

#[test]
fn rtc_origin_finite_and_world_f64_coords_round_trip_bit_exact() {
    let subnormal = f64::MIN_POSITIVE / 4.0;
    let entity = Entity {
        common: CommonProps {
            entity_id: EntityId::new(42).expect("id"),
            draw_order: 7,
            layer_id: LayerId(0),
            flags: ENTITY_FLAG_VISIBLE | ENTITY_FLAG_BY_LAYER,
            color: None,
            linetype_id: None,
            lineweight: None,
            ltscale: None,
            transparency: None,
        },
        geometry: EntityGeometry::Line {
            start: [-0.0_f64, subnormal, 500_000.123_456_789_f64],
            end: [500_000.123_456_789_f64, -0.0_f64, subnormal],
        },
    };

    let partitioned = partition_space_entities(
        SpaceId(0),
        vec![entity.clone()],
        &PartitionConfig::default(),
    )
    .expect("partition");
    assert_eq!(partitioned.local_tiles.len(), 1);
    let tile = &partitioned.local_tiles[0];

    // rtc_origin must be finite.
    assert!(tile.header.rtc_origin.iter().all(|v| v.is_finite()));

    // Full SpatialTile binary round-trip preserves exact IEEE-754 bits.
    let encoded = tile.encode().expect("encode tile");
    let limits = Limits::default();
    let mut budget = WorkBudget::new(limits.max_work_units);
    let decoded = SpatialTile::decode(&encoded, &limits, &mut budget).expect("decode tile");
    assert_eq!(decoded.header, tile.header);
    assert_eq!(decoded.entities.len(), 1);

    match (&entity.geometry, &decoded.entities[0].geometry) {
        (
            EntityGeometry::Line { start: s0, end: e0 },
            EntityGeometry::Line { start: s1, end: e1 },
        ) => {
            for i in 0..3 {
                assert_eq!(s0[i].to_bits(), s1[i].to_bits());
                assert_eq!(e0[i].to_bits(), e1[i].to_bits());
            }
        }
        _ => panic!("expected Line geometry"),
    }
}
