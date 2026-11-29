//! CADF v0.1.1 integration tests for [`cadf::IndexedReader`]:
//! 1. Zero-tile/blob/cache byte-read proof during `open_indexed`.
//! 2. Selective lazy viewport loading and exact `(draw_order, entity_id)` merge.
//! 3. Frozen/hidden layer tile skipping with zero I/O reads.
//! 4. `CustomEntityEnvelope` foreign-transform AABB query + lazy blob/cache loading + provenance.
//! 5. O(1) `extensions_required` gating, TOCTOU, and `Limits` enforcement on lazy `load_tile`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use cadf::{
    oversized_tile_chunk_id, Aabb3, ChunkEntry, ChunkKind, ChunkSource, Color, CommonProps,
    CustomEntityEnvelope, Document, Entity, EntityGeometry, Error, ExtensionDecl, IdGenerator,
    IndexedReader, Layer, LayerFlags, LayerId, Limits, Linetype, LinetypeId, PartitionConfig,
    ReconcileOptions, SnapshotWriteOptions, SpaceId, TransformPolicy, CHUNK_ID_STRINGS,
    CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, IDENTITY_TRANSFORM,
};

#[cfg(feature = "lz4")]
const DEFAULT_TEST_CODEC: cadf::CodecId = cadf::CodecId::ByteStreamSplitLz4;
#[cfg(not(feature = "lz4"))]
const DEFAULT_TEST_CODEC: cadf::CodecId = cadf::CodecId::Raw;

/// Instrumented in-memory [`ChunkSource`] recording every `(start, end)` byte range read
/// and supporting optional TOCTOU length mutation for failure-mode testing.
#[derive(Debug)]
struct CountingRangeSource {
    data: Vec<u8>,
    reads: Rc<RefCell<Vec<(u64, u64)>>>,
    len_override: Cell<Option<u64>>,
}

impl CountingRangeSource {
    fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            reads: Rc::new(RefCell::new(Vec::new())),
            len_override: Cell::new(None),
        }
    }

    fn reads_handle(&self) -> Rc<RefCell<Vec<(u64, u64)>>> {
        Rc::clone(&self.reads)
    }

    fn clear_reads(&self) {
        self.reads.borrow_mut().clear();
    }

    fn set_len_override(&self, len: Option<u64>) {
        self.len_override.set(len);
    }

    fn bytes_read_overlapping(&self, start: u64, end: u64) -> u64 {
        let mut total = 0u64;
        for &(r_start, r_end) in self.reads.borrow().iter() {
            let ov_start = r_start.max(start);
            let ov_end = r_end.min(end);
            if ov_end > ov_start {
                total += ov_end - ov_start;
            }
        }
        total
    }

    fn bytes_read_for_entry(&self, entry: &ChunkEntry) -> u64 {
        self.bytes_read_overlapping(entry.offset, entry.offset + entry.compressed_len)
    }
}

impl ChunkSource for CountingRangeSource {
    fn len(&self) -> cadf::Result<u64> {
        Ok(self.len_override.get().unwrap_or(self.data.len() as u64))
    }

    fn read_range(&self, offset: u64, buf: &mut [u8]) -> cadf::Result<()> {
        let end = offset + buf.len() as u64;
        if end > self.data.len() as u64 {
            return Err(Error::UnexpectedEof {
                expected: end,
                actual: self.data.len() as u64,
            });
        }
        self.reads.borrow_mut().push((offset, end));
        buf.copy_from_slice(&self.data[offset as usize..end as usize]);
        Ok(())
    }
}

fn init_base_tables(doc: &mut Document) {
    let lt_name = doc.strings.intern("CONTINUOUS").expect("intern");
    let lt_desc = doc.strings.intern("Solid").expect("intern");
    doc.tables.linetypes.push(Linetype {
        id: LinetypeId(0),
        name: lt_name,
        description: lt_desc,
        dashes: Vec::new(),
    });

    let layer0 = doc.strings.intern("0").expect("intern");
    doc.tables.layers.push(Layer {
        id: LayerId(0),
        name: layer0,
        color: Color::Index(7),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::PLOTTABLE,
    });

    let layer1 = doc.strings.intern("FROZEN_LAYER").expect("intern");
    doc.tables.layers.push(Layer {
        id: LayerId(1),
        name: layer1,
        color: Color::Index(1),
        linetype_id: LinetypeId(0),
        lineweight: 25,
        flags: LayerFlags::FROZEN,
    });
}

/// Builds a 4x4 grid (16 Tier 1 tiles) + 1 Tier 0 oversized spanning line + 2 blobs + 1 cache.
fn build_grid_document() -> (Document, Vec<u8>) {
    let mut doc = Document::new();
    init_base_tables(&mut doc);

    let mut ids = IdGenerator::new(42);
    let entities = doc.spaces.entry(SpaceId(0)).or_default();

    // 4x4 grid of 100x100 cells -> 16 distinct Tier 1 tiles when stable_cell_size = 100.0
    for gx in 0..4 {
        for gy in 0..4 {
            let base_x = (gx as f64) * 100.0;
            let base_y = (gy as f64) * 100.0;
            for k in 0..4 {
                // Interleaved draw_order across cells so K-way merge ordering is non-trivial.
                let draw_order = ((k * 20) + gx * 4 + gy + 1) as u32;
                let offset = (k as f64) * 5.0;
                entities.push(Entity {
                    common: CommonProps::new(ids.next_id(), draw_order, LayerId(0)),
                    geometry: EntityGeometry::Line {
                        start: [base_x + 10.0 + offset, base_y + 10.0, 0.0],
                        end: [base_x + 20.0 + offset, base_y + 20.0, 0.0],
                    },
                });
            }
        }
    }

    // Tier 0 oversized spanning entity with draw_order = 25 (interleaves between local entities).
    entities.push(Entity {
        common: CommonProps::new(ids.next_id(), 25, LayerId(0)),
        geometry: EntityGeometry::Line {
            start: [-5000.0, -5000.0, 0.0],
            end: [5000.0, 5000.0, 0.0],
        },
    });

    // Authoritative blobs and disposable cache thumbnail.
    doc.blobs.insert(1001, b"BLOB_PAYLOAD_ALPHA_1001".to_vec());
    doc.blobs.insert(2002, b"BLOB_PAYLOAD_BETA_2002".to_vec());
    doc.disposable_caches
        .insert(77, b"THUMBNAIL_PNG_BYTES_77".to_vec());

    let cfg = PartitionConfig {
        target_tile_entities: 8,
        oversized_diagonal_multiplier: 2.0,
        explicit_tile_extent: Some(100.0),
        stable_cell_size: Some(100.0),
        max_tile_entities: 16,
    };

    let (bytes, _stats) = doc
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("encode grid doc");

    (doc, bytes)
}

#[test]
fn open_indexed_reads_zero_tile_blob_or_cache_bytes() {
    let (_doc, bytes) = build_grid_document();
    let source = CountingRangeSource::new(bytes);

    let reader = IndexedReader::open_indexed(source, Limits::default(), &[])
        .expect("open_indexed must succeed");

    // Verify expected TOC inventory: 16 Tier 1 + 1 Tier 0 = 17 SpatialTiles, 2 Blobs, 1 Cache.
    let spatial_tiles: Vec<&ChunkEntry> = reader
        .container()
        .toc()
        .chunks
        .iter()
        .filter(|e| e.kind == ChunkKind::SpatialTile)
        .collect();
    let blobs: Vec<&ChunkEntry> = reader
        .container()
        .toc()
        .chunks
        .iter()
        .filter(|e| e.kind == ChunkKind::Blob)
        .collect();
    let caches: Vec<&ChunkEntry> = reader
        .container()
        .toc()
        .chunks
        .iter()
        .filter(|e| e.kind == ChunkKind::DisposableCache)
        .collect();

    assert_eq!(spatial_tiles.len(), 17);
    assert_eq!(blobs.len(), 2);
    assert_eq!(caches.len(), 1);

    // Proof: ZERO bytes read from every SpatialTile, Blob, and DisposableCache chunk during open.
    for entry in spatial_tiles
        .iter()
        .chain(blobs.iter())
        .chain(caches.iter())
    {
        assert_eq!(
            reader.container().source().bytes_read_for_entry(entry),
            0,
            "open_indexed must not read {:?} chunk_id=0x{:x}",
            entry.kind,
            entry.chunk_id
        );
    }

    // Structural metadata, R-tree, oversized chunk ID, and TOC-indexed sets are populated.
    assert_eq!(reader.space_ids(), vec![SpaceId(0)]);
    assert_eq!(
        reader.oversized_chunk_id(SpaceId(0)),
        Some(oversized_tile_chunk_id(SpaceId(0)))
    );
    let rtree = reader
        .rtree(SpaceId(0))
        .expect("SpaceId(0) must have a PackedRTree");
    assert_eq!(rtree.leaf_count(), 16);
    assert_eq!(reader.blob_chunk_ids().len(), 2);
    assert_eq!(reader.disposable_cache_chunk_ids().len(), 1);
    assert_eq!(reader.tables().layers.len(), 2);

    // Provenance only covers eagerly loaded metadata + R-tree chunks (not tiles/blobs/caches).
    for entry in spatial_tiles
        .iter()
        .chain(blobs.iter())
        .chain(caches.iter())
    {
        assert!(
            !reader.source_provenance().contains_key(&entry.chunk_id),
            "unread chunk_id=0x{:x} must not be in source_provenance yet",
            entry.chunk_id
        );
    }
}

#[test]
fn selective_lazy_viewport_load_and_draw_order_merge() {
    let (orig_doc, bytes) = build_grid_document();
    let source = CountingRangeSource::new(bytes);

    let mut reader = IndexedReader::open_indexed(source, Limits::default(), &[])
        .expect("open_indexed must succeed");
    reader.container().source().clear_reads();

    // Small viewport intersecting ONLY cell (1, 2): x in [105..195], y in [205..295].
    let viewport = Aabb3::new([105.0, 205.0, -10.0], [195.0, 295.0, 10.0]).expect("valid bbox");

    let tile_ids = reader
        .query_space_tiles(SpaceId(0), &viewport, |_| true)
        .expect("query_space_tiles");
    // Expect exactly 2 chunk IDs: Tier 0 oversized (prepended) + 1 Tier 1 local tile.
    assert_eq!(tile_ids.len(), 2);
    assert_eq!(tile_ids[0], oversized_tile_chunk_id(SpaceId(0)));

    // query_space_tiles must perform zero reads on the underlying source.
    for entry in &reader.container().toc().chunks {
        assert_eq!(reader.container().source().bytes_read_for_entry(entry), 0);
    }

    // Now lazily load & merge ONLY those 2 tiles.
    let merged = reader
        .query_and_merge(SpaceId(0), &viewport, |_| true)
        .expect("query_and_merge");

    // 4 local entities in cell (1, 2) + 1 oversized entity = 5 entities.
    assert_eq!(merged.len(), 5);

    // Exact global ascending (draw_order, entity_id) painter's order.
    for pair in merged.windows(2) {
        let a = (pair[0].common.draw_order, pair[0].common.entity_id);
        let b = (pair[1].common.draw_order, pair[1].common.entity_id);
        assert!(a < b, "merged entities out of draw_order: {a:?} >= {b:?}");
    }
    assert!(
        merged.iter().any(|e| e.common.draw_order == 25),
        "Tier 0 oversized entity must be merged in draw_order"
    );

    // Proof: ONLY the 2 matched SpatialTile chunks were read; all other 15 tiles + blobs + caches had 0 bytes read!
    let mut read_tile_count = 0usize;
    let mut untouched_tile_count = 0usize;
    for entry in &reader.container().toc().chunks {
        let read_bytes = reader.container().source().bytes_read_for_entry(entry);
        match entry.kind {
            ChunkKind::SpatialTile => {
                if tile_ids.contains(&entry.chunk_id) {
                    assert!(
                        read_bytes > 0,
                        "matched tile 0x{:x} should have been read",
                        entry.chunk_id
                    );
                    read_tile_count += 1;
                    assert!(reader.source_provenance().contains_key(&entry.chunk_id));
                } else {
                    assert_eq!(
                        read_bytes, 0,
                        "untouched tile 0x{:x} must not be read",
                        entry.chunk_id
                    );
                    untouched_tile_count += 1;
                }
            }
            ChunkKind::Blob | ChunkKind::DisposableCache => {
                assert_eq!(read_bytes, 0);
            }
            _ => {}
        }
    }
    assert_eq!(read_tile_count, 2);
    assert_eq!(untouched_tile_count, 15);

    // Test query_and_merge_filtered: tiny bbox inside cell (1, 2) that misses the oversized line
    // (which runs along y = x) and hits only a subset of local lines.
    let tight_bbox = Aabb3::new([109.0, 209.0, -1.0], [121.0, 221.0, 1.0]).expect("valid bbox");
    let filtered = reader
        .query_and_merge_filtered(SpaceId(0), &tight_bbox, |_| true)
        .expect("query_and_merge_filtered");
    assert!(
        !filtered.is_empty() && filtered.len() < merged.len(),
        "filtered result should drop non-intersecting entities from the loaded tiles"
    );
    for e in &filtered {
        let aabb = e
            .aabb_with_context(reader.tables(), reader.strings())
            .expect("aabb");
        assert!(aabb.intersects(&tight_bbox));
    }

    // Verify accumulated provenance can be fed into Document::save_reusing_from_source.
    let mut doc_copy = orig_doc;
    doc_copy.source_provenance = reader.source_provenance().clone();
    let cfg = PartitionConfig {
        target_tile_entities: 8,
        oversized_diagonal_multiplier: 2.0,
        explicit_tile_extent: Some(100.0),
        stable_cell_size: Some(100.0),
        max_tile_entities: 16,
    };
    let (_saved, stats) = doc_copy
        .save_reusing_from_source_with_config(
            reader.container(),
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("save_reusing_from_source");
    // At minimum Strings, Metadata, Tables, SpatialIndex, and the 2 loaded tiles are reused verbatim.
    assert!(stats.chunks_reused_verbatim >= 6);
}

#[test]
fn frozen_and_hidden_layer_skips_tile_with_zero_reads() {
    let mut doc = Document::new();
    init_base_tables(&mut doc);

    let mut ids = IdGenerator::new(99);
    let entities = doc.spaces.entry(SpaceId(0)).or_default();

    // Visible tile at (0..50, 0..50) on LayerId(0).
    entities.push(Entity {
        common: CommonProps::new(ids.next_id(), 10, LayerId(0)),
        geometry: EntityGeometry::Line {
            start: [10.0, 10.0, 0.0],
            end: [20.0, 20.0, 0.0],
        },
    });
    // Frozen-only tile at (300..350, 300..350) on LayerId(1).
    entities.push(Entity {
        common: CommonProps::new(ids.next_id(), 20, LayerId(1)),
        geometry: EntityGeometry::Line {
            start: [310.0, 310.0, 0.0],
            end: [320.0, 320.0, 0.0],
        },
    });

    let cfg = PartitionConfig {
        target_tile_entities: 4,
        oversized_diagonal_multiplier: 2.0,
        explicit_tile_extent: Some(100.0),
        stable_cell_size: Some(100.0),
        max_tile_entities: 8,
    };
    let (bytes, _) = doc
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("encode");

    let mut reader =
        IndexedReader::open_indexed(CountingRangeSource::new(bytes), Limits::default(), &[])
            .expect("open_indexed");
    reader.container().source().clear_reads();

    let frozen_viewport = Aabb3::new([300.0, 300.0, -1.0], [350.0, 350.0, 1.0]).expect("bbox");
    let is_visible = |layer_id: LayerId| -> bool {
        reader
            .tables()
            .layers
            .iter()
            .find(|l| l.id == layer_id)
            .is_some_and(|l| l.flags.is_visible())
    };

    let matched = reader
        .query_space_tiles(SpaceId(0), &frozen_viewport, is_visible)
        .expect("query_space_tiles");
    assert!(
        matched.is_empty(),
        "tile containing only frozen LayerId(1) must be skipped"
    );

    let merged = reader
        .query_and_merge(SpaceId(0), &frozen_viewport, |id| id != LayerId(1))
        .expect("query_and_merge");
    assert!(merged.is_empty());

    // Zero bytes read from any SpatialTile chunk.
    for entry in &reader.container().toc().chunks {
        if entry.kind == ChunkKind::SpatialTile {
            assert_eq!(reader.container().source().bytes_read_for_entry(entry), 0);
        }
    }

    // Non-finite query bbox is rejected cleanly.
    let nan_bbox = Aabb3 {
        min: [f64::NAN, 0.0, 0.0],
        max: [10.0, 10.0, 10.0],
    };
    assert!(matches!(
        reader.query_space_tiles(SpaceId(0), &nan_bbox, |_| true),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn custom_entity_envelope_transform_and_lazy_blob_cache_loading() {
    let mut doc = Document::new();
    init_base_tables(&mut doc);

    let mut ids = IdGenerator::new(777);
    doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
        common: CommonProps::new(ids.next_id(), 10, LayerId(0)),
        geometry: EntityGeometry::Line {
            start: [500.0, 500.0, 0.0],
            end: [510.0, 510.0, 0.0],
        },
    });

    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        name: "cadf.ext.custom".to_string(),
        version_major: 1,
        version_minor: 0,
    });
    let mut env = CustomEntityEnvelope {
        entity_id: ids.next_id(),
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(0),
        draw_order: 15,
        aabb: Aabb3::new([0.0, 0.0, 0.0], [10.0, 10.0, 1.0]).expect("aabb"),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Affine3D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: b"OPAQUE_CUSTOM_PAYLOAD_V1".to_vec(),
    };
    // Foreign translation by (+500, +500, 0).
    let translate = [
        1.0, 0.0, 0.0, 500.0, //
        0.0, 1.0, 0.0, 500.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ];
    env.apply_foreign_transform(translate, None)
        .expect("foreign transform");
    doc.extensions.custom_entities.push(env);

    doc.blobs.insert(1001, b"FIRST_BLOB".to_vec());
    doc.blobs.insert(2002, b"SECOND_BLOB".to_vec());
    doc.disposable_caches.insert(77, b"THUMBNAIL_77".to_vec());

    let (bytes, _) = doc
        .encode_to_vec(DEFAULT_TEST_CODEC, &SnapshotWriteOptions::default())
        .expect("encode");

    let mut reader =
        IndexedReader::open_indexed(CountingRangeSource::new(bytes), Limits::default(), &[])
            .expect("open_indexed");
    reader.container().source().clear_reads();

    // Old AABB has zero matches; new transformed AABB finds the envelope with 0 tile reads.
    let old_bbox = Aabb3::new([0.0, 0.0, -1.0], [10.0, 10.0, 2.0]).expect("old_bbox");
    let new_bbox = Aabb3::new([495.0, 495.0, -1.0], [515.0, 515.0, 2.0]).expect("new_bbox");
    assert!(reader
        .custom_entities_in_bbox(SpaceId(0), &old_bbox, |_| true)
        .is_empty());
    let found = reader.custom_entities_in_bbox(SpaceId(0), &new_bbox, |_| true);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].payload_bytes, b"OPAQUE_CUSTOM_PAYLOAD_V1");
    assert_ne!(found[0].flags & CUSTOM_ENTITY_FLAG_FOREIGN_TRANSFORMED, 0);

    // Zero tile reads occurred during custom_entities_in_bbox.
    for entry in &reader.container().toc().chunks {
        assert_eq!(reader.container().source().bytes_read_for_entry(entry), 0);
    }

    // load_combined_tile returns both core entities and matching custom entities.
    let tile_ids = reader
        .query_space_tiles(SpaceId(0), &new_bbox, |_| true)
        .expect("query");
    assert_eq!(tile_ids.len(), 1);
    let combined = reader
        .load_combined_tile(tile_ids[0])
        .expect("load_combined_tile");
    assert_eq!(combined.entities.len(), 1);
    assert_eq!(combined.custom_entities.len(), 1);
    assert_eq!(
        combined.custom_entities[0].payload_bytes,
        b"OPAQUE_CUSTOM_PAYLOAD_V1"
    );

    // Lazy load_blob(1001) reads ONLY blob 1001 and leaves blob 2002 + cache 77 untouched.
    reader.container().source().clear_reads();
    let blob1 = reader.load_blob(1001).expect("load_blob(1001)");
    assert_eq!(blob1, b"FIRST_BLOB");
    let mut blobs_read = 0usize;
    for entry in &reader.container().toc().chunks {
        let rb = reader.container().source().bytes_read_for_entry(entry);
        match entry.kind {
            ChunkKind::Blob => {
                if rb > 0 {
                    blobs_read += 1;
                    assert!(reader.source_provenance().contains_key(&entry.chunk_id));
                }
            }
            ChunkKind::DisposableCache => assert_eq!(rb, 0),
            _ => {}
        }
    }
    assert_eq!(blobs_read, 1);

    // Lazy load_disposable_cache(77) reads ONLY cache 77 and records provenance.
    reader.container().source().clear_reads();
    let thumb = reader
        .load_disposable_cache(77)
        .expect("load_disposable_cache(77)");
    assert_eq!(thumb, b"THUMBNAIL_77");
    let cache_entry = reader
        .container()
        .toc()
        .chunks
        .iter()
        .find(|e| e.kind == ChunkKind::DisposableCache)
        .expect("cache entry");
    assert!(
        reader
            .container()
            .source()
            .bytes_read_for_entry(cache_entry)
            > 0
    );
    assert!(reader
        .source_provenance()
        .contains_key(&cache_entry.chunk_id));

    // Error paths: missing blob/cache -> ChunkNotFound; load_tile on Strings -> InvalidData.
    assert!(matches!(
        reader.load_blob(9999),
        Err(Error::ChunkNotFound(_))
    ));
    assert!(matches!(
        reader.load_disposable_cache(9999),
        Err(Error::ChunkNotFound(_))
    ));
    assert!(matches!(
        reader.load_tile(CHUNK_ID_STRINGS),
        Err(Error::InvalidData(_))
    ));
}

#[test]
fn o1_required_extension_gating_and_dos_toctou_limits() {
    let mut doc = Document::new();
    init_base_tables(&mut doc);

    let mut ids = IdGenerator::new(123);
    for i in 0..32 {
        doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
            common: CommonProps::new(ids.next_id(), i + 1, LayerId(0)),
            geometry: EntityGeometry::Line {
                start: [f64::from(i), 0.0, 0.0],
                end: [f64::from(i) + 1.0, 10.0, 0.0],
            },
        });
    }
    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        name: "cadf.ext.proprietary".to_string(),
        version_major: 1,
        version_minor: 0,
    });
    doc.extensions.extensions_required.push(1);

    let (bytes, _) = doc
        .encode_to_vec(DEFAULT_TEST_CODEC, &SnapshotWriteOptions::default())
        .expect("encode");

    // 1. O(1) gating: unsupported required extension must fail before reading any chunk payload.
    let gated_source = CountingRangeSource::new(bytes.clone());
    let gated_reads = gated_source.reads_handle();
    let err = IndexedReader::open_indexed(gated_source, Limits::default(), &[])
        .expect_err("must fail closed on unsupported required extension");
    assert!(matches!(
        err,
        Error::UnsupportedRequiredExtension { id: 1, ref name } if name == "cadf.ext.proprietary"
    ));

    // Confirm with supported extension that open succeeds and record TOC entries + tile chunk_id.
    let mut reader = IndexedReader::open_indexed(
        CountingRangeSource::new(bytes.clone()),
        Limits::default(),
        &["cadf.ext.proprietary"],
    )
    .expect("open with supported extension");
    // Prove O(1) gating: the failed open read ONLY superblock + TOC, 0 bytes from any chunk!
    for entry in &reader.container().toc().chunks {
        let start = entry.offset;
        let end = entry.offset + entry.compressed_len;
        let overlap: u64 = gated_reads
            .borrow()
            .iter()
            .map(|&(rs, re)| re.min(end).saturating_sub(rs.max(start)))
            .sum();
        assert_eq!(
            overlap, 0,
            "O(1) required-extension gating must not read {:?} chunk 0x{:x}",
            entry.kind, entry.chunk_id
        );
    }
    let tile_chunk_id = reader
        .container()
        .toc()
        .chunks
        .iter()
        .find(|e| e.kind == ChunkKind::SpatialTile)
        .expect("tile entry")
        .chunk_id;

    // 2. TOCTOU enforcement on lazy load_tile: mutate source length after open.
    let mutated_len = bytes.len() as u64 + 64;
    reader
        .container()
        .source()
        .set_len_override(Some(mutated_len));
    let toctou_err = reader
        .load_tile(tile_chunk_id)
        .expect_err("load_tile must detect TOCTOU length change");
    assert!(matches!(
        toctou_err,
        Error::ToctouMismatch { current_len, .. } if current_len == mutated_len
    ));

    // 3. Limits::max_hydrated_bytes enforcement on lazy load_tile:
    // Allow open_indexed metadata + R-tree, then cap tightly right below tile uncompressed size.
    let metadata_hydrated = reader.container().hydrated_bytes();
    let tight_limits = Limits {
        max_hydrated_bytes: metadata_hydrated + 16,
        ..Limits::default()
    };
    let mut tight_reader = IndexedReader::open_indexed(
        CountingRangeSource::new(bytes),
        tight_limits,
        &["cadf.ext.proprietary"],
    )
    .expect("open_indexed should fit within metadata hydration budget");
    let budget_err = tight_reader
        .load_tile(tile_chunk_id)
        .expect_err("lazy load_tile must enforce max_hydrated_bytes");
    assert!(matches!(
        budget_err,
        Error::BudgetExceeded {
            resource: "hydrated_bytes",
            ..
        }
    ));
}

#[test]
fn load_combined_tile_isolates_custom_entity_ownership_and_entity_count() {
    let mut doc = Document::new();
    init_base_tables(&mut doc);

    let mut ids = IdGenerator::new(2026);
    doc.extensions.extensions_used.push(ExtensionDecl {
        id: 1,
        name: "cadf.ext.bim".to_string(),
        version_major: 1,
        version_minor: 0,
    });

    // Cell (0, 0): 1 core entity + 1 local CustomEntityEnvelope.
    doc.spaces.entry(SpaceId(0)).or_default().push(Entity {
        common: CommonProps::new(ids.next_id(), 10, LayerId(0)),
        geometry: EntityGeometry::Line {
            start: [10.0, 10.0, 0.0],
            end: [20.0, 20.0, 0.0],
        },
    });
    let local_custom_id = ids.next_id();
    doc.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: local_custom_id,
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(0),
        draw_order: 15,
        aabb: Aabb3::new([12.0, 12.0, 0.0], [18.0, 18.0, 1.0]).expect("aabb"),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Affine3D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: b"LOCAL_CUSTOM".to_vec(),
    });

    // Cell (2, 2): custom-only Tier 1 tile (0 core entities, 1 CustomEntityEnvelope).
    let custom_only_id = ids.next_id();
    doc.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: custom_only_id,
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(0),
        draw_order: 20,
        aabb: Aabb3::new([210.0, 210.0, 0.0], [220.0, 220.0, 1.0]).expect("aabb"),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Affine3D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: b"CUSTOM_ONLY_TILE".to_vec(),
    });

    // Tier 0 oversized CustomEntityEnvelope overlapping BOTH cell (0, 0) and cell (2, 2).
    let oversized_custom_id = ids.next_id();
    doc.extensions.custom_entities.push(CustomEntityEnvelope {
        entity_id: oversized_custom_id,
        extension_id: 1,
        space_id: SpaceId(0),
        layer_id: LayerId(0),
        draw_order: 5,
        aabb: Aabb3::new([-5000.0, -5000.0, 0.0], [5000.0, 5000.0, 1.0]).expect("aabb"),
        envelope_transform: IDENTITY_TRANSFORM,
        transform_policy: TransformPolicy::Affine3D,
        proxy_geometry_ref: None,
        flags: 0,
        refs: Vec::new(),
        payload_bytes: b"OVERSIZED_CUSTOM".to_vec(),
    });

    let cfg = PartitionConfig {
        target_tile_entities: 4,
        oversized_diagonal_multiplier: 2.0,
        explicit_tile_extent: Some(100.0),
        stable_cell_size: Some(100.0),
        max_tile_entities: 8,
    };
    let (bytes, _) = doc
        .encode_to_vec_with_config(
            DEFAULT_TEST_CODEC,
            &SnapshotWriteOptions::default(),
            &cfg,
            ReconcileOptions::default(),
        )
        .expect("encode");

    let mut reader =
        IndexedReader::open_indexed(CountingRangeSource::new(bytes), Limits::default(), &[])
            .expect("open_indexed");

    // 1. Tier 0 oversized tile owns ONLY oversized_custom_id (no leakage of local custom entities).
    let tier0_id = oversized_tile_chunk_id(SpaceId(0));
    let tier0 = reader.load_combined_tile(tier0_id).expect("load tier 0");
    assert!(tier0.entities.is_empty());
    assert_eq!(tier0.custom_entities.len(), 1);
    assert_eq!(tier0.custom_entities[0].entity_id, oversized_custom_id);
    assert_eq!(
        tier0.header.entity_count as usize,
        tier0.entities.len() + tier0.custom_entities.len()
    );

    // 2. Cell (0, 0) Tier 1 tile owns ONLY local_custom_id (no leakage of oversized_custom_id).
    let cell00_bbox = Aabb3::new([5.0, 5.0, -1.0], [25.0, 25.0, 2.0]).expect("bbox");
    let cell00_tiles = reader
        .query_space_tiles(SpaceId(0), &cell00_bbox, |_| true)
        .expect("query cell00");
    let cell00_local_id = *cell00_tiles
        .iter()
        .find(|&&id| id != tier0_id)
        .expect("cell00 local tile");
    let cell00 = reader
        .load_combined_tile(cell00_local_id)
        .expect("load cell00");
    assert_eq!(cell00.entities.len(), 1);
    assert_eq!(cell00.custom_entities.len(), 1);
    assert_eq!(cell00.custom_entities[0].entity_id, local_custom_id);
    assert_eq!(
        cell00.header.entity_count as usize,
        cell00.entities.len() + cell00.custom_entities.len()
    );

    // 3. Cell (2, 2) custom-only Tier 1 tile owns ONLY custom_only_id with entity_count == 1.
    let cell22_bbox = Aabb3::new([205.0, 205.0, -1.0], [225.0, 225.0, 2.0]).expect("bbox");
    let cell22_tiles = reader
        .query_space_tiles(SpaceId(0), &cell22_bbox, |_| true)
        .expect("query cell22");
    let cell22_local_id = *cell22_tiles
        .iter()
        .find(|&&id| id != tier0_id)
        .expect("cell22 local tile");
    let cell22 = reader
        .load_combined_tile(cell22_local_id)
        .expect("load cell22");
    assert!(cell22.entities.is_empty());
    assert_eq!(cell22.custom_entities.len(), 1);
    assert_eq!(cell22.custom_entities[0].entity_id, custom_only_id);
    assert_eq!(cell22.header.entity_count, 1);
}

#[test]
fn corrupt_tile_or_mismatched_blob_does_not_pollute_source_provenance() {
    use cadf::{
        local_tile_chunk_id, ChunkFlags, ChunkInput, CodecId, SnapshotWriter, CHUNK_ID_METADATA,
        CHUNK_ID_TABLES,
    };

    let doc = Document::new();
    let strings_bytes = doc.strings.encode().expect("strings");
    let meta_bytes = doc.metadata.encode().expect("meta");
    let tables_bytes = doc.tables.encode().expect("tables");
    let corrupt_tile_id = local_tile_chunk_id(SpaceId(0), 0);
    let blob_chunk_id = 0x2000_0000_0000_0000u64 | 1001u64;
    // Tagged blob payload for blob_id = 1001.
    let mut blob_payload = Vec::new();
    blob_payload.extend_from_slice(b"CBLB");
    blob_payload.extend_from_slice(&1001u64.to_le_bytes());
    blob_payload.extend_from_slice(b"BLOB_1001");

    let mut writer = SnapshotWriter::with_options(SnapshotWriteOptions::default());
    writer.add_chunk(ChunkInput::New {
        chunk_id: CHUNK_ID_STRINGS,
        kind: ChunkKind::Strings,
        flags: ChunkFlags::NONE,
        codec_id: CodecId::Raw,
        split_width: 1,
        data: &strings_bytes,
        dependencies: Vec::new(),
    });
    writer.add_chunk(ChunkInput::New {
        chunk_id: CHUNK_ID_METADATA,
        kind: ChunkKind::Metadata,
        flags: ChunkFlags::NONE,
        codec_id: CodecId::Raw,
        split_width: 1,
        data: &meta_bytes,
        dependencies: Vec::new(),
    });
    writer.add_chunk(ChunkInput::New {
        chunk_id: CHUNK_ID_TABLES,
        kind: ChunkKind::Tables,
        flags: ChunkFlags::NONE,
        codec_id: CodecId::Raw,
        split_width: 1,
        data: &tables_bytes,
        dependencies: Vec::new(),
    });
    writer.add_chunk(ChunkInput::New {
        chunk_id: corrupt_tile_id,
        kind: ChunkKind::SpatialTile,
        flags: ChunkFlags::NONE,
        codec_id: CodecId::Raw,
        split_width: 1,
        data: b"NOT_A_VALID_SPATIAL_TILE",
        dependencies: Vec::new(),
    });
    writer.add_chunk(ChunkInput::New {
        chunk_id: blob_chunk_id,
        kind: ChunkKind::Blob,
        flags: ChunkFlags::NONE,
        codec_id: CodecId::Raw,
        split_width: 1,
        data: &blob_payload,
        dependencies: Vec::new(),
    });
    let (bytes, _) = writer.write_to_vec().expect("write container");

    let mut reader =
        IndexedReader::open_indexed(CountingRangeSource::new(bytes), Limits::default(), &[])
            .expect("open_indexed");
    let prov_before = reader.source_provenance().len();

    // Corrupt tile payload fails decode and must NOT enter source_provenance.
    assert!(matches!(
        reader.load_tile(corrupt_tile_id),
        Err(Error::InvalidData(_))
    ));
    assert!(!reader.source_provenance().contains_key(&corrupt_tile_id));
    assert_eq!(reader.source_provenance().len(), prov_before);

    // Querying a different blob_id with colliding low-60 bits must fail and NOT record provenance.
    let colliding_missing_id = (1u64 << 60) | 1001u64;
    assert!(matches!(
        reader.load_blob(colliding_missing_id),
        Err(Error::ChunkNotFound(_))
    ));
    assert!(!reader.source_provenance().contains_key(&blob_chunk_id));
    assert_eq!(reader.source_provenance().len(), prov_before);
}

#[cfg(feature = "std")]
#[test]
fn open_indexed_path_roundtrip() {
    let (_doc, bytes) = build_grid_document();
    let path = std::env::temp_dir().join(format!(
        "cadf_v011_indexed_test_{}.cadf",
        std::process::id()
    ));
    std::fs::write(&path, &bytes).expect("write temp cadf");

    let mut reader =
        IndexedReader::open_indexed_path(&path, Limits::default(), &[]).expect("open_indexed_path");
    let viewport = Aabb3::new([0.0, 0.0, -10.0], [90.0, 90.0, 10.0]).expect("bbox");
    let entities = reader
        .query_and_merge(SpaceId(0), &viewport, |_| true)
        .expect("query_and_merge");
    assert_eq!(entities.len(), 5);

    let _ = std::fs::remove_file(&path);
}
