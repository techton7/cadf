# CADF v0.2 Phase 1 Specification & Implementation Ledger (Storage & Archival Codecs)

- **Status**: Ratified (Isolated Worktree Track `feat/v0.2-storage-codecs`, 2026-11-29)
- **Parent Spec**: `01M8GTQS2KXEB4YQ5AREA8K8XB` (`CADF v0.2 Format Extensions: Append-Log Writer, Archival Codecs, and Extended CAD Entities`)
- **In-Scope Tasks (Phase 1 ONLY)**:
  - `01M8GTQS2TH82CBDKM98JM9J9C` (`01M8GTQS2T`): In-Place Append-Log Writer and Auto-Compaction (64 MiB+ Local Files)
  - `01M8GTQS31XPMNCVRB662EV92G` (`01M8GTQS31`): Optional Archival Codecs (`codec_id=2` Pcodec, `codec_id=3` Zstd)
- **Explicitly Deferred (Out of Scope)**: `01M8GTQS394H32TCQ6BEP7A8XD` (`01M8GTQS39` Extended CAD Entities) remains `draft`/held until TechtonCAD completes `cadf.draft.*` dogfooding.
- **v0.1 Compatibility Rule**: `FormatVersion(0, 1)` is retained on `APPEND_LOG` and archival-codec containers so v0.1.1 readers open `APPEND_LOG` containers seamlessly and reject unsupported archival codecs cleanly with `Error::UnsupportedCodec`.

---

## 1. `01M8GTQS2T` — In-Place Append-Log Writer & Auto-Compaction

### 1.1 Wire Format (100% v0.1.1 Reader Compatible)

- **Superblock Flags**: `APPEND_LOG` commits set `SuperblockFlags::APPEND_LOG (0x0002)` and MUST clear `SuperblockFlags::COMPACT_CANONICAL (0x0001)`. `verify_container` rejects `COMPACT_CANONICAL | APPEND_LOG` combined as an error.
- **Trailing Commit Footer (`COMMIT_FOOTER_LEN = 48` bytes, immediately at `toc_offset + toc_len`)**:
  - `0..4`: `magic = b"CFTR"` (`COMMIT_FOOTER_MAGIC`)
  - `4..6`: `version: u16 = 1` (`COMMIT_FOOTER_VERSION`)
  - `6..8`: `reserved: u16 = 0`
  - `8..16`: `generation: u64` (matches active superblock `generation`)
  - `16..24`: `prev_toc_offset: u64` (matches active superblock `prev_toc_offset`)
  - `24..32`: `toc_offset: u64` (matches active superblock `toc_offset`)
  - `32..40`: `toc_len: u64` (matches active superblock `toc_len`)
  - `40..48`: `footer_checksum: u64` (`xxh3_64` over bytes `0..40`)
- **O(1) Location**: Located directly at `active_superblock.toc_offset + active_superblock.toc_len`. Backward EOF scanning remains forbidden.

### 1.2 Two-Phase Commit, Fallback, and Auto-Compaction Protocol (`src/append_log.rs`, `std`)

1. **Sharing Violation Fallback**: Opening/writing/syncing the target in-place (`OpenOptions::read(true).write(true)`) checks for `ErrorKind::PermissionDenied` or Windows `raw_os_error() == Some(32 | 33)` (`ERROR_SHARING_VIOLATION` / `ERROR_LOCK_VIOLATION`). On conflict (or test hook `simulate_sharing_violation`), the writer falls back transparently to verbatim-chunk `SnapshotWriter` + `safe_write` (`COMPACT_CANONICAL`, Slot A `generation + 1`, Slot B zeroed).
2. **Dead-Byte Accounting & Auto-Compaction Gate**:
   - `projected_dead_bytes = projected_file_len.saturating_sub(SUPERBLOCK_TOTAL_LEN + live_chunk_bytes + live_toc_bytes + footer_bytes)`.
   - `payload_len = projected_file_len.saturating_sub(SUPERBLOCK_TOTAL_LEN)`.
   - If `clean_save == true` OR (`payload_len > 0` AND `projected_dead_bytes * 100 > payload_len * max_dead_ratio_percent`, default `25`) OR (`min_append_file_bytes` threshold not met when configured): execute full verbatim-chunk compaction via `SnapshotWriter` + `safe_write` (`COMPACT_CANONICAL`, `prev_toc_offset = 0`, `generation + 1`).
3. **Phase 1 (Append + Sync)**:
   - Seek to EOF, pad to 8-byte alignment, append ONLY dirty/new chunks (untouched chunks retain their exact on-disk `ChunkEntry` with 0 bytes copied/read), pad to 8-byte alignment, append new `Toc` + 48-byte `CommitFooter`, then call durable `sync_file` (`File::sync_all()` with Apple SMB `Unsupported -> sync_data()` fallback).
4. **Phase 2 (Alternating Slot Flip + Sync)**:
   - Write new 4 KiB `SuperblockSlot` (`generation = active.generation + 1`, `flags = APPEND_LOG`, `prev_toc_offset = active.toc_offset`) into the **inactive** 4 KiB slot (`0x1000` if Slot A active, `0x0000` if Slot B active), then call durable `sync_file`.
5. **Verifier & Doctor Integration**:
   - When `flags.contains(APPEND_LOG)`, `verify_container` validates the 48-byte `CommitFooter` at `toc_offset + toc_len` (magic, version, checksum, and field equality with active superblock).
   - `doctor_container` excludes the valid 48-byte `CommitFooter` from `dead_bytes` and reports compaction recommendations when dead bytes exceed 25%.

---

## 2. `01M8GTQS31` — Optional Archival Codecs (`codec_id=2` Pcodec, `codec_id=3` Zstd)

### 2.1 Cargo Feature Matrix (`Cargo.toml`)

- `default = ["std", "lz4"]` (v0.1 core unchanged; `--no-default-features` remains `no_std + alloc` with 0 compression deps)
- `codec-pco = ["std", "dep:pco"]`: `pco = "1.1"` (`Apache-2.0`, pure Rust, 0 C deps, desktop + `wasm32-unknown-unknown`; requires `std` because `pco` uses portable `std`)
- `codec-zstd = ["dep:ruzstd"]`: `ruzstd = { version = "0.9", default-features = false, features = ["hash"] }` (`MIT`, pure Rust, `no_std + alloc` + `wasm32-unknown-unknown` + desktop, 0 C deps; encoder MUST only pass `CompressionLevel::Fastest` because higher levels are `unimplemented!()` in `ruzstd 0.9.1`)
- `codec-zstd-native = ["std", "dep:zstd"]`: `zstd = "0.13"` (`BSD-3-Clause`, native C `libzstd` under `[target.'cfg(not(target_arch = "wasm32"))'.dependencies]` so `wasm32-unknown-unknown --all-features` compiles cleanly; provides level 3+ archival compression on desktop while emitting 100% RFC 8878 frames decodable by `ruzstd`)

### 2.2 `codec_id = 2` (`Pcodec`) Wire Framing & Bomb Guard

Self-contained 1-byte mode tag at byte `0` (zero cross-feature dependency on `lz4`/`zstd`):

- `0x00`: `RawFallback` — verbatim uncompressed bytes (empty/unaligned/non-numeric payloads)
- `0x01`: `F64` — `pco::standalone` over LE `f64` array (`len % 8 == 0`, default when `split_width == 8` and not `CSPT`)
- `0x02`: `U64`, `0x03`: `U32`, `0x04`: `I64`, `0x05`: `F32`, `0x06`: `U8` — typed standalone `pco` streams (`encode_pco_typed` / `PcoDtype`)
- `0x10`: `SpatialTileSoA` — auto-selected for valid `CSPT` + `CTIL` `SpatialTile` chunks: bijectively extracts `entity_ids: [u64]`, `draw_orders: [u32]`, `layer_ids: [u32]`, unsplits `xs_2d`/`ys_2d`/`xs_3d`/`ys_3d`/`zs_3d` back to `Vec<f64>`, compresses each numeric column via `pco::standalone::simple_compress`, stores non-numeric header/descriptor/sparse residual verbatim, and reconstructs the bit-identical `SpatialTile` buffer on decode.
- **Bomb Guard**: Decode MUST use `pco::standalone::simple_decompress_into::<T>(src, &mut dst)` into a `try_vec_with_capacity(expected_elems + 1)` buffer; if `!progress.finished || progress.n_processed > expected_elems` -> `Error::BudgetExceeded`; if `progress.n_processed < expected_elems` -> `Error::InvalidData`.

### 2.3 `codec_id = 3` (`Zstd`) Wire Framing & Bomb Guard

- Raw RFC 8878 Zstd frame bytes (zero extra wrapper header; interoperable between `zstd` native and `ruzstd` WASM/`no_std`).
- **Bomb Guard**: `ruzstd` caps `max_window_size` against `limits.max_chunk_uncompressed_len.max(8 MiB).min(128 MiB)` and decodes into a `declared_len + 1` buffer, aborting 1 byte past `declared_uncompressed_len` with `Error::BudgetExceeded` and verifying single-frame EOF. Native `zstd` decoder likewise enforces `take(declared_len + 1)` and exact length equality.

---

## 3. Failure-Mode Verification Assertions

1. **Append-Log Crash Injection (`01M8GTQS2T`)**:
   - `AppendCrashPoint::TornChunkAppend`, `TornTocAppend`, `AfterAppendBeforeSlotFlip`, and `DuringSlotFlipTornSlot` all recover the exact prior generation in O(1) via `select_active_superblock`, pass `verify_container`, and preserve all prior entities and extensions untouched.
2. **Sharing Violation & Auto-Compaction (`01M8GTQS2T`)**:
   - Simulated `ERROR_SHARING_VIOLATION` transparently falls back to `safe_write` atomic snapshot (`COMPACT_CANONICAL`) with zero data loss.
   - Repeated single-tile appends crossing `> 25%` dead bytes (and explicit `clean_save = true`) trigger automatic verbatim-chunk compaction back to `COMPACT_CANONICAL` with `dead_bytes == 0` and `chunks_encoded == 0` for untouched tiles.
   - Valid `APPEND_LOG` file passes `verify_container` and validates `CommitFooter`; tampering with `CommitFooter` checksum or generation fails `verify_container`.
3. **Archival Codecs Bit-Exactness, Bomb Guards, Interop & Benchmarks (`01M8GTQS31`)**:
   - `codec_id = 2` (`Pcodec`) preserves IEEE-754 `f64::to_bits()` identically for `-0.0`, `+0.0`, subnormals, large civil coordinates (`500000.123456789`), rotated non-decimal CAD geometry, and `SpatialTileSoA` (`0x10`) round-trip.
   - `codec_id = 3` (`Zstd`) cross-interop test proves frames encoded by native `zstd` decode identically via `ruzstd` and vice versa.
   - Both `codec_id = 2` and `codec_id = 3` reject decompression bombs expanding 1 byte past `declared_uncompressed_len` with `Error::BudgetExceeded` without unbounded allocation.
   - Deterministic benchmark test prints and asserts compression ratios (`codec_id = 2` Pcodec on numeric CAD tiles and `codec_id = 3` Zstd on text/string/blob chunks vs `codec_id = 1` LZ4 and `codec_id = 0` Raw).
   - Feature matrix compile & test: `--no-default-features`, `--no-default-features --features codec-zstd`, `--features codec-pco`, `--all-features`, and `wasm32-unknown-unknown` (`--no-default-features --features lz4,codec-zstd`, `--features codec-pco,codec-zstd`, and `--all-features`).
