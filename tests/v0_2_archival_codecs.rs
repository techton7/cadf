//! CADF v0.2 optional archival codecs (`codec_id = 2` Pcodec, `codec_id = 3` Zstd)
//! conformance, bit-exactness, decompression bomb guards, cross-interop, and benchmark tests.

#[cfg(any(
    feature = "codec-pco",
    feature = "codec-zstd",
    all(feature = "codec-zstd-native", not(target_arch = "wasm32"))
))]
use cadf::{
    decode_chunk_payload, encode_chunk_payload, verify_container, CodecId, Color, CommonProps,
    Document, Entity, EntityGeometry, Error, IdGenerator, Layer, LayerFlags, LayerId, Limits,
    Linetype, LinetypeId, SliceSource, SnapshotWriteOptions, SpaceId, TextStyle, TextStyleId,
    WorkBudget,
};

#[cfg(any(
    feature = "codec-pco",
    feature = "codec-zstd",
    all(feature = "codec-zstd-native", not(target_arch = "wasm32"))
))]
fn build_realistic_cad_document(entity_count: usize) -> Document {
    let mut doc = Document::new();
    let layer0_name = doc.strings.intern("0").expect("intern layer 0");
    let layer_civil = doc.strings.intern("C-ROAD-CNTR").expect("intern civil");
    let layer_anno = doc.strings.intern("A-ANNO-TEXT").expect("intern anno");
    let lt_name = doc.strings.intern("CONTINUOUS").expect("intern lt");
    let lt_desc = doc.strings.intern("Solid line").expect("intern lt desc");
    let style_name = doc.strings.intern("STANDARD").expect("intern style");
    let font_name = doc.strings.intern("txt.shx").expect("intern font");

    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: lt_name,
        description: lt_desc,
        dashes: Vec::new(),
    });
    doc.tables.text_styles.push(TextStyle {
        id: TextStyleId(0),
        name: style_name,
        font: font_name,
        fixed_height: 0.0,
        width_factor: 1.0,
        oblique_angle: 0.0,
    });
    for (id, name, color) in [
        (0u32, layer0_name, Color::Index(7)),
        (1u32, layer_civil, Color::Index(3)),
        (2u32, layer_anno, Color::Index(2)),
    ] {
        doc.tables.layers.push(Layer {
            id: LayerId(id),
            name,
            color,
            linetype_id: LinetypeId(0),
            lineweight: 25,
            flags: LayerFlags::PLOTTABLE,
        });
    }

    let mut ids = IdGenerator::new(1);
    let cos_a = 0.866_025_403_784_438_7_f64;
    let sin_a = 0.499_999_999_999_999_94_f64;
    let base_x = 500_000.123_456_789_f64;
    let base_y = 4_200_000.987_654_321_f64;

    let space = doc.spaces.entry(SpaceId(0)).or_default();
    for i in 0..entity_count {
        let idx = i as f64;
        let ox = base_x + (i % 64) as f64 * 12.5;
        let oy = base_y + (i / 64) as f64 * 12.5;
        let kind = i % 4;
        let entity = match kind {
            0 => {
                // 2D rotated civil LwPolyline with 12 vertices
                let mut vertices = Vec::with_capacity(12);
                for v in 0..12u32 {
                    let lx = f64::from(v) * 0.75;
                    let ly = f64::from(v) * 0.25 + (idx * 0.001);
                    let rx = ox + (lx * cos_a - ly * sin_a);
                    let ry = oy + (lx * sin_a + ly * cos_a);
                    vertices.push([rx, ry]);
                }
                Entity {
                    common: CommonProps::new(ids.next_id(), i as u32, LayerId(1)),
                    geometry: EntityGeometry::LwPolyline {
                        vertices,
                        bulges: Vec::new(),
                        widths: Vec::new(),
                        closed: false,
                        elevation: 102.5,
                        extrusion: None,
                    },
                }
            }
            1 => {
                // 3D Line
                Entity {
                    common: CommonProps::new(ids.next_id(), i as u32, LayerId(0)),
                    geometry: EntityGeometry::Line {
                        start: [ox, oy, 10.0 + idx * 0.01],
                        end: [ox + 8.5 * cos_a, oy + 8.5 * sin_a, 10.5 + idx * 0.01],
                    },
                }
            }
            2 => {
                // Arc
                Entity {
                    common: CommonProps::new(ids.next_id(), i as u32, LayerId(1)),
                    geometry: EntityGeometry::Arc {
                        center: [ox + 2.0, oy + 3.0, 0.0],
                        radius: 4.25,
                        start_angle: 0.25,
                        end_angle: 1.75,
                        extrusion: None,
                    },
                }
            }
            _ => {
                // Text annotation (populates StringPool with realistic repeating CAD labels)
                let label = format!(
                    "STA {:03}+{:02}.00 EL={:.2}m ROADWAY-ALIGNMENT-SECTION-A",
                    i / 20,
                    i % 20,
                    100.0 + (i % 50) as f64 * 0.25
                );
                let sid = doc.strings.intern(&label).expect("intern label");
                Entity {
                    common: CommonProps::new(ids.next_id(), i as u32, LayerId(2)),
                    geometry: EntityGeometry::Text {
                        position: [ox + 1.0, oy + 1.0, 0.0],
                        align_point: None,
                        height: 0.35,
                        rotation: 0.523_598_775_598_298_8,
                        text: sid,
                        style_id: TextStyleId(0),
                        h_align: 0,
                        v_align: 0,
                        extrusion: None,
                    },
                }
            }
        };
        space.push(entity);
    }

    // Add a realistic repetitive JSON/XML-style extension blob payload for Zstd testing.
    let mut blob = Vec::new();
    for i in 0..256u32 {
        let line = format!(
            "{{\"station\":{i},\"layer\":\"C-ROAD-CNTR\",\"material\":\"ASPHALT_GRADE_A\",\"slope\":0.0200,\"width\":3.65}}\n"
        );
        blob.extend_from_slice(line.as_bytes());
    }
    doc.blobs.insert(1, blob);

    doc
}

#[cfg(feature = "codec-pco")]
#[test]
fn pcodec_f64_bit_exactness_and_all_typed_modes() {
    use cadf::{encode_pco_typed, PcoDtype};

    let mut coords: Vec<f64> = vec![
        -0.0_f64,
        0.0_f64,
        f64::from_bits(1),                     // smallest positive subnormal
        f64::from_bits(0x8000_0000_0000_0001), // smallest negative subnormal
        f64::from_bits(0x000f_ffff_ffff_ffff), // largest subnormal
        500_000.123_456_789_f64,
        -500_000.123_456_789_f64,
        f64::MIN_POSITIVE,
        f64::MAX,
        f64::MIN,
    ];
    let cos_a = 0.866_025_403_784_438_7_f64;
    let sin_a = 0.499_999_999_999_999_94_f64;
    for i in 0..512u32 {
        let x = 500_000.123_456_789_f64 + f64::from(i) * 0.314_159_265_358_979_3_f64;
        let y = 4_200_000.987_654_321_f64 - f64::from(i) * 0.271_828_182_845_904_5_f64;
        coords.push(x * cos_a - y * sin_a);
        coords.push(x * sin_a + y * cos_a);
    }

    let mut raw_f64 = Vec::with_capacity(coords.len() * 8);
    for &v in &coords {
        raw_f64.extend_from_slice(&v.to_le_bytes());
    }

    // Auto-select F64 mode via split_width == 8
    let encoded = encode_chunk_payload(CodecId::Pcodec, &raw_f64, 8).expect("encode pco f64");
    assert_eq!(encoded[0], PcoDtype::F64.to_u8());
    assert!(encoded.len() < raw_f64.len());

    let limits = Limits::default();
    let mut work = WorkBudget::new(limits.max_work_units);
    let decoded = decode_chunk_payload(
        CodecId::Pcodec,
        &encoded,
        raw_f64.len() as u64,
        &limits,
        &mut work,
    )
    .expect("decode pco f64");
    assert_eq!(decoded.len(), raw_f64.len());
    let (chunks, rem) = decoded.as_chunks::<8>();
    assert!(rem.is_empty());
    for (i, &arr) in chunks.iter().enumerate() {
        assert_eq!(
            f64::from_le_bytes(arr).to_bits(),
            coords[i].to_bits(),
            "f64 bit mismatch at index {i}"
        );
    }

    // Exercise remaining PcoDtype variants explicitly
    let u64_bytes: Vec<u8> = (0u64..128)
        .flat_map(|v| (1_000_000 + v * 7).to_le_bytes())
        .collect();
    let u32_bytes: Vec<u8> = (0u32..128)
        .flat_map(|v| (500 + v * 3).to_le_bytes())
        .collect();
    let i64_bytes: Vec<u8> = (-64i64..64)
        .flat_map(|v| (v * 1024).to_le_bytes())
        .collect();
    let f32_bytes: Vec<u8> = (0u32..128)
        .flat_map(|v| (v as f32 * 0.125 - 4.0).to_le_bytes())
        .collect();
    let u8_bytes: Vec<u8> = (0u8..=255).collect();

    for (dtype, raw) in [
        (PcoDtype::RawFallback, b"unaligned-text-payload".as_slice()),
        (PcoDtype::U64, u64_bytes.as_slice()),
        (PcoDtype::U32, u32_bytes.as_slice()),
        (PcoDtype::I64, i64_bytes.as_slice()),
        (PcoDtype::F32, f32_bytes.as_slice()),
        (PcoDtype::U8, u8_bytes.as_slice()),
        (PcoDtype::F64, [].as_slice()),
    ] {
        let enc = encode_pco_typed(dtype, raw).expect("encode typed pco");
        assert_eq!(enc[0], dtype.to_u8());
        let dec = decode_chunk_payload(CodecId::Pcodec, &enc, raw.len() as u64, &limits, &mut work)
            .expect("decode typed pco");
        assert_eq!(dec, raw);
    }
}

#[cfg(feature = "codec-pco")]
#[test]
fn pcodec_document_roundtrip_and_spatial_tile_soa_mode() {
    use cadf::{ChunkKind, ContainerReader, PcoDtype};

    let doc = build_realistic_cad_document(400);
    let (bytes, _stats) = doc
        .encode_to_vec(CodecId::Pcodec, &SnapshotWriteOptions::default())
        .expect("encode document with Pcodec");

    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    assert!(report.ok, "verify_container issues: {:?}", report.issues);
    assert!(report.issues.is_empty());

    // Confirm spatial tile chunks were encoded using 0x10 (SpatialTileSoA)
    let reader =
        ContainerReader::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("open");
    let mut saw_spatial_tile = false;
    for entry in &reader.toc().chunks {
        if entry.kind == ChunkKind::SpatialTile {
            saw_spatial_tile = true;
            assert_eq!(entry.codec_id, CodecId::Pcodec);
            let start = entry.offset as usize;
            let end = start + entry.compressed_len as usize;
            assert_eq!(bytes[start], PcoDtype::SpatialTileSoA.to_u8());
            assert!(entry.compressed_len < entry.uncompressed_len);
            assert!(end <= bytes.len());
        }
    }
    assert!(saw_spatial_tile);

    let reopened =
        Document::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("reopen doc");
    assert_eq!(reopened, doc);
}

#[cfg(feature = "codec-pco")]
#[test]
fn pcodec_decompression_bomb_is_rejected_with_budget_exceeded() {
    use cadf::{encode_pco_typed, PcoDtype};

    let limits = Limits::default();
    let mut work = WorkBudget::new(limits.max_work_units);

    // 1. Typed U8 payload expanding to 1025 bytes when declared == 1024
    let raw_1025 = vec![0x55u8; 1025];
    let enc_u8 = encode_pco_typed(PcoDtype::U8, &raw_1025).expect("encode pco u8");
    let err = decode_chunk_payload(CodecId::Pcodec, &enc_u8, 1024, &limits, &mut work)
        .expect_err("pco u8 bomb must fail");
    assert!(matches!(
        err,
        Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: 1024,
            ..
        }
    ));

    // 2. Typed F64 payload expanding to 1032 bytes (129 f64s) when declared == 1024 (128 f64s)
    let raw_f64_1032: Vec<u8> = (0..129u32)
        .flat_map(|i| (f64::from(i) * 1.5).to_le_bytes())
        .collect();
    let enc_f64 = encode_pco_typed(PcoDtype::F64, &raw_f64_1032).expect("encode pco f64");
    let err_f64 = decode_chunk_payload(CodecId::Pcodec, &enc_f64, 1024, &limits, &mut work)
        .expect_err("pco f64 bomb must fail");
    assert!(matches!(
        err_f64,
        Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: 1024,
            ..
        }
    ));

    // 3. SpatialTileSoA (0x10) bomb: claim declared_uncompressed_len = actual - 1
    let doc = build_realistic_cad_document(32);
    let partitioned = cadf::partition_space_entities(
        SpaceId(0),
        doc.spaces[&SpaceId(0)].clone(),
        &cadf::PartitionConfig::default(),
    )
    .expect("partition");
    let tile_raw = partitioned.local_tiles[0].encode().expect("encode tile");
    let tile_enc = encode_chunk_payload(CodecId::Pcodec, &tile_raw, 1).expect("encode tile pco");
    assert_eq!(tile_enc[0], PcoDtype::SpatialTileSoA.to_u8());

    let declared_short = (tile_raw.len() - 1) as u64;
    let err_soa = decode_chunk_payload(
        CodecId::Pcodec,
        &tile_enc,
        declared_short,
        &limits,
        &mut work,
    )
    .expect_err("pco SpatialTileSoA bomb must fail");
    assert!(matches!(
        err_soa,
        Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit,
            ..
        } if limit == declared_short
    ));
}

#[cfg(any(
    feature = "codec-zstd",
    all(feature = "codec-zstd-native", not(target_arch = "wasm32"))
))]
#[test]
fn zstd_document_roundtrip_and_trailing_garbage_rejection() {
    let doc = build_realistic_cad_document(400);
    let (bytes, _stats) = doc
        .encode_to_vec(CodecId::Zstd, &SnapshotWriteOptions::default())
        .expect("encode document with Zstd");

    let report = verify_container(&SliceSource::new(&bytes), Limits::default());
    assert!(report.ok, "verify_container issues: {:?}", report.issues);
    assert!(report.issues.is_empty());

    let reopened =
        Document::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("reopen doc");
    assert_eq!(reopened, doc);

    // Empty payload round-trip
    let limits = Limits::default();
    let mut work = WorkBudget::new(limits.max_work_units);
    let empty_enc = encode_chunk_payload(CodecId::Zstd, b"", 1).expect("encode empty zstd");
    let empty_dec = decode_chunk_payload(CodecId::Zstd, &empty_enc, 0, &limits, &mut work)
        .expect("decode empty zstd");
    assert!(empty_dec.is_empty());

    // Trailing bytes after valid Zstd frame must be rejected
    let mut with_trailing =
        encode_chunk_payload(CodecId::Zstd, b"CADF Zstd frame", 1).expect("encode zstd");
    with_trailing.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    let err = decode_chunk_payload(CodecId::Zstd, &with_trailing, 15, &limits, &mut work)
        .expect_err("trailing garbage after Zstd frame must fail");
    assert!(matches!(err, Error::InvalidData(_)));
}

#[cfg(feature = "codec-zstd")]
#[test]
fn zstd_ruzstd_decompression_bomb_is_rejected() {
    use cadf::{decode_zstd_ruzstd, encode_zstd_ruzstd};

    let limits = Limits::default();

    // 1-byte overflow: 1025 bytes claiming 1024
    let raw_1025 = vec![0x33u8; 1025];
    let compressed_1025 = encode_zstd_ruzstd(&raw_1025).expect("encode ruzstd 1025");
    let err = decode_zstd_ruzstd(&compressed_1025, 1024, &limits)
        .expect_err("ruzstd 1025->1024 bomb must fail");
    assert!(matches!(
        err,
        Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: 1024,
            requested: 1025,
        }
    ));

    // Larger bomb: 16 KiB claiming 1024
    let raw_16k = vec![0x00u8; 16 * 1024];
    let compressed_16k = encode_zstd_ruzstd(&raw_16k).expect("encode ruzstd 16k");
    let err_16k = decode_zstd_ruzstd(&compressed_16k, 1024, &limits)
        .expect_err("ruzstd 16k->1024 bomb must fail");
    assert!(matches!(
        err_16k,
        Error::BudgetExceeded {
            resource: "decompressed_chunk_len",
            limit: 1024,
            ..
        }
    ));
}

#[cfg(all(
    feature = "codec-zstd",
    feature = "codec-zstd-native",
    not(target_arch = "wasm32")
))]
#[test]
fn zstd_native_and_ruzstd_cross_interop_and_bomb_guards() {
    use cadf::{decode_zstd_native, decode_zstd_ruzstd, encode_zstd_native, encode_zstd_ruzstd};

    let limits = Limits::default();
    let mut payload = Vec::new();
    for i in 0..512u32 {
        payload.extend_from_slice(
            format!("CADF_INTEROP_RECORD_{i:04}: LAYER=C-ROAD-CNTR COORD=500000.{i:06}\n")
                .as_bytes(),
        );
    }

    // Native zstd (level 3) -> ruzstd decode
    let native_frame = encode_zstd_native(&payload).expect("encode native zstd");
    let decoded_by_ruzstd = decode_zstd_ruzstd(&native_frame, payload.len() as u64, &limits)
        .expect("ruzstd must decode native zstd frame");
    assert_eq!(decoded_by_ruzstd, payload);

    // ruzstd (Fastest) -> native zstd decode
    let ruzstd_frame = encode_zstd_ruzstd(&payload).expect("encode ruzstd");
    let decoded_by_native = decode_zstd_native(&ruzstd_frame, payload.len() as u64, &limits)
        .expect("native zstd must decode ruzstd frame");
    assert_eq!(decoded_by_native, payload);

    // Decompression bomb (1025 bytes claiming 1024) on BOTH decoders
    let bomb_1025 = vec![0x7Au8; 1025];
    let native_bomb = encode_zstd_native(&bomb_1025).expect("encode native bomb");
    let ruzstd_bomb = encode_zstd_ruzstd(&bomb_1025).expect("encode ruzstd bomb");

    for frame in [&native_bomb, &ruzstd_bomb] {
        let err_nat = decode_zstd_native(frame, 1024, &limits)
            .expect_err("native zstd must reject 1025->1024 bomb");
        assert!(matches!(
            err_nat,
            Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: 1024,
                requested: 1025,
            }
        ));

        let err_ru = decode_zstd_ruzstd(frame, 1024, &limits)
            .expect_err("ruzstd must reject 1025->1024 bomb");
        assert!(matches!(
            err_ru,
            Error::BudgetExceeded {
                resource: "decompressed_chunk_len",
                limit: 1024,
                requested: 1025,
            }
        ));
    }
}

#[cfg(all(
    feature = "std",
    feature = "lz4",
    feature = "codec-pco",
    any(feature = "codec-zstd", feature = "codec-zstd-native")
))]
#[test]
fn benchmark_and_ratio_verification_cad_drawing() {
    use std::time::Instant;

    use cadf::{ChunkKind, ContainerReader};

    let doc = build_realistic_cad_document(2_400);
    let codecs = [
        ("Raw (0)", CodecId::Raw),
        ("ByteStreamSplitLz4 (1)", CodecId::ByteStreamSplitLz4),
        ("Pcodec (2)", CodecId::Pcodec),
        ("Zstd (3)", CodecId::Zstd),
    ];

    let mut total_sizes = [0usize; 4];
    let mut tile_sizes = [0u64; 4];
    let mut text_blob_sizes = [0u64; 4];

    println!("\n=== CADF v0.2 Archival Codecs Benchmark (2,400 CAD entities + strings + blob) ===");
    for (idx, &(label, codec)) in codecs.iter().enumerate() {
        let t_enc = Instant::now();
        let (bytes, _stats) = doc
            .encode_to_vec(codec, &SnapshotWriteOptions::default())
            .expect("encode doc");
        let enc_secs = t_enc.elapsed().as_secs_f64().max(1e-9);

        let t_dec = Instant::now();
        let reopened =
            Document::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("open doc");
        let dec_secs = t_dec.elapsed().as_secs_f64().max(1e-9);
        assert_eq!(reopened.spaces[&SpaceId(0)].len(), 2_400);

        let reader =
            ContainerReader::open(SliceSource::new(&bytes), Limits::default(), &[]).expect("toc");
        let mut tile_bytes = 0u64;
        let mut text_blob_bytes = 0u64;
        let mut raw_total = 0u64;
        for entry in &reader.toc().chunks {
            raw_total += entry.uncompressed_len;
            match entry.kind {
                ChunkKind::SpatialTile => tile_bytes += entry.compressed_len,
                ChunkKind::Strings | ChunkKind::Metadata | ChunkKind::Blob => {
                    text_blob_bytes += entry.compressed_len;
                }
                _ => {}
            }
        }

        total_sizes[idx] = bytes.len();
        tile_sizes[idx] = tile_bytes;
        text_blob_sizes[idx] = text_blob_bytes;

        let raw_mib = raw_total as f64 / (1024.0 * 1024.0);
        let ratio = if bytes.is_empty() {
            0.0
        } else {
            raw_total as f64 / bytes.len() as f64
        };
        println!(
            "{label:<24} | total={:>8} B ({ratio:.2}x) | tiles={:>8} B | strings/blob={:>6} B | enc={:>7.1} MiB/s | dec={:>7.1} MiB/s",
            bytes.len(),
            tile_bytes,
            text_blob_bytes,
            raw_mib / enc_secs,
            raw_mib / dec_secs,
        );
    }

    // Assert Pcodec (2) beats ByteStreamSplitLz4 (1) and Raw (0) on numeric CAD spatial tiles.
    assert!(
        tile_sizes[2] < tile_sizes[1],
        "expected Pcodec tiles ({}) < ByteStreamSplitLz4 tiles ({})",
        tile_sizes[2],
        tile_sizes[1]
    );
    assert!(
        tile_sizes[1] < tile_sizes[0],
        "expected ByteStreamSplitLz4 tiles ({}) < Raw tiles ({})",
        tile_sizes[1],
        tile_sizes[0]
    );

    // Assert Zstd (3) beats ByteStreamSplitLz4 (1) and Raw (0) on string/text/blob chunks.
    assert!(
        text_blob_sizes[3] < text_blob_sizes[1],
        "expected Zstd strings/blob ({}) < ByteStreamSplitLz4 strings/blob ({})",
        text_blob_sizes[3],
        text_blob_sizes[1]
    );
    assert!(
        text_blob_sizes[1] < text_blob_sizes[0],
        "expected ByteStreamSplitLz4 strings/blob ({}) < Raw strings/blob ({})",
        text_blob_sizes[1],
        text_blob_sizes[0]
    );
}
