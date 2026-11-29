//! Deterministic synthetic AEC benchmark and fixture generator for CADF (`cadf` + `cadf-ffi`).
//!
//! Usage:
//!   cadf_bench --generate <count> <out.cadf>
//!   cadf_bench --bench <count>

use std::env;
use std::fs;
use std::process;
use std::ptr;
use std::time::Instant;

use cadf::{
    canonical_geometry_fingerprint, diff_containers_semantic, verify_container, Aabb3, BindingKind,
    BlockDefinition, BlockId, CodecId, Color, CommonProps, CustomEntityEnvelope, Document, Entity,
    EntityGeometry, EntityId, ExtensionDecl, ExtensionRecord, HatchLoop, IdGenerator, Layer,
    LayerFlags, LayerId, Layout, LayoutKind, Limits, Linetype, LinetypeId, OnDeletePolicy,
    OnTargetModifyPolicy, RefKind, RefStrength, SemanticDiffOptions, SliceSource,
    SnapshotWriteOptions, SpaceId, TextStyle, TextStyleId, TransformPolicy, TypedRef, Units,
    ENTITY_FLAG_BY_LAYER, ENTITY_FLAG_VISIBLE, IDENTITY_TRANSFORM,
};
use cadf_ffi::{
    cadf_doc_free, cadf_doc_open_buffer, cadf_doc_read_space_begin, cadf_read_batch_free,
    cadf_space_reader_free, cadf_space_reader_next_batch, CadfDoc, CadfReadBatchView,
    CadfSpaceReader, CadfStatus,
};

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        let bits = self.next_u64() >> 11;
        (bits as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    fn range_f64(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }

    fn range_usize(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }
}

fn tilted_normal(rng: &mut SplitMix64) -> [f64; 3] {
    let nx = rng.range_f64(-0.35, 0.35);
    let ny = rng.range_f64(-0.35, 0.35);
    let nz = rng.range_f64(0.7, 1.0);
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    [nx / len, ny / len, nz / len]
}

fn make_common(
    ids: &mut IdGenerator,
    draw_order: u32,
    layer_id: LayerId,
    rng: &mut SplitMix64,
) -> CommonProps {
    let mut cp = CommonProps::new(ids.next_id(), draw_order, layer_id);
    cp.flags = ENTITY_FLAG_VISIBLE | ENTITY_FLAG_BY_LAYER;
    let r = rng.range_usize(20);
    if r == 0 {
        cp.color = Some(Color::TrueColor {
            r: (rng.next_u64() & 0xFF) as u8,
            g: ((rng.next_u64() >> 8) & 0xFF) as u8,
            b: ((rng.next_u64() >> 16) & 0xFF) as u8,
        });
    } else if r == 1 {
        cp.color = Some(Color::Index((1 + rng.range_usize(250)) as u8));
    }
    if rng.range_usize(10) == 0 {
        cp.linetype_id = Some(LinetypeId((1 + rng.range_usize(3)) as u32));
    }
    if rng.range_usize(12) == 0 {
        cp.lineweight = Some(25);
    }
    cp
}

fn generate_synthetic_doc(entity_count: usize) -> Result<Document, String> {
    let mut rng = SplitMix64::new(0xCADF_0003_2026_1130);
    let mut ids = IdGenerator::new(0x1000_2026_0001);
    let mut doc = Document::new();
    doc.metadata.units = Units::Millimeters;

    // Linetypes
    let lt_specs: &[(&str, &str, &[f64])] = &[
        ("Continuous", "Solid line", &[]),
        ("DASHED", "Dashed __ __", &[12.0, -6.0]),
        ("CENTER", "Center ____ _ ____", &[24.0, -4.0, 4.0, -4.0]),
        ("HIDDEN", "Hidden _ _ _", &[6.0, -3.0]),
    ];
    for (i, &(name, desc, dashes)) in lt_specs.iter().enumerate() {
        let name_id = doc.strings.intern(name).map_err(|e| e.to_string())?;
        let desc_id = doc.strings.intern(desc).map_err(|e| e.to_string())?;
        doc.tables.linetypes.push(Linetype {
            id: LinetypeId(i as u32),
            name: name_id,
            description: desc_id,
            dashes: dashes.to_vec(),
        });
    }

    // Text styles
    let style_specs: &[(&str, &str, f64, f64)] = &[
        ("Standard", "txt.shx", 0.0, 1.0),
        ("KoreanSans", "malgun.ttf", 0.0, 0.95),
        ("Annotative", "arial.ttf", 2.5, 1.0),
    ];
    for (i, &(name, font, fh, wf)) in style_specs.iter().enumerate() {
        let name_id = doc.strings.intern(name).map_err(|e| e.to_string())?;
        let font_id = doc.strings.intern(font).map_err(|e| e.to_string())?;
        doc.tables.text_styles.push(TextStyle {
            id: TextStyleId(i as u32),
            name: name_id,
            font: font_id,
            fixed_height: fh,
            width_factor: wf,
            oblique_angle: 0.0,
        });
    }

    // 200 Layers
    for i in 0..200u32 {
        let lname = if i == 0 {
            "0".to_string()
        } else {
            format!("A-AEC-{i:03}")
        };
        let name_id = doc.strings.intern(&lname).map_err(|e| e.to_string())?;
        let color = Color::Index(((i % 250) + 1) as u8);
        doc.tables.layers.push(Layer {
            id: LayerId(i),
            name: name_id,
            color,
            linetype_id: LinetypeId(i % 4),
            lineweight: 25,
            flags: LayerFlags::PLOTTABLE,
        });
    }

    // Intern common strings
    let solid_pat = doc.strings.intern("SOLID").map_err(|e| e.to_string())?;
    let ansi31_pat = doc.strings.intern("ANSI31").map_err(|e| e.to_string())?;
    let utf8_samples = [
        "평면도 1층 - Room A-101",
        "구조 기둥 C1 (400x400) 철근콘크리트",
        "東京・서울・CADF 寸法 2500mm",
        "MEP DUCT SUPPLY 600x300 Ø250",
        "단면도 Section B-B' Scale 1:50",
        "消防設備・防火区画 Zone-04",
    ];
    let mut sample_str_ids = Vec::with_capacity(utf8_samples.len());
    for s in &utf8_samples {
        sample_str_ids.push(doc.strings.intern(s).map_err(|e| e.to_string())?);
    }

    // Layouts: ModelSpace (SpaceId 0) + 1 PaperSpace (SpaceId 1)
    let model_name = doc.strings.intern("Model").map_err(|e| e.to_string())?;
    let paper_name = doc.strings.intern("Layout1").map_err(|e| e.to_string())?;
    doc.tables.layouts.push(Layout {
        space_id: SpaceId(0),
        name: model_name,
        kind: LayoutKind::ModelSpace,
        extents: Aabb3::new([0.0, 0.0, 0.0], [100_000.0, 100_000.0, 10_000.0])
            .map_err(|e| e.to_string())?,
        active: true,
    });
    doc.tables.layouts.push(Layout {
        space_id: SpaceId(1),
        name: paper_name,
        kind: LayoutKind::PaperSpace,
        extents: Aabb3::new([0.0, 0.0, 0.0], [841.0, 594.0, 0.0]).map_err(|e| e.to_string())?,
        active: false,
    });

    // 50 nested blocks (depth-3: 1..=20 leaf, 21..=35 depth-2, 36..=50 depth-3)
    for b in 1..=50u32 {
        let space_id = SpaceId(b + 1);
        let bname = doc
            .strings
            .intern(&format!("BLK_AEC_{b:02}"))
            .map_err(|e| e.to_string())?;
        doc.tables.blocks.push(BlockDefinition {
            id: BlockId(b),
            name: bname,
            base_point: [0.0, 0.0, 0.0],
            local_aabb: Aabb3::new([-10.0, -10.0, 0.0], [10.0, 10.0, 0.0])
                .map_err(|e| e.to_string())?,
            space_id,
        });
        let ents = doc.spaces.entry(space_id).or_default();
        let mut order = 0u32;
        ents.push(Entity {
            common: CommonProps::new(ids.next_id(), order, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [-5.0, -5.0, 0.0],
                end: [5.0, 5.0, 0.0],
            },
        });
        order += 1;
        ents.push(Entity {
            common: CommonProps::new(ids.next_id(), order, LayerId(0)),
            geometry: EntityGeometry::Circle {
                center: [0.0, 0.0, 0.0],
                radius: 4.0,
                extrusion: None,
            },
        });
        order += 1;
        if b > 20 && b <= 35 {
            let child_blk = BlockId(((b - 21) % 20) + 1);
            ents.push(Entity {
                common: CommonProps::new(ids.next_id(), order, LayerId(0)),
                geometry: EntityGeometry::BlockInsert {
                    block_id: child_blk,
                    position: [2.5, 0.0, 0.0],
                    scale: [0.5, 0.5, 1.0],
                    rotation: 0.25,
                    rows: 1,
                    cols: 1,
                    row_spacing: 0.0,
                    col_spacing: 0.0,
                    extrusion: None,
                },
            });
        } else if b > 35 {
            let child_blk = BlockId(21 + ((b - 36) % 15));
            ents.push(Entity {
                common: CommonProps::new(ids.next_id(), order, LayerId(0)),
                geometry: EntityGeometry::BlockInsert {
                    block_id: child_blk,
                    position: [0.0, 2.5, 0.0],
                    scale: [0.75, 0.75, 1.0],
                    rotation: 0.5,
                    rows: 1,
                    cols: 1,
                    row_spacing: 0.0,
                    col_spacing: 0.0,
                    extrusion: None,
                },
            });
        }
    }

    // PaperSpace titleblock entities (20 entities in SpaceId 1)
    {
        let ps = doc.spaces.entry(SpaceId(1)).or_default();
        ps.push(Entity {
            common: CommonProps::new(ids.next_id(), 0, LayerId(0)),
            geometry: EntityGeometry::LwPolyline {
                vertices: vec![[0.0, 0.0], [841.0, 0.0], [841.0, 594.0], [0.0, 594.0]],
                bulges: Vec::new(),
                widths: Vec::new(),
                closed: true,
                elevation: 0.0,
                extrusion: None,
            },
        });
        for k in 1..20u32 {
            let y = f64::from(k) * 20.0;
            let geom = if k % 3 == 0 {
                EntityGeometry::Text {
                    position: [620.0, y, 0.0],
                    align_point: None,
                    height: 3.5,
                    rotation: 0.0,
                    text: sample_str_ids[(k as usize) % sample_str_ids.len()],
                    style_id: TextStyleId(1),
                    h_align: 0,
                    v_align: 0,
                    extrusion: None,
                }
            } else {
                EntityGeometry::Line {
                    start: [600.0, y, 0.0],
                    end: [835.0, y, 0.0],
                }
            };
            ps.push(Entity {
                common: CommonProps::new(ids.next_id(), k, LayerId(k % 10)),
                geometry: geom,
            });
        }
    }

    // ModelSpace entities (`entity_count`)
    let mut ms = Vec::with_capacity(entity_count);
    let grid_span = ((entity_count as f64).sqrt() * 25.0).max(1000.0);

    for i in 0..entity_count {
        let layer_id = LayerId((rng.next_u64() % 200) as u32);
        let cp = make_common(&mut ids, i as u32, layer_id, &mut rng);
        let bx = rng.range_f64(0.0, grid_span);
        let by = rng.range_f64(0.0, grid_span);
        let bz = rng.range_f64(-50.0, 50.0);
        let ext = if rng.range_usize(20) == 0 {
            Some(tilted_normal(&mut rng))
        } else {
            None
        };

        let bucket = i % 100;
        let geometry = if bucket < 35 {
            // 35% Line
            let dx = rng.range_f64(-40.0, 40.0);
            let dy = rng.range_f64(-40.0, 40.0);
            EntityGeometry::Line {
                start: [bx, by, bz],
                end: [bx + dx, by + dy, bz],
            }
        } else if bucket < 60 {
            // 25% LwPolyline (4-12 verts, 15% w/ bulges/widths)
            let nverts = 4 + rng.range_usize(9);
            let mut vertices = Vec::with_capacity(nverts);
            let mut cx = bx;
            let mut cy = by;
            for _ in 0..nverts {
                vertices.push([cx, cy]);
                cx += rng.range_f64(-15.0, 15.0);
                cy += rng.range_f64(-15.0, 15.0);
            }
            let with_bw = rng.range_usize(100) < 15;
            let bulges = if with_bw {
                vec![(0u32, 0.25), ((nverts / 2) as u32, -0.15)]
            } else {
                Vec::new()
            };
            let widths = if with_bw {
                vec![(0u32, 0.5, 0.5), (1u32, 0.5, 1.0)]
            } else {
                Vec::new()
            };
            EntityGeometry::LwPolyline {
                vertices,
                bulges,
                widths,
                closed: (i % 2) == 0,
                elevation: bz,
                extrusion: ext,
            }
        } else if bucket < 70 {
            // 10% Circle / Arc
            let radius = rng.range_f64(1.0, 25.0);
            if bucket < 65 {
                EntityGeometry::Circle {
                    center: [bx, by, bz],
                    radius,
                    extrusion: ext,
                }
            } else {
                EntityGeometry::Arc {
                    center: [bx, by, bz],
                    radius,
                    start_angle: 0.25,
                    end_angle: 2.75,
                    extrusion: ext,
                }
            }
        } else if bucket < 75 {
            // 5% Ellipse / Spline / Polyline3d
            match bucket % 3 {
                0 => EntityGeometry::Ellipse {
                    center: [bx, by, bz],
                    major_axis: [12.0, 0.0, 0.0],
                    minor_ratio: 0.5,
                    start_param: 0.0,
                    end_param: core::f64::consts::TAU,
                    extrusion: None,
                },
                1 => EntityGeometry::Spline {
                    degree: 3,
                    knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                    control_points: vec![
                        [bx, by, bz],
                        [bx + 5.0, by + 10.0, bz],
                        [bx + 15.0, by - 5.0, bz + 2.0],
                        [bx + 20.0, by + 5.0, bz],
                    ],
                    weights: Vec::new(),
                    closed: false,
                },
                _ => EntityGeometry::Polyline3d {
                    vertices: vec![
                        [bx, by, bz],
                        [bx + 8.0, by + 4.0, bz + 3.0],
                        [bx + 16.0, by - 2.0, bz + 6.0],
                        [bx + 24.0, by + 6.0, bz],
                    ],
                    closed: false,
                },
            }
        } else if bucket < 85 {
            // 10% Text / MText (UTF-8 + Korean/CJK)
            let txt = sample_str_ids[i % sample_str_ids.len()];
            let style_id = TextStyleId((i % 3) as u32);
            if bucket < 80 {
                EntityGeometry::Text {
                    position: [bx, by, bz],
                    align_point: None,
                    height: 2.5,
                    rotation: rng.range_f64(0.0, 1.5),
                    text: txt,
                    style_id,
                    h_align: 0,
                    v_align: 0,
                    extrusion: ext,
                }
            } else {
                EntityGeometry::MText {
                    position: [bx, by, bz],
                    width: 45.0,
                    height: 3.0,
                    rotation: 0.0,
                    text: txt,
                    style_id,
                    attachment: 1,
                    extrusion: ext,
                }
            }
        } else if bucket < 90 {
            // 5% Hatch (70% SOLID, 30% ANSI31)
            let solid = rng.range_usize(100) < 70;
            let sz = rng.range_f64(5.0, 20.0);
            EntityGeometry::Hatch {
                loops: vec![HatchLoop {
                    vertices: vec![[bx, by], [bx + sz, by], [bx + sz, by + sz], [bx, by + sz]],
                    bulges: Vec::new(),
                }],
                pattern_name: if solid { solid_pat } else { ansi31_pat },
                solid,
                angle: if solid {
                    0.0
                } else {
                    core::f64::consts::FRAC_PI_4
                },
                scale: 1.0,
                elevation: bz,
                extrusion: ext,
            }
        } else {
            // 10% BlockInsert / MINSERT (50 nested blocks depth-3)
            let block_id = BlockId(1 + (rng.next_u64() % 50) as u32);
            let is_minsert = rng.range_usize(100) < 15;
            EntityGeometry::BlockInsert {
                block_id,
                position: [bx, by, bz],
                scale: [1.0, 1.0, 1.0],
                rotation: rng.range_f64(0.0, core::f64::consts::TAU),
                rows: if is_minsert { 2 } else { 1 },
                cols: if is_minsert { 2 } else { 1 },
                row_spacing: if is_minsert { 25.0 } else { 0.0 },
                col_spacing: if is_minsert { 25.0 } else { 0.0 },
                extrusion: ext,
            }
        };

        ms.push(Entity {
            common: cp,
            geometry,
        });
    }

    // 1 ExtensionDecl + 200 ExtensionRecords + 1 CustomEntityEnvelope + 1 Blob
    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        version_major: 1,
        version_minor: 0,
        name: "com.techton7.bim-meta".to_string(),
    });

    let blob_id = 0xB10B_0001u64;
    let mut blob_bytes = Vec::with_capacity(4096);
    for _ in 0..512 {
        blob_bytes.extend_from_slice(&rng.next_u64().to_le_bytes());
    }
    doc.blobs.insert(blob_id, blob_bytes);

    let ext_targets: Vec<&Entity> = ms
        .iter()
        .filter(|e| matches!(e.geometry, EntityGeometry::Line { .. }))
        .take(200)
        .collect();
    for (idx, ent) in ext_targets.into_iter().enumerate() {
        let fp = canonical_geometry_fingerprint(ent);
        let refs = if idx == 0 {
            vec![TypedRef {
                kind: RefKind::BlobHash,
                strength: RefStrength::Hard,
                target_id: blob_id,
            }]
        } else {
            Vec::new()
        };
        doc.extensions.records.push(ExtensionRecord {
            record_id: (idx as u64) + 1,
            extension_id: 1,
            flags: 0,
            binding: BindingKind::EntityAttached {
                target_id: ent.common.entity_id,
                on_delete: OnDeletePolicy::CascadeDelete,
                target_fingerprint: fp,
                on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
            },
            refs,
            payload_bytes: format!("{{\"ifc_guid\":\"AEC-{idx:04}\"}}").into_bytes(),
        });
    }

    doc.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: ids.next_id(),
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(1),
        draw_order: entity_count as u32,
        flags: 0,
        transform_policy: TransformPolicy::Rigid2D,
        aabb: Aabb3::new([0.0, 0.0, 0.0], [50.0, 50.0, 10.0]).map_err(|e| e.to_string())?,
        envelope_transform: IDENTITY_TRANSFORM,
        proxy_geometry_ref: None,
        refs: vec![TypedRef {
            kind: RefKind::BlobHash,
            strength: RefStrength::Hard,
            target_id: blob_id,
        }],
        payload_bytes: b"BIM_WALL_ENVELOPE_V1".to_vec(),
    });

    // Ensure entity IDs are strictly valid.
    let _ = EntityId::new(1).map_err(|e| e.to_string())?;
    doc.spaces.insert(SpaceId(0), ms);
    Ok(doc)
}

fn drain_all_spaces_ffi(bytes: &[u8], space_ids: &[u32]) -> Result<(f64, usize), String> {
    let mut doc: *mut CadfDoc = ptr::null_mut();
    // SAFETY: `bytes` is a valid slice and `out_doc` is a valid stack slot.
    let st = unsafe { cadf_doc_open_buffer(bytes.as_ptr(), bytes.len(), ptr::null(), &mut doc) };
    if st != CadfStatus::CadfOk || doc.is_null() {
        return Err(format!("cadf_doc_open_buffer failed: {st:?}"));
    }

    let t0 = Instant::now();
    let mut total_drained = 0usize;

    for &sid in space_ids {
        let mut reader: *mut CadfSpaceReader = ptr::null_mut();
        // SAFETY: `doc` is valid and non-null.
        let st = unsafe { cadf_doc_read_space_begin(doc, sid, 16384, &mut reader) };
        if st != CadfStatus::CadfOk || reader.is_null() {
            // SAFETY: freeing owned handle.
            unsafe { cadf_doc_free(doc) };
            return Err(format!("cadf_doc_read_space_begin({sid}) failed: {st:?}"));
        }

        loop {
            let mut batch: *mut CadfReadBatchView = ptr::null_mut();
            // SAFETY: `reader` is valid and non-null.
            let st = unsafe { cadf_space_reader_next_batch(reader, &mut batch) };
            if st != CadfStatus::CadfOk {
                // SAFETY: freeing owned handles.
                unsafe {
                    cadf_space_reader_free(reader);
                    cadf_doc_free(doc);
                }
                return Err(format!("cadf_space_reader_next_batch failed: {st:?}"));
            }
            if batch.is_null() {
                break;
            }
            // SAFETY: `batch` is valid and non-null until freed below.
            let count = unsafe { (*batch).total_count };
            total_drained += count;
            // SAFETY: freeing owned batch.
            unsafe { cadf_read_batch_free(batch) };
        }

        // SAFETY: freeing owned reader.
        unsafe { cadf_space_reader_free(reader) };
    }

    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    // SAFETY: freeing owned doc.
    unsafe { cadf_doc_free(doc) };
    Ok((elapsed_ms, total_drained))
}

fn run_generate(count: usize, out_path: &str) -> Result<(), String> {
    let doc = generate_synthetic_doc(count)?;
    let (bytes, _stats) = doc
        .encode_to_vec(
            CodecId::ByteStreamSplitLz4,
            &SnapshotWriteOptions::default(),
        )
        .map_err(|e| format!("encode_to_vec failed: {e}"))?;
    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    if !report.ok || !report.issues.is_empty() {
        return Err(format!(
            "verify_container failed: ok={} issues={}",
            report.ok,
            report.issues.len()
        ));
    }
    fs::write(out_path, &bytes).map_err(|e| format!("failed to write {out_path}: {e}"))?;
    println!(
        "Generated {out_path} ({count} ModelSpace entities, {} bytes, verify_issues=0)",
        bytes.len()
    );
    Ok(())
}

fn run_bench(count: usize) -> Result<(), String> {
    let doc = generate_synthetic_doc(count)?;
    let space_ids: Vec<u32> = doc.spaces.keys().map(|s| s.0).collect();

    let t_enc = Instant::now();
    let (bytes, _stats) = doc
        .encode_to_vec(
            CodecId::ByteStreamSplitLz4,
            &SnapshotWriteOptions::default(),
        )
        .map_err(|e| format!("encode_to_vec failed: {e}"))?;
    let encode_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    if !report.ok || !report.issues.is_empty() {
        return Err(format!(
            "verify_container failed: ok={} issues={:?}",
            report.ok, report.issues
        ));
    }

    let t_open = Instant::now();
    let reopened = Document::open(SliceSource::new(&bytes), Limits::default(), &[])
        .map_err(|e| format!("Document::open failed: {e}"))?;
    let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;

    let (reencoded, _) = reopened
        .encode_to_vec(
            CodecId::ByteStreamSplitLz4,
            &SnapshotWriteOptions::default(),
        )
        .map_err(|e| format!("re-encode failed: {e}"))?;
    let diff = diff_containers_semantic(
        &bytes,
        &reencoded,
        &Limits::default(),
        &SemanticDiffOptions {
            tol: 1e-9,
            ..Default::default()
        },
    )
    .map_err(|e| format!("diff_containers_semantic failed: {e}"))?;
    if !diff.entries.is_empty() {
        return Err(format!(
            "semantic diff failed: diffs={}",
            diff.entries.len()
        ));
    }

    let (ffi_drain_ms, drained_entities) = drain_all_spaces_ffi(&bytes, &space_ids)?;

    println!(
        "cadf_bench ({count} ModelSpace entities, {} bytes): encode={encode_ms:.2} ms, open={open_ms:.2} ms, ffi_drain={ffi_drain_ms:.2} ms, drained={drained_entities}, verify_issues=0, semantic_diffs=0",
        bytes.len()
    );
    println!(
        "{{\"count\":{count},\"bytes\":{},\"encode_ms\":{encode_ms:.2},\"open_ms\":{open_ms:.2},\"ffi_drain_ms\":{ffi_drain_ms:.2},\"drained_entities\":{drained_entities},\"verify_issues\":0,\"semantic_diffs\":0}}",
        bytes.len()
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let res = match args.get(1).map(String::as_str) {
        Some("--generate") => match (args.get(2), args.get(3)) {
            (Some(cnt_s), Some(out_path)) => match cnt_s.parse::<usize>() {
                Ok(cnt) => run_generate(cnt, out_path),
                Err(e) => Err(format!("invalid count '{cnt_s}': {e}")),
            },
            _ => Err("usage: cadf_bench --generate <count> <out.cadf>".to_string()),
        },
        Some("--bench") => match args.get(2) {
            Some(cnt_s) => match cnt_s.parse::<usize>() {
                Ok(cnt) => run_bench(cnt),
                Err(e) => Err(format!("invalid count '{cnt_s}': {e}")),
            },
            _ => Err("usage: cadf_bench --bench <count>".to_string()),
        },
        _ => Err(
            "usage:\n  cadf_bench --generate <count> <out.cadf>\n  cadf_bench --bench <count>"
                .to_string(),
        ),
    };

    if let Err(err) = res {
        eprintln!("error: {err}");
        process::exit(1);
    }
}
