#![cfg(feature = "std")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use cadf::{
    canonical_geometry_fingerprint, doctor_container, encode_dual_superblock,
    select_active_superblock, verify_container, ActiveSlot, AppendCommitMode, AppendCrashPoint,
    AppendLogWriter, AppendWriteOptions, BindingKind, CodecId, Color, CommitFooter, CommonProps,
    ContainerReader, Document, Entity, EntityGeometry, EntityId, ExtensionDecl, ExtensionRecord,
    FileSource, IdGenerator, Layer, LayerFlags, LayerId, Limits, Linetype, LinetypeId,
    OnDeletePolicy, OnTargetModifyPolicy, PartitionConfig, ReconcileOptions, SliceSource, SpaceId,
    SuperblockFlags, SuperblockSlot, COMMIT_FOOTER_LEN, SUPERBLOCK_SLOT_LEN, SUPERBLOCK_TOTAL_LEN,
};

static TEST_DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

fn make_test_dir(label: &str) -> PathBuf {
    let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "cadf_v02_append_{label}_{}_{}",
        std::process::id(),
        seq
    ));
    fs::create_dir_all(&dir).expect("create test dir");
    dir
}

fn default_codec() -> CodecId {
    #[cfg(feature = "lz4")]
    {
        CodecId::ByteStreamSplitLz4
    }
    #[cfg(not(feature = "lz4"))]
    {
        CodecId::Raw
    }
}

/// Builds a deterministic document with multiple spatial tiles (via small tile target),
/// multiple authoritative blobs, and an extension record so partial edits touch only
/// a subset of chunks while untouched chunks remain reusable on disk.
fn build_multi_chunk_doc(blob_count: usize, blob_size: usize) -> Document {
    let mut doc = Document::new();
    let layer_name = doc.strings.intern("0").expect("intern layer 0");
    let lt_name = doc.strings.intern("CONTINUOUS").expect("intern linetype");
    let lt_desc = doc.strings.intern("Solid").expect("intern lt desc");

    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: lt_name,
        description: lt_desc,
        dashes: Vec::new(),
    });
    doc.tables.layers.push(Layer {
        id: LayerId(0),
        name: layer_name,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });

    let mut ids = IdGenerator::new(1);
    let entities = doc.spaces.entry(SpaceId(0)).or_default();
    for i in 0..24u32 {
        let x = f64::from(i) * 100.0;
        entities.push(Entity {
            common: CommonProps::new(ids.next_id(), i + 1, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [x, 0.0, 0.0],
                end: [x + 10.0, 10.0, 0.0],
            },
        });
    }

    let first_entity = entities[0].clone();
    let first_fp = canonical_geometry_fingerprint(&first_entity);

    // Add a declared extension and an extension record attached to the first core entity.
    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        name: "cadf.ext.test_append".to_string(),
        version_major: 1,
        version_minor: 0,
    });
    doc.extensions.records.push(ExtensionRecord {
        record_id: 100,
        extension_id: 1,
        binding: BindingKind::EntityAttached {
            target_id: first_entity.common.entity_id,
            target_fingerprint: first_fp,
            on_delete: OnDeletePolicy::CascadeDelete,
            on_target_modify: OnTargetModifyPolicy::PreserveAndFlagStale,
        },
        flags: 0,
        refs: Vec::new(),
        payload_bytes: b"ext-payload-v1".to_vec(),
    });

    for b in 0..blob_count {
        let id = (b as u64) + 1;
        let fill = ((b * 37 + 11) & 0xFF) as u8;
        let mut payload = vec![fill; blob_size];
        for (idx, byte) in payload.iter_mut().enumerate() {
            *byte ^= (idx as u8).wrapping_mul(13);
        }
        doc.blobs.insert(id, payload);
    }

    doc
}

fn small_tile_partition_config() -> PartitionConfig {
    PartitionConfig {
        target_tile_entities: 8,
        max_tile_entities: 12,
        ..PartitionConfig::default()
    }
}

fn read_header(path: &Path) -> [u8; SUPERBLOCK_TOTAL_LEN] {
    let bytes = fs::read(path).expect("read container bytes");
    assert!(bytes.len() >= SUPERBLOCK_TOTAL_LEN);
    let mut header = [0u8; SUPERBLOCK_TOTAL_LEN];
    header.copy_from_slice(&bytes[..SUPERBLOCK_TOTAL_LEN]);
    header
}

#[test]
fn sequential_appends_alternate_slots_reuse_on_disk_and_validate_commit_footer() {
    let dir = make_test_dir("sequential_alternation");
    let path = dir.join("drawing.cadf");
    let codec = default_codec();
    let part = small_tile_partition_config();

    let mut doc = build_multi_chunk_doc(12, 1024);
    let opts = AppendWriteOptions {
        min_append_file_bytes: 0,
        max_dead_ratio_percent: 40,
        ..AppendWriteOptions::default()
    };

    // Gen 1: Initial creation -> CompactedAtomic (Slot A active, Slot B zeroed).
    let s1 = doc
        .save_append_or_compact_with_config(&path, codec, &opts, &part, ReconcileOptions::default())
        .expect("gen 1 save");
    assert_eq!(s1.mode, AppendCommitMode::CompactedAtomic);
    assert_eq!(s1.generation, 1);
    assert!(!s1.active_slot_is_b);
    assert_eq!(s1.dead_bytes, 0);

    let r1 = ContainerReader::open(
        FileSource::open(&path).expect("open g1"),
        Limits::default(),
        &[],
    )
    .expect("reader g1");
    let g1_toc_offset = r1.superblock().toc_offset;
    assert!(r1
        .superblock()
        .flags
        .contains(SuperblockFlags::COMPACT_CANONICAL));
    assert!(!r1.superblock().flags.contains(SuperblockFlags::APPEND_LOG));
    drop(r1);

    // Gen 2: Modify ONLY blob 1 -> AppendedInPlace, Slot B active.
    doc.blobs.insert(1, vec![0xAA; 1024]);
    let s2 = doc
        .save_append_or_compact_with_config(&path, codec, &opts, &part, ReconcileOptions::default())
        .expect("gen 2 append");
    assert_eq!(s2.mode, AppendCommitMode::AppendedInPlace);
    assert_eq!(s2.generation, 2);
    assert!(s2.active_slot_is_b, "Gen 2 must activate Slot B");
    assert_eq!(
        s2.chunks_appended, 1,
        "only modified blob 1 should be appended"
    );
    assert_eq!(
        s2.chunks_encoded, 1,
        "only modified blob 1 should be encoded"
    );
    assert!(
        s2.chunks_reused_on_disk >= 11,
        "untouched chunks must be reused on disk"
    );

    let verify2 = verify_container(
        &FileSource::open(&path).expect("open g2"),
        Limits::default(),
    );
    assert!(verify2.ok, "gen 2 verify failed: {:?}", verify2.issues);
    assert_eq!(verify2.active_slot, Some(ActiveSlot::SlotB));
    assert_eq!(verify2.generation, 2);
    assert!(verify2.flags.contains(SuperblockFlags::APPEND_LOG));
    assert!(!verify2.flags.contains(SuperblockFlags::COMPACT_CANONICAL));

    // Verify CommitFooter directly at toc_offset + toc_len.
    let bytes2 = fs::read(&path).expect("read g2");
    let sb2 = select_active_superblock(&read_header(&path)).expect("select sb2");
    assert_eq!(sb2.prev_toc_offset, g1_toc_offset);
    let f2_start = (sb2.toc_offset + sb2.toc_len) as usize;
    let footer2 = CommitFooter::from_bytes(&bytes2[f2_start..f2_start + COMMIT_FOOTER_LEN])
        .expect("valid commit footer g2");
    assert_eq!(footer2.generation, 2);
    assert_eq!(footer2.prev_toc_offset, g1_toc_offset);
    assert_eq!(footer2.toc_offset, sb2.toc_offset);
    assert_eq!(footer2.toc_len, sb2.toc_len);

    // Doctor must exclude the 48-byte CommitFooter from dead_bytes and match stats.dead_bytes.
    let doctor2 = doctor_container(
        &FileSource::open(&path).expect("open g2 doc"),
        Limits::default(),
    );
    assert!(doctor2.healthy);
    assert_eq!(doctor2.dead_bytes, s2.dead_bytes);

    // Gen 3: Modify ONLY blob 2 -> AppendedInPlace, Slot A active (Slot A -> Slot B -> Slot A).
    doc.blobs.insert(2, vec![0xBB; 1024]);
    let s3 = doc
        .save_append_or_compact_with_config(&path, codec, &opts, &part, ReconcileOptions::default())
        .expect("gen 3 append");
    assert_eq!(s3.mode, AppendCommitMode::AppendedInPlace);
    assert_eq!(s3.generation, 3);
    assert!(!s3.active_slot_is_b, "Gen 3 must alternate back to Slot A");
    assert_eq!(s3.chunks_appended, 1);
    assert_eq!(s3.chunks_encoded, 1);
    assert!(s3.chunks_reused_on_disk >= 11);

    let verify3 = verify_container(
        &FileSource::open(&path).expect("open g3"),
        Limits::default(),
    );
    assert!(verify3.ok, "gen 3 verify failed: {:?}", verify3.issues);
    assert_eq!(verify3.active_slot, Some(ActiveSlot::SlotA));
    assert_eq!(verify3.generation, 3);

    let sb3 = select_active_superblock(&read_header(&path)).expect("select sb3");
    assert_eq!(sb3.prev_toc_offset, sb2.toc_offset);

    // Reopen and assert exact document equality.
    let reopened = Document::open_path(&path, Limits::default(), &[]).expect("reopen g3");
    assert_eq!(reopened, doc);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn all_four_crash_points_recover_exact_prior_generation_in_o1() {
    let crash_points = [
        AppendCrashPoint::TornChunkAppend,
        AppendCrashPoint::TornTocAppend,
        AppendCrashPoint::AfterAppendBeforeSlotFlip,
        AppendCrashPoint::DuringSlotFlipTornSlot,
    ];

    for crash_point in crash_points {
        let dir = make_test_dir(&format!("crash_{crash_point:?}"));
        let path = dir.join("drawing.cadf");
        let codec = default_codec();
        let part = small_tile_partition_config();

        let mut doc = build_multi_chunk_doc(10, 1024);
        let base_opts = AppendWriteOptions {
            min_append_file_bytes: 0,
            max_dead_ratio_percent: 50,
            ..AppendWriteOptions::default()
        };

        // Gen 1 (Slot A, COMPACT_CANONICAL)
        let s1 = doc
            .save_append_or_compact_with_config(
                &path,
                codec,
                &base_opts,
                &part,
                ReconcileOptions::default(),
            )
            .expect("gen 1 save");
        assert_eq!(s1.generation, 1);

        // Gen 2 (Slot B, APPEND_LOG) so we test recovery onto an APPEND_LOG active slot too.
        doc.blobs.insert(1, vec![0x22; 1024]);
        let s2 = doc
            .save_append_or_compact_with_config(
                &path,
                codec,
                &base_opts,
                &part,
                ReconcileOptions::default(),
            )
            .expect("gen 2 save");
        assert_eq!(s2.mode, AppendCommitMode::AppendedInPlace);
        assert_eq!(s2.generation, 2);
        assert!(s2.active_slot_is_b);

        let prior_doc_snapshot = doc.clone();

        // Attempt Gen 3 with crash injection; mutate entities, extensions, and blobs.
        doc.blobs.insert(2, vec![0xEE; 1024]);
        doc.extensions.records[0].payload_bytes = b"uncommitted-ext-v3".to_vec();
        doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
            common: CommonProps::new(EntityId(999), 999, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [5000.0, 0.0, 0.0],
                end: [5010.0, 10.0, 0.0],
            },
        });

        let crash_opts = AppendWriteOptions {
            crash_point: Some(crash_point),
            ..base_opts
        };
        let err = doc
            .save_append_or_compact_with_config(
                &path,
                codec,
                &crash_opts,
                &part,
                ReconcileOptions::default(),
            )
            .expect_err("crash injection must return Err");
        assert!(matches!(err, cadf::Error::Io(_)));

        // O(1) superblock recovery must select exact prior generation (gen 2, Slot B).
        let recovered_sb =
            select_active_superblock(&read_header(&path)).expect("O(1) superblock recovery");
        assert_eq!(
            recovered_sb.generation, 2,
            "crash point {crash_point:?} must recover gen 2"
        );

        // Full verification must pass cleanly.
        let report = verify_container(
            &FileSource::open(&path).expect("open recovered"),
            Limits::default(),
        );
        assert!(
            report.ok,
            "verify_container failed after {crash_point:?}: {:?}",
            report.issues
        );
        assert_eq!(report.generation, 2);
        assert_eq!(report.active_slot, Some(ActiveSlot::SlotB));

        // All prior entities, extensions, and blobs must be intact and uncommitted v3 absent.
        let reopened = Document::open_path(&path, Limits::default(), &[]).expect("reopen");
        assert_eq!(reopened, prior_doc_snapshot);
        assert_eq!(
            reopened.extensions.records[0].payload_bytes,
            b"ext-payload-v1"
        );
        assert_eq!(reopened.spaces[&SpaceId(0)].len(), 24);

        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn simulated_sharing_violation_falls_back_to_canonical_atomic_snapshot() {
    let dir = make_test_dir("sharing_violation");
    let path = dir.join("shared.cadf");
    let codec = default_codec();
    let part = small_tile_partition_config();

    let mut doc = build_multi_chunk_doc(8, 1024);
    let base_opts = AppendWriteOptions {
        min_append_file_bytes: 0,
        ..AppendWriteOptions::default()
    };

    let s1 = doc
        .save_append_or_compact_with_config(
            &path,
            codec,
            &base_opts,
            &part,
            ReconcileOptions::default(),
        )
        .expect("gen 1 save");
    assert_eq!(s1.generation, 1);

    // Mutate only blob 1 and simulate Windows ERROR_SHARING_VIOLATION.
    doc.blobs.insert(1, vec![0x77; 1024]);
    let sv_opts = AppendWriteOptions {
        simulate_sharing_violation: true,
        create_backup: true,
        ..base_opts
    };
    let s2 = doc
        .save_append_or_compact_with_config(
            &path,
            codec,
            &sv_opts,
            &part,
            ReconcileOptions::default(),
        )
        .expect("sharing violation fallback must succeed");

    assert_eq!(s2.mode, AppendCommitMode::FallbackSharingViolation);
    assert_eq!(s2.generation, 2);
    assert!(!s2.active_slot_is_b);
    assert_eq!(s2.dead_bytes, 0);
    assert!(
        s2.chunks_reused_verbatim >= 7,
        "untouched chunks reused verbatim"
    );
    assert_eq!(s2.chunks_encoded, 1, "only modified blob encoded");

    let verify = verify_container(&FileSource::open(&path).expect("open"), Limits::default());
    assert!(verify.ok, "verify failed: {:?}", verify.issues);
    assert_eq!(verify.active_slot, Some(ActiveSlot::SlotA));
    assert!(verify.flags.contains(SuperblockFlags::COMPACT_CANONICAL));
    assert!(!verify.flags.contains(SuperblockFlags::APPEND_LOG));

    let reopened = Document::open_path(&path, Limits::default(), &[]).expect("reopen");
    assert_eq!(reopened, doc);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn repeated_edits_crossing_25_percent_dead_bytes_auto_compact_and_clean_save_compacts() {
    let dir = make_test_dir("auto_compaction");
    let path = dir.join("compaction.cadf");
    let codec = CodecId::Raw; // deterministic predictable chunk sizes
    let part = small_tile_partition_config();

    // 8 blobs of 2048 bytes each (~16 KiB payload).
    let mut doc = build_multi_chunk_doc(8, 2048);
    let opts = AppendWriteOptions {
        min_append_file_bytes: 0,
        max_dead_ratio_percent: 25,
        ..AppendWriteOptions::default()
    };

    let s1 = doc
        .save_append_or_compact_with_config(&path, codec, &opts, &part, ReconcileOptions::default())
        .expect("gen 1");
    assert_eq!(s1.mode, AppendCommitMode::CompactedAtomic);
    assert_eq!(s1.generation, 1);

    // Repeatedly overwrite blob 1 (2048 bytes + TOC per append). Within a few appends,
    // projected dead bytes cross 25% of payload and trigger CompactedAtomic automatically.
    let mut saw_append = false;
    let mut compacted_stats = None;
    for step in 1u8..=8 {
        doc.blobs.insert(1, vec![step.wrapping_mul(17); 2048]);
        let st = doc
            .save_append_or_compact_with_config(
                &path,
                codec,
                &opts,
                &part,
                ReconcileOptions::default(),
            )
            .expect("incremental save");
        if st.mode == AppendCommitMode::AppendedInPlace {
            saw_append = true;
            assert_eq!(st.chunks_appended, 1);
            assert!(st.chunks_reused_on_disk >= 7);
        } else if st.mode == AppendCommitMode::CompactedAtomic {
            compacted_stats = Some(st);
            break;
        }
    }

    assert!(
        saw_append,
        "at least one save should have appended in-place before compaction"
    );
    let comp = compacted_stats.expect("repeated edits must trigger automatic compaction");
    assert_eq!(comp.dead_bytes, 0);
    assert!(!comp.active_slot_is_b);
    assert_eq!(
        comp.chunks_encoded, 1,
        "only dirty blob 1 should be encoded during compaction"
    );
    assert!(
        comp.chunks_reused_verbatim >= 7,
        "untouched chunks must be reused verbatim with zero re-compression"
    );

    // Verify Slot A active, Slot B zeroed, COMPACT_CANONICAL set, dead_bytes == 0.
    let header = read_header(&path);
    assert!(header[SUPERBLOCK_SLOT_LEN..SUPERBLOCK_TOTAL_LEN]
        .iter()
        .all(|&b| b == 0));
    let verify = verify_container(&FileSource::open(&path).expect("open"), Limits::default());
    assert!(
        verify.ok,
        "verify failed after auto-compact: {:?}",
        verify.issues
    );
    assert!(verify.flags.contains(SuperblockFlags::COMPACT_CANONICAL));
    let doctor = doctor_container(&FileSource::open(&path).expect("open"), Limits::default());
    assert!(doctor.healthy);
    assert_eq!(doctor.dead_bytes, 0);

    // Now perform one in-place append, then force explicit `clean_save = true`.
    doc.blobs.insert(2, vec![0xCD; 2048]);
    let appended = doc
        .save_append_or_compact_with_config(&path, codec, &opts, &part, ReconcileOptions::default())
        .expect("append before clean_save");
    assert_eq!(appended.mode, AppendCommitMode::AppendedInPlace);
    assert!(appended.dead_bytes > 0);

    let clean_opts = AppendWriteOptions {
        clean_save: true,
        ..opts
    };
    let clean_writer = AppendLogWriter::new(clean_opts);
    let cleaned = clean_writer
        .save_document_with_config(&mut doc, &path, codec, &part, ReconcileOptions::default())
        .expect("clean_save compaction");
    assert_eq!(cleaned.mode, AppendCommitMode::CompactedAtomic);
    assert_eq!(cleaned.dead_bytes, 0);
    assert!(!cleaned.active_slot_is_b);
    assert_eq!(
        cleaned.chunks_encoded, 0,
        "unchanged document on clean_save reuses all chunks verbatim"
    );
    assert!(cleaned.chunks_reused_verbatim >= 8);

    let verify_clean = verify_container(
        &FileSource::open(&path).expect("open clean"),
        Limits::default(),
    );
    assert!(verify_clean.ok);
    assert!(verify_clean
        .flags
        .contains(SuperblockFlags::COMPACT_CANONICAL));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn min_append_file_bytes_threshold_routes_small_files_to_compact_atomic() {
    let dir = make_test_dir("min_size_threshold");
    let path = dir.join("small.cadf");
    let codec = default_codec();

    let mut doc = build_multi_chunk_doc(2, 512);
    // Default min_append_file_bytes is 64 MiB.
    let opts = AppendWriteOptions::default();

    let s1 = doc
        .save_append_or_compact(&path, codec, &opts)
        .expect("initial save");
    assert_eq!(s1.mode, AppendCommitMode::CompactedAtomic);

    doc.blobs.insert(1, vec![0x42; 512]);
    let s2 = doc
        .save_append_or_compact(&path, codec, &opts)
        .expect("second save below 64 MiB");
    assert_eq!(s2.mode, AppendCommitMode::CompactedAtomic);
    assert_eq!(s2.generation, 2);
    assert_eq!(s2.dead_bytes, 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_rejects_tampered_commit_footer_and_conflicting_superblock_flags_and_doctor_recommends_compaction(
) {
    let dir = make_test_dir("tamper_and_doctor");
    let path = dir.join("tamper.cadf");
    let codec = CodecId::Raw;
    let part = small_tile_partition_config();

    let mut doc = build_multi_chunk_doc(6, 1024);
    let opts = AppendWriteOptions {
        min_append_file_bytes: 0,
        max_dead_ratio_percent: 90, // allow >25% dead bytes so we can test doctor recommendation
        ..AppendWriteOptions::default()
    };

    doc.save_append_or_compact_with_config(&path, codec, &opts, &part, ReconcileOptions::default())
        .expect("gen 1");

    // Perform multiple appends to accumulate >25% dead bytes.
    for i in 1u8..=4 {
        doc.blobs.insert(1, vec![i; 1024]);
        let st = doc
            .save_append_or_compact_with_config(
                &path,
                codec,
                &opts,
                &part,
                ReconcileOptions::default(),
            )
            .expect("append");
        assert_eq!(st.mode, AppendCommitMode::AppendedInPlace);
    }

    let doctor = doctor_container(&FileSource::open(&path).expect("open"), Limits::default());
    assert!(doctor.healthy);
    assert!(
        doctor
            .recommendations
            .iter()
            .any(|r| r.contains("25%") && r.to_lowercase().contains("compact")),
        "doctor should recommend compaction when dead bytes exceed 25%: {:?}",
        doctor.recommendations
    );

    let original_bytes = fs::read(&path).expect("read valid append-log file");
    let sb = select_active_superblock(&read_header(&path)).expect("active sb");
    let footer_offset = (sb.toc_offset + sb.toc_len) as usize;

    // 1. Tamper CommitFooter checksum -> verify_container fails.
    let mut bad_crc = original_bytes.clone();
    bad_crc[footer_offset + COMMIT_FOOTER_LEN - 1] ^= 0xFF;
    let rep_crc = verify_container(&SliceSource::new(&bad_crc), Limits::default());
    assert!(!rep_crc.ok);
    assert!(rep_crc
        .issues
        .iter()
        .any(|i| i.code == "corrupt_commit_footer"));

    // 2. Tamper CommitFooter generation (with recomputed valid checksum) -> verify_container fails.
    let mut bad_gen = original_bytes.clone();
    let wrong_footer = CommitFooter::new(
        sb.generation + 10,
        sb.prev_toc_offset,
        sb.toc_offset,
        sb.toc_len,
    );
    bad_gen[footer_offset..footer_offset + COMMIT_FOOTER_LEN]
        .copy_from_slice(&wrong_footer.to_bytes());
    let rep_gen = verify_container(&SliceSource::new(&bad_gen), Limits::default());
    assert!(!rep_gen.ok);
    assert!(rep_gen
        .issues
        .iter()
        .any(|i| i.code == "commit_footer_mismatch"));

    // 3. Truncate CommitFooter -> verify_container fails with missing_commit_footer.
    let truncated = original_bytes[..footer_offset + 16].to_vec();
    let rep_trunc = verify_container(&SliceSource::new(&truncated), Limits::default());
    assert!(!rep_trunc.ok);
    assert!(rep_trunc
        .issues
        .iter()
        .any(|i| i.code == "missing_commit_footer"));

    // 4. Combine COMPACT_CANONICAL | APPEND_LOG flags -> verify_container fails.
    let mut bad_flags = original_bytes.clone();
    let conflicting_slot = SuperblockSlot::new(
        sb.generation + 1,
        sb.toc_offset,
        sb.toc_len,
        sb.toc_checksum,
        SuperblockFlags::COMPACT_CANONICAL.union(SuperblockFlags::APPEND_LOG),
        sb.prev_toc_offset,
    );
    let header = encode_dual_superblock(Some(&conflicting_slot), None);
    bad_flags[..SUPERBLOCK_TOTAL_LEN].copy_from_slice(&header);
    let rep_flags = verify_container(&SliceSource::new(&bad_flags), Limits::default());
    assert!(!rep_flags.ok);
    assert!(rep_flags
        .issues
        .iter()
        .any(|i| i.code == "conflicting_superblock_flags"));

    let _ = fs::remove_dir_all(&dir);
}
