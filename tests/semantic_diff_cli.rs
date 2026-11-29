//! Integration tests for host-neutral semantic diff and `cadf diff --semantic` CLI (Slice S1 Section 6.2).

use std::f64::consts::TAU;
use std::process::Command;

use cadf::{
    Aabb3, BindingKind, CodecId, Color, CommonProps, CustomEntityEnvelope, Document, Entity,
    EntityGeometry, ExtensionDecl, ExtensionRecord, IdGenerator, Layer, LayerFlags, LayerId,
    Layout, LayoutKind, Linetype, LinetypeId, OnDeletePolicy, OnTargetModifyPolicy,
    SnapshotWriteOptions, SpaceId, TransformPolicy, Units, IDENTITY_TRANSFORM,
};

fn build_fixture_pair() -> (Document, Document) {
    let mut left = Document::new();
    left.metadata.units = Units::Millimeters;
    let l0 = left.strings.intern("0").unwrap();
    let lt0 = left.strings.intern("CONTINUOUS").unwrap();
    let ltd = left.strings.intern("Solid").unwrap();
    let model = left.strings.intern("Model").unwrap();
    left.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: lt0,
        description: ltd,
        dashes: Vec::new(),
    });
    left.tables.layers.push(Layer {
        id: LayerId(0),
        name: l0,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });
    left.tables.layouts.push(Layout {
        space_id: SpaceId(0),
        name: model,
        kind: LayoutKind::ModelSpace,
        extents: Aabb3::new([0.0, 0.0, 0.0], [100.0, 100.0, 0.0]).unwrap(),
        active: true,
    });

    let mut ids = IdGenerator::new(100);
    let e1 = ids.next_id();
    let e2 = ids.next_id();
    let e_ce = ids.next_id();

    left.spaces.entry(SpaceId(0)).or_default().extend([
        Entity {
            common: CommonProps::new(e1, 10, LayerId(0)),
            geometry: EntityGeometry::Arc {
                center: [5.0, 5.0, 0.0],
                radius: 2.0,
                start_angle: 0.5,
                end_angle: 1.5,
                extrusion: None,
            },
        },
        Entity {
            common: CommonProps::new(e2, 20, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [0.0, 0.0, 0.0],
                end: [10.0, 0.0, 0.0],
            },
        },
    ]);
    left.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        version_major: 1,
        version_minor: 0,
        name: "example.ext".to_string(),
    });
    left.extensions.records.push(ExtensionRecord {
        record_id: 1,
        extension_id: 1,
        binding: BindingKind::EntityAttached {
            target_id: e1,
            on_delete: OnDeletePolicy::CascadeDelete,
            target_fingerprint: 0,
            on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
        },
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![0xDE, 0xAD, 0xBE, 0xEF],
    });
    left.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: e_ce,
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(0),
        draw_order: 30,
        aabb: Aabb3::from_point([1.0, 1.0, 0.0]).unwrap(),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Rigid2D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![0xCA, 0xFE],
    });

    // Right: permuted table IDs, extrusion Some([0,0,1]), angle + 2*pi, coord + 5e-10,
    // monotonic draw_order re-index.
    let mut right = Document::new();
    right.metadata.units = Units::Millimeters;
    let r_lt0 = right.strings.intern("CONTINUOUS").unwrap();
    let r_ltd = right.strings.intern("Solid").unwrap();
    let r_l0 = right.strings.intern("0").unwrap();
    let r_model = right.strings.intern("Model").unwrap();
    right.tables.linetypes.push(Linetype {
        id: LinetypeId(7),
        name: r_lt0,
        description: r_ltd,
        dashes: Vec::new(),
    });
    right.tables.layers.push(Layer {
        id: LayerId(13),
        name: r_l0,
        color: Color::Index(7),
        linetype_id: LinetypeId(7),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });
    right.tables.layouts.push(Layout {
        space_id: SpaceId(3),
        name: r_model,
        kind: LayoutKind::ModelSpace,
        extents: Aabb3::new([0.0, 0.0, 0.0], [100.0, 100.0, 0.0]).unwrap(),
        active: true,
    });
    right.spaces.entry(SpaceId(3)).or_default().extend([
        Entity {
            common: CommonProps::new(e1, 1, LayerId(13)),
            geometry: EntityGeometry::Arc {
                center: [5.0 + 5e-10, 5.0, -0.0],
                radius: 2.0,
                start_angle: 0.5 + TAU,
                end_angle: 1.5 + TAU,
                extrusion: Some([0.0, 0.0, 1.0]),
            },
        },
        Entity {
            common: CommonProps::new(e2, 2, LayerId(13)),
            geometry: EntityGeometry::Line {
                start: [0.0, 0.0, 0.0],
                end: [10.0 - 5e-10, 0.0, 0.0],
            },
        },
    ]);
    right.extensions.extensions_used.push(ExtensionDecl {
        id: 9,
        version_major: 1,
        version_minor: 0,
        name: "example.ext".to_string(),
    });
    right.extensions.records.push(ExtensionRecord {
        record_id: 1,
        extension_id: 9,
        binding: BindingKind::EntityAttached {
            target_id: e1,
            on_delete: OnDeletePolicy::CascadeDelete,
            target_fingerprint: 0,
            on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
        },
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![0xDE, 0xAD, 0xBE, 0xEF],
    });
    right.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: e_ce,
        extension_id: 9,
        space_id: SpaceId(3),
        layer_id: LayerId(13),
        draw_order: 3,
        aabb: Aabb3::from_point([1.0, 1.0, 0.0]).unwrap(),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Rigid2D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: vec![0xCA, 0xFE],
    });

    (left, right)
}

#[test]
fn cli_diff_exact_vs_semantic_and_error_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_cadf");
    let tmp = std::env::temp_dir().join(format!("cadf_sem_cli_{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();

    let (left, right) = build_fixture_pair();
    let (bytes_l, _) = left
        .encode_to_vec(CodecId::Raw, &SnapshotWriteOptions::default())
        .unwrap();
    let (bytes_r, _) = right
        .encode_to_vec(CodecId::Raw, &SnapshotWriteOptions::default())
        .unwrap();

    let path_l = tmp.join("left.cadf");
    let path_r = tmp.join("right.cadf");
    std::fs::write(&path_l, &bytes_l).unwrap();
    std::fs::write(&path_r, &bytes_r).unwrap();

    // 1. Default bit-exact `cadf diff` MUST detect differences (exit 1).
    let out_exact = Command::new(bin)
        .args(["diff", path_l.to_str().unwrap(), path_r.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out_exact.status.code(), Some(1));

    // 2. Semantic `cadf diff --semantic --tol 1e-9` MUST pass (exit 0).
    let out_sem = Command::new(bin)
        .args([
            "diff",
            "--semantic",
            "--tol",
            "1e-9",
            path_l.to_str().unwrap(),
            path_r.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(
        out_sem.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out_sem.stdout),
        String::from_utf8_lossy(&out_sem.stderr)
    );

    // 3. Tighter tol (1e-12) MUST fail (exit 1) because perturbation is 5e-10.
    let out_tight = Command::new(bin)
        .args([
            "diff",
            "--semantic",
            "--tol=1e-12",
            path_l.to_str().unwrap(),
            path_r.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_tight.status.code(), Some(1));

    // 4. Invalid --tol values MUST exit 2.
    for bad_tol in ["-1e-9", "NaN", "inf", "not-a-number"] {
        let out_bad = Command::new(bin)
            .args([
                "diff",
                "--semantic",
                "--tol",
                bad_tol,
                path_l.to_str().unwrap(),
                path_r.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(
            out_bad.status.code(),
            Some(2),
            "expected exit 2 for --tol {bad_tol}"
        );
    }

    // 5. --tol without --semantic MUST exit 2.
    let out_no_sem = Command::new(bin)
        .args([
            "diff",
            "--tol",
            "1e-9",
            path_l.to_str().unwrap(),
            path_r.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(out_no_sem.status.code(), Some(2));

    let _ = std::fs::remove_dir_all(&tmp);
}
