# CADF v0.1 Format Specification & Implementation Ledger

- **Status**: Ratified (Co-Plan Locked 2026-11-28)
- **Umbrella Spec**: `01M8BBS9AY5ERH0S852G06N2F6` (`/cadf/CADF Open Format Ecosystem and Multi-Host Adoption Roadmap`)
- **v0.1 Spec**: `01M8BBS9B7D8AMCWRCJQZ1VJWA` (`CADF v0.1 Format Specification and Embeddable Runtime Engine`)
- **v0.2 Deferred Follow-Up Spec**: `01M8GTQS2KXEB4YQ5AREA8K8XB` (`CADF v0.2 Format Extensions: Append-Log Writer, Archival Codecs, and Extended CAD Entities`)
- **Repository**: `https://github.com/techton7/cadf` (License: `MIT OR Apache-2.0`)

---

## 1. Locked Architectural Decisions

### 1.1 Container & Header Layout (Unified Chunk-Table Spatial SoA Container)

Every `.cadf` file is a single little-endian binary container governed by an 8 KiB sector-aligned dual-slot superblock header at offset `0`, chunk payloads in the body, and a tail Table of Contents (TOC):

```text
[0x0000..0x1000]  Superblock Slot A (4096 bytes)
[0x1000..0x2000]  Superblock Slot B (4096 bytes)
[0x2000..toc_off] Aligned Data Chunks (Tables, Strings, Spatial Tiles, Extensions, R-Tree, Disposable Caches)
[toc_off..eof]    Tail TOC Chunk + Commit Footer
```

- **Dual-Slot 4 KiB Superblock** (both Slot A and Slot B carry identical fixed layouts):
  - `magic: [u8; 4]` = `b"CADF"`
  - `format_major: u16` = `0`, `format_minor: u16` = `1`
  - `generation: u64` (strictly monotonic; `0` means inactive/empty slot)
  - `toc_offset: u64`, `toc_len: u64`, `toc_checksum: u64` (`xxHash3-64`)
  - `flags: u32`:
    - Bit 0 (`0x0001`): `COMPACT_CANONICAL` (zero unreferenced chunks, Slot A active, Slot B zeroed, deterministic byte order)
    - Bit 1 (`0x0002`): `APPEND_LOG` (reserved in v0.1 wire format; activated in v0.2 `01M8GTQS2TH82CBDKM98JM9J9C`)
  - `slot_checksum: u64` (`xxHash3-64` over all preceding bytes in the 4 KiB slot)
- **O(1) Open & Recovery Rule**: Readers read `0x0000..0x2000`, validate `slot_checksum` on both slots, and select the valid slot with the higher `generation`. Backward magic scanning from EOF is forbidden.
- **v0.1 Save Mode**: v0.1 implements **Canonical Compact Atomic Snapshot** exclusively:
  - Unmodified chunks are copied verbatim as raw compressed bytes from the source without re-decompression or re-compression.
  - Durable writes use temp-file beside target, 1 MiB chunked writes with cooperative cancellation, `F_FULLFSYNC` on macOS (falling back to `fsync` on Apple SMB `errno 45 / ENOTSUP`), optional `.bak` hard-link fallback, and Windows AV/OneDrive backoff rename retries (`~10ms..2s`).
  - No-op or unrelated edits produce byte-identical output for untouched chunks and canonical files.

### 1.2 Storage Abstraction, Safety, and DoS Budgets

- **Core Crate Guarantees**: `#![forbid(unsafe_code)]`, `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`, `no_std + alloc` core with `std` feature for desktop I/O.
- **WASM / Desktop Portability**: All readers consume a unified `ChunkSource::read_range(offset: u64, len: usize)` trait (backed by `File`/`pread`/optional `mmap` on desktop, and byte slices/OPFS/HTTP `Range` on `wasm32-unknown-unknown`).
- **Multi-Layered DoS Guards**:
  - Every allocation driven by untrusted input MUST use `try_reserve_exact` and fail cleanly with `Error::BudgetExceeded` or `Error::OutOfMemory`.
  - Pre-open file size cap, per-chunk compressed/uncompressed cap, `take(declared_len + 1)` decompression bomb guard (aborts 1 byte past declared size), cumulative repeated-reference hydration cap, explicit CPU work budget (`pay(&mut work)`), non-recursive graph traversal, and checked `u64 -> usize` conversion for 32-bit WASM targets.
  - TOCTOU check verifies source length has not mutated unexpectedly during open/preview sequences.
- **Authoritative vs. Disposable Sections**:
  - Disposable `cache` chunks (thumbnails, previews) are marked `CHUNK_FLAG_DISPOSABLE`, excluded from canonical hashes/diffs, and omitted on save budget pressure so saves never fail due to cache size.

### 1.3 Compression Codec Contract

Each chunk header carries a 1-byte `codec_id`:

| `codec_id` | Codec | Status | Dependencies & Safety | Bit-Exactness |
|---|---|---|---|---|
| `0` | `Raw` (uncompressed) | **v0.1 Mandatory** | 0 dependencies, `no_std+alloc`, `#![forbid(unsafe_code)]` | Exact |
| `1` | `ByteStreamSplit + lz4_flex` block | **v0.1 Default** (`default` feature) | `lz4_flex` (`default-features = false`, `features = ["alloc", "safe-encode", "safe-decode", "checked-decode"]`, 0 transitive deps, pure Rust, WASM encode+decode) | 100% IEEE-754 bit-exact (`-0.0`, subnormals, all payloads preserved via bijective 8-lane byte transpose) |
| `2` | `Pcodec` (`pco` standalone, numeric arrays) | **Deferred to v0.2** (`01M8GTQS31XPMNCVRB662EV92G`) | Reserved wire ID in v0.1; v0.1 reader rejects unknown codec cleanly | Bit-exact |
| `3` | `Zstd` (native `zstd` / WASM `ruzstd`) | **Deferred to v0.2** (`01M8GTQS31XPMNCVRB662EV92G`) | Reserved wire ID in v0.1; v0.1 reader rejects unknown codec cleanly | Bit-exact |

- **Large Coordinate Precision Rule**: Disk chunks store exact IEEE-754 `f64` world coordinates verbatim (shared exponent/high-order bytes compress via `ByteStreamSplit + lz4_flex`). Tile headers additionally store `rtc_origin: [f64; 3]` strictly for caller GPU `f32` rebasing (`tricore`), avoiding `(x - c) + c` 1 ULP round-trip drift.

### 1.4 Core Tables, Entity Identifiers, and 2D/3D SoA Schema (v0.1 Vertical Slice)

- **String Interning**: Global canonical UTF-8 `STRINGS` chunk. All tables and entities reference strings by `StringId(u32)`. Non-UTF-8 host strings (`wchar_t` UTF-16/UTF-32) are normalized to UTF-8 at adapter boundaries.
- **Persistent Entity Identifiers**: Random nonzero `EntityId(u64)` (generated via deterministic seeded `splitmix64` in tests or entropy in sessions) to prevent counter merge conflicts while mapping 1:1 to ARX/BRX `AcDbHandle` (`u64`).
- **v0.1 Mandatory Tables**:
  1. `Metadata` (drawing units, linear/angular precision, default scales, creation/update metadata, custom key-value properties)
  2. `Strings` (UTF-8 interned symbol pool)
  3. `Layer` (`layer_id: u32`, name, color, linetype, lineweight, flags: off/frozen/locked/plottable)
  4. `Linetype` (`linetype_id: u32`, name, description, dash/gap lengths)
  5. `TextStyle` (`text_style_id: u32`, name, font family/file, fixed height, width factor, oblique angle)
  6. `BlockDefinition` (`block_id: u32`, name, base point `[f64; 3]`, local `aabb_f64`, dedicated space chunk references)
  7. `Layout` (`space_id: u32`, `ModelSpace` or named `PaperSpace`, page setup/extents, active flags)
- **v0.1 Mandatory Entities (12 Core + Custom Envelope)**:
  - **2D Planar SoA (`(x, y)` `f64` columns + scalar `elevation: f64` + sparse `extrusion_normal: [f64; 3]` sidecar omitted when `(0, 0, 1)`)**:
    1. `LwPolyline` (vertices `(x, y)`, sparse `bulge`, sparse `start_width`/`end_width`, closed flag, `elevation`)
    2. `Hatch` (boundary loops with bulge vertices, pattern name/angle/scale or solid fill, `elevation`)
  - **3D SoA (`(x, y, z)` `f64` columns + sparse `extrusion_normal` where applicable)**:
    3. `Point`
    4. `Line`
    5. `Circle` (center, radius, sparse normal)
    6. `Arc` (center, radius, start/end angles in radians CCW, sparse normal)
    7. `Ellipse` (center, major axis vector, minor ratio, start/end params, sparse normal)
    8. `Polyline3d` (3D vertices, closed flag)
    9. `Spline` (degree capped at `MAX_DEGREE = 64`, knots, control points, sparse weights, periodic/closed flags)
    10. `Text` (position, alignment point, height, rotation, text string ID, style ID, alignment enums)
    11. `MText` (position, width, height, rotation, text string ID, style ID, attachment point)
    12. `BlockInsert` (block ID, insertion point, scale `[f64; 3]`, rotation, sparse normal, MINSERT rows/cols/spacing)
  - **Opaque Custom Entity**:
    13. `CustomEntityEnvelope` (see Section 1.6)
- **Common Entity Columns**: `entity_id: u64`, `draw_order: u32`, `layer_id: u32`, `flags: u16` (visibility, by-layer/by-block bits), plus sparse sidecar columns for `color`, `linetype_id`, `lineweight`, `ltscale`, `transparency` so default ByLayer values cost zero per-entity overhead.

### 1.5 Space-Scoped 2-Tier Spatial Tiling & Draw-Order Preservation

- **Space Isolation**: Entities are partitioned independently per `Space` (`ModelSpace`, each `PaperSpace` `Layout`, and each `BlockDefinition`). Primary chunks are never partitioned by layer.
- **2-Tier Size-Bucketed Spatial Partitioning**:
  - **Tier 0 (`OVERSIZED / UNBOUNDED` chunk per Space)**: Holds entities whose AABB diagonal exceeds `2x` target tile extent (or crosses `> 4` leaf tiles), plus unbounded entities (`Ray`/`XLine` when added in v0.2). Prevents giant entities from bloating local tile MBRs. Authoritative entities are never geometrically split across tiles.
  - **Tier 1 (Hilbert Local Tiles)**: Local entities clustered by Hilbert curve key of AABB centroid into tiles targeting ~1,000–4,000 entities (~64–256 KiB uncompressed).
  - **Tile Header**: `space_id`, `tier`, `entity_count`, `aabb_f64: [f64; 6]`, `rtc_origin: [f64; 3]`, `layer_summary` (compact bitmask for first 256 layers + sorted overflow layer ID list so frozen/hidden layers skip whole tiles), `codec_id`, `uncompressed_len`, `xxHash3-64`.
- **Intra-Tile Draw-Order Sort**: Entities inside every tile are physically sorted by **`(draw_order: u32, entity_id: u64)`** ascending. Rendering `K` visible tiles performs a deterministic K-way merge (preserving exact `ACAD_SORTENTS` / `Hatch` / `Wipeout` painter's order) while keeping intra-tile `draw_order` deltas monotonic for compression.
- **Spatial Index**: Each Space stores a flat, pointerless **Packed Hilbert R-tree** chunk indexing Tier 1 tile MBRs and byte offsets for sub-linear viewport culling and HTTP `Range` partial loads.

### 1.6 Extension Preservation & Cross-Version Safety Invariants

Every conformant reader and writer MUST enforce all five binary invariants without parsing opaque extension payloads:

1. **O(1) Capability Gating**: Tail TOC lists `extensions_used: Vec<ExtensionDecl>` and `extensions_required: Vec<u16>` (strict subset of `extensions_used`). Readers encountering an unsupported entry in `extensions_required` fail closed in O(1).
2. **`CustomEntityEnvelope` (Prevents Stale R-Tree Bounding Boxes)**:
   - Core-readable header: `entity_id: u64`, `extension_id: u16`, `space_id: u32`, `layer_id: u32`, `draw_order: u32`, `aabb_f64: [f64; 6]`, `envelope_transform: [f64; 16]`, `transform_policy: u8` (`Immutable = 0 | Rigid2D = 1 | Affine3D = 2 | InvalidateOnTransform = 3`), `proxy_geometry_ref: Option<ChunkRef>`, `flags: u16` (including `FLAG_FOREIGN_TRANSFORMED`), `refs: Vec<TypedRef>`, and opaque `payload_bytes`.
   - Writers that modify a transformable envelope MUST leave `payload_bytes` untouched, update `envelope_transform`, recompute `aabb_f64`, set `FLAG_FOREIGN_TRANSFORMED`, and rebuild tile AABBs and the Packed Hilbert R-tree from all live core entities and all live `CustomEntityEnvelope.aabb_f64`.
3. **Binding Header & Writer GC (Prevents Orphaned Extensions)**:
   - Every extension record declares `binding_kind`: `DocumentScoped` | `EntityAttached { target_id: u64, on_delete }` | `MultiEntityAttached { target_ids: Vec<u64>, on_any_delete }`, with `on_delete ∈ { CascadeDelete = 0, OrphanPreserve = 1, RejectDelete = 2 }`.
   - On save, writers enforce `on_delete` against live `EntityId`s and drop unreferenced extension blobs automatically.
4. **Geometry Fingerprint (Prevents Silent Binding Desync)**:
   - Entity-attached extension headers store `target_fingerprint: u64` (`xxHash3-64` of the target entity's canonical geometry + transform at last sync) and `on_target_modify ∈ { PreserveAndFlagStale = 0, DropExtension = 1, LockTargetGeometry = 2 }`.
   - When an older editor modifies a linked core entity under `PreserveAndFlagStale`, it preserves the extension payload, leaves `target_fingerprint` unchanged, and sets `FLAG_STALE_BINDING` so the owning editor deterministically detects drift on reopen.
5. **Typed `refs[]` Table (Prevents `PURGE` Corruption)**:
   - Both `CustomEntityEnvelope` and `ExtensionChunkHeader` declare core-readable `refs: Vec<(RefKind: u8, RefStrength: Hard | Soft, target_id: u64)>` (`RefKind ∈ { Layer, BlockDef, Linetype, TextStyle, DimStyle, Entity, BlobHash }`).
   - `PURGE` and table deletion routines MUST compute iterative (non-recursive, cycle-safe) reachability across all `Hard` refs in both core and unknown extensions; `cadf verify` checks 100% referential integrity in O(E).

---

## 2. Explicit Scope Boundaries

| Boundary | Owner | Responsibilities |
|---|---|---|
| **Own Scope (`cadf` v0.1)** | `01M8BBS9B7` (`cadf` crate + CLI) | Binary container wire format, Dual-Slot superblock, Tail TOC, `ChunkSource`, `Raw` + `ByteStreamSplit-LZ4` codecs, Canonical Compact Atomic Snapshot writer (`safe_write`), v0.1 tables & 12+1 SoA schema, 2-Tier Hilbert spatial tiling + Packed R-tree, 5 extension-preservation invariants, `cadf verify`/`doctor`/`inspect`/`diff` CLI, mutation fuzz & crash-injection test suites. |
| **Caller Responsibility (`TechtonCAD`)** | `01M8BBS9BG` (`phase-1-techtoncad`) | Decoupling transient editor state (snap caches, selection, Undo/Redo, GPU buffers) from `cadf` documents; subtracting tile `rtc_origin` when uploading `f32` vertices to `tricore`; managing live session autosave triggers and UI conflict prompts. |
| **Caller Responsibility (Host CAD Adapters)** | `01M8BBS9BS` & `01M8BBS9C` (`phase-2`/`phase-3`) | Mapping `EntityId(u64)` <-> `AcDbHandle`; UTF-16/UTF-32 <-> UTF-8 conversion; ARX/BRX `lockDocument`, command/app context marshaling, `AcDbEntity::close()` discipline, `QSAVE`/`DBMOD` reactor hooks, and `ACAD_SORTENTS` extraction into `draw_order: u32`. |
| **Deferred to v0.2** | `01M8GTQS2K` (linked below) | In-place append-log writer (`APPEND_LOG`), archival codecs (`Pcodec`, `Zstd`), and extended entities (`Dimension`, `DimStyle`, `Viewport`, `Leader`, `MLeader`, `Table`, `Ray`, `XLine`). |

---

## 3. Deferred to v0.2 Tracking Table (Explicit Links)

All deferred capabilities have pre-reserved wire slots in v0.1 so v0.2 introduces zero breaking changes to the v0.1 container framing:

| Deferred Capability | v0.1 Wire Reservation | Tracking `ah work` UID | Depends On |
|---|---|---|---|
| **v0.2 Follow-Up Umbrella Spec** | Minor version bump `0.2` / feature flags | `01M8GTQS2KXEB4YQ5AREA8K8XB` (`01M8GTQS2K`) | `01M8BBS9B7` |
| **In-Place Append-Log Writer & Auto-Compaction (`>= 64 MiB` local files)** | Superblock Slot A/B + `flags` bit `APPEND_LOG (0x0002)` + `prev_toc_offset` | `01M8GTQS2TH82CBDKM98JM9J9C` (`01M8GTQS2T`) | `01M8GTPXNB` |
| **Optional Archival Codecs (`codec_id=2` Pcodec, `codec_id=3` Zstd)** | Chunk header `codec_id` values `2` and `3` | `01M8GTQS31XPMNCVRB662EV92G` (`01M8GTQS31`) | `01M8GTPXNB` |
| **Extended CAD Entities (`Dimension`, `DimStyle`, `Viewport`, `Leader`, `MLeader`, `Table`, `Ray`, `XLine`)** | Table/Entity tag ranges + Tier 0 `OVERSIZED/UNBOUNDED` chunk slot | `01M8GTQS394H32TCQ6BEP7A8XD` (`01M8GTQS39`) | `01M8GTQS18` |

---

## 4. v0.1 Implementation Slices (`ah work` Mapping)

| Slice | Phase | `ah work` UID | Scope |
|---|---|---|---|
| **Slice 1.1** | `phase-1` | `01M8GTPXN0G3YNKG32CFZ74XHH` (`01M8GTPXN0`) | Container framing, Dual-Slot 4 KiB superblock, Tail TOC, `ChunkSource::read_range`, `xxHash3-64` checksums, layered DoS budgets |
| **Slice 1.2** | `phase-1` | `01M8GTPXNBY873XEE1HCGQF3ZV` (`01M8GTPXNB`) | `codec_id = 0` (`Raw`) + `codec_id = 1` (`ByteStreamSplit + lz4_flex`), verbatim raw-chunk reuse, `safe_write` atomic snapshot durability |
| **Slice 1.3** | `phase-1` | `01M8GTQS181SSSE2QDBMACDQR9` (`01M8GTQS18`) | UTF-8 `STRINGS` + 7 core tables, 12 core entities (2D/3D SoA split), 2-Tier Hilbert spatial tiling, intra-tile `(draw_order, entity_id)` sort, `rtc_origin`, layer bitmask, Packed Hilbert R-tree |
| **Slice 1.4** | `phase-1` | `01M8GTQS1HFBV8XJPG3R11YNXC` (`01M8GTQS1H`) | `extensionsUsed`/`extensionsRequired`, `CustomEntityEnvelope`, `binding_kind`/`on_delete` GC, `target_fingerprint`/`on_target_modify`, typed `Hard`/`Soft` `refs[]` purge protection |
| **Slice 2.1** | `phase-2` | `01M8GTQS1T37B5H77A75CV5D2C` (`01M8GTQS1T`) | `cadf verify`/`doctor`/`inspect`/`diff` CLI, deterministic mutation fuzzer (zero caught panics), crash-injection tests, mixed-version round-trip fixtures |

---

## 5. Failure-Mode Verification Assertions

Every slice is complete only when all corresponding failure-mode assertions execute and pass:

1. **Torn Superblock & Corrupt Payload Recovery (`01M8GTPXN0`, `01M8GTPXNB`)**:
   - Corrupting Slot B (partial write / flipped byte) while Slot A is valid selects Slot A in O(1) with zero scan errors; corrupting both slots returns `Error::CorruptSuperblock`.
   - Injecting `b"CADF"` magic bytes inside compressed chunk payloads cannot hijack superblock or TOC resolution.
   - Stopping `safe_write` at `TempWritten` and `BackupWritten` preserves a readable prior file with zero data loss.
2. **IEEE-754 Bit-Exactness & Large Coordinates (`01M8GTPXNB`, `01M8GTQS18`)**:
   - Round-tripping `-0.0_f64`, subnormals, `500000.123456789_f64`, and rotated non-decimal trig coordinates through `codec_id = 1` (`ByteStreamSplit + lz4_flex`) matches `f64::to_bits()` identically.
   - `f64::NAN` and `f64::INFINITY` coordinates in untrusted inputs are rejected by the validator rather than silently snapped to `0.0`.
3. **Adversarial DoS & WASM Panic Parity (`01M8GTPXN0`, `01M8GTQS1T`)**:
   - A decompression bomb claiming `uncompressed_len = 1024` that expands to `1025+` bytes is aborted immediately via `take(declared + 1)` without allocating beyond cap.
   - Repeated chunk/blob references exceeding the cumulative hydration budget fail with `Error::BudgetExceeded`.
   - 32-bit `usize` multiplication overflows (`count * stride`) fail cleanly before allocation.
   - Deterministic mutation fuzzer (truncations, bit flips, swapped runs, 4 KiB tail garbage, AND inner-payload mutations with recomputed outer checksums) passes with **0 unwind panics and 0 caught panics** (verified via panic-hook counter for `wasm32` parity).
4. **Spatial Partitioning vs. Draw-Order & Spanning Entities (`01M8GTQS18`)**:
   - A 10 km spanning `Line` placed alongside dense 1 m local entities is routed to Tier 0 (`OVERSIZED`) and does not expand any Tier 1 leaf tile MBR; zooming onto an unrelated local area loads only intersecting Tier 1 tiles plus Tier 0.
   - A `Hatch` (`draw_order = 10`), `Line` (`draw_order = 20`), and masking entity (`draw_order = 30`) across multiple spatial tiles reconstruct exact order `[10, 20, 30]` via K-way merge after partial viewport loading.
   - A tile whose `layer_summary` contains only frozen/hidden layers is skipped without decompressing its payload.
5. **Cross-Version Unknown Extension Round-Trip (`01M8GTQS1H`, `01M8GTQS1T`)**:
   - **Required gating**: File declaring an unknown extension in `extensions_required` fails closed on open in O(1) before reading entity chunks.
   - **Stale R-tree defense**: Simulated older editor transforms a `Transformable` `CustomEntityEnvelope` and re-saves; `payload_bytes` are preserved byte-for-byte, `FLAG_FOREIGN_TRANSFORMED` is set, and the rebuilt R-tree locates the entity at its new AABB (and no longer at its old AABB).
   - **Orphan GC & Stale Binding**: Deleting a core entity attached to a `CascadeDelete` extension removes the extension and its unreferenced blob on save; editing geometry of a `PreserveAndFlagStale` target preserves the extension, sets `FLAG_STALE_BINDING`, and fails `stored_fingerprint == current_fingerprint` on reopen.
   - **PURGE Protection**: Running `PURGE` in an older editor retains a layer and block definition referenced only by a `Hard` entry in an unknown extension's `refs[]` table (including cyclic hard-owner graphs), while purging truly unreferenced tables.
6. **Deterministic Canonical Output & Chunk Reuse (`01M8GTPXNB`, `01M8GTQS1T`)**:
   - Saving an unchanged document produces byte-identical `.cadf` output.
   - Modifying entities in Tile 3 copies compressed bytes for Tiles 1, 2, and 4 verbatim (verified by instrumentation counter: 0 re-decompressions / 0 re-compressions of untouched tiles).
   - `cadf diff` produces stable, panic-free structural diffs ignoring disposable `cache` chunks.

---

## 6. v0.1.1 Runtime Addendum (Backwards-Compatible, Zero Wire Changes)

`v0.1.1` keeps the CADF `0.1` binary wire format unchanged while strengthening runtime spatial indexing, partial loading, and chunk reuse:

1. **Context-Aware Entity AABB (`Entity::aabb_with_context`)**:
   - `BlockInsert` bounds transform the referenced `BlockDefinition::local_aabb` through `base_point`, non-uniform `scale`, `rotation`, `position`, and `MINSERT` (`rows`/`cols`/`row_spacing`/`col_spacing`) arrays; `Text` bounds incorporate `TextStyle` width/height and string length from `StringPool`.
   - `Document` saving and `partition_space_*_with_context` use context-aware AABBs so Tier 1 MBRs and Tier 0 oversized classification reflect true rendered extents.
2. **Stable Hilbert Prefix Bucketing (`PartitionConfig::stable_cell_size`, `max_tile_entities`)**:
   - Tier 1 local entities are bucketed by power-of-2 quantized world grid cells with deterministic `tile_slot` derivation (`local_tile_chunk_id(space_id, tile_slot)`), preventing localized insertions or deletions from shifting unrelated tile chunk IDs and preserving verbatim compressed-chunk reuse.
3. **High-Level Lazy Partial Reader (`IndexedReader<S: ChunkSource>`)**:
   - `IndexedReader::open_indexed` (and `open_indexed_path` under `std`) enforces O(1) superblock recovery, TOCTOU checks, and O(1) `extensions_required` gating, eagerly decoding only `Strings`, `Metadata`, `Tables`, `Extension`, and per-space `SpatialIndex` (`PackedRTree`) chunks while reading **0 bytes** of `SpatialTile`, `Blob`, or `DisposableCache` payloads.
   - `query_space_tiles` performs zero-I/O viewport and frozen/hidden layer culling (prepending any Tier 0 `Oversized` chunk); `load_tile`, `load_combined_tile`, `query_and_merge`, `query_and_merge_filtered`, `load_blob`, and `load_disposable_cache` lazily decode only requested chunks while accumulating `ChunkProvenance` for verbatim reuse.
