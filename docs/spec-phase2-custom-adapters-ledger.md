# CADF Phase 2 Specification & Implementation Ledger (Custom Adapter SDK & 4-Host Verification)

- **Status**: Ratified (Manager Dispatch `#99`, Isolated Worktree Track `feat/phase2-custom-adapters`, 2026-11-29)
- **Parent Spec**: `01M8BBS9BS` (`Host-Neutral CADF Custom Adapter SDK and 4-Host Verification`)
- **In-Scope Tasks (`ah work`)**:
  - `S1` — `01M8KMKBDVHMB13GJRQDVWFYN2` (`01M8KMKBD`, `phase-1`): Workspace Setup, Host-Neutral Semantic Diff, and `cadf-adapter` Crate
  - `S2` — `01M8KMKBE3MKWN3H7F9NCJZAKS` (`01M8KMKBE3`, `phase-1`): Batch C-ABI Crate (`cadf-ffi`), `cbindgen` `cadf.h`, and C99 and C++17 ABI Test Harness
  - `S3` — `01M8KMKBEB27W0EYJ8519W07WK` (`01M8KMKBEB`, `phase-2`): Standalone C++17 ARX and BRX Custom Adapter Core (`adapters/arx`)
  - `S4` — `01M8KMKBEKV4JNWZQNVS4WB5SD` (`01M8KMKBEK`, `phase-2`): macOS AutoCAD 2025 and BricsCAD V24 Live Round-Trip Verification (AC-2)
  - `S5` — `01M8KMKBET` (`phase-2`): Windows AutoCAD 2024 and BricsCAD V25 Live Round-Trip Verification and Read-Only Audit
- **Explicitly Deferred to Phase 3 (`01M8BBS9C`)**:
  - MDI `appContextNewDocument` document creation, `QSAVE`/`DBMOD` file-format reactors, `OPEN`/`SAVEAS` native dialog hooks, and signed installer packaging.
- **Compatibility & Isolation Invariant**:
  - Root `cadf` crate stays at `techton7/cadf` root (`version = "0.1.1"`, `MIT OR Apache-2.0`) so external path dependencies (`cadf = { path = "../cad/cadf" }`) continue resolving cleanly without breaking downstream consumers.
  - All Phase 2 work runs in isolated worktree `/tmp/cadf-p2-worktree` (`feat/phase2-custom-adapters`) with `CARGO_TARGET_DIR=/tmp/cadf-p2-target`.

---

## 1. Ratified Architectural Decisions (D1–D6)

| ID | Decision |
| --- | --- |
| **D1** | **Workspace & Adapter Placement**: Keep root `[package] name = "cadf"` at repo root; add `[workspace] resolver = "2"` with `members = [".", "crates/cadf-adapter", "crates/cadf-ffi"]` and root `exclude = ["/.ah", "/crates", "/adapters"]`. Place clean-room C++17 ARX/BRX adapter in `adapters/arx` (`MIT OR Apache-2.0`), reading vendor SDK roots strictly via environment variables with zero vendored vendor headers or binaries. |
| **D2** | **Host-DB Sidecar in Phase 2**: Implement Host-DB sidecar (`CADF_EID` XDATA under `RegApp "CADF"` + `ACAD_NOD -> CADF_SIDECAR` Xrecord storing `CustomEntityEnvelope`, `ExtensionRecord`, and unmapped `Metadata.properties`) in Phase 2 for lossless `EntityId` and `cadf.draft.*`/unknown extension round-trips from day one. |
| **D3** | **`CADFOPEN` Target DB Scope**: Phase 2 `CADFOPEN` imports into a cleared active/blank `AcDbDatabase` under `ACRX_CMD_MODAL` (paired with `cad instance start --blank`), plus non-interactive LISP entrypoints `(cadf-open path)` and `(cadf-save path)`. MDI `appContextNewDocument` and `QSAVE`/`DBMOD` reactors remain in Phase 3 (`01M8BBS9C`). |
| **D4** | **Fallback Policy, `cadf.h`, Link Format**: Default fallback is `DegradeWithWarning` (`StrictReject` opt-in). Commit `cbindgen`-generated `crates/cadf-ffi/include/cadf.h` with automated drift test in `cargo test` (`cbindgen` as `dev-dependency`) plus compiled C99/C++17 `sizeof`/`offsetof` ABI test. `staticlib` is primary link artifact for ARX/BRX plugins (`cdylib` secondary). |
| **D5** | **Host-Neutral Semantic Diff**: Expose opt-in `cadf diff --semantic --tol <eps>` in `cadf` core/CLI while keeping default `cadf diff` strictly bit-exact. Core/CLI remains 100% host-neutral (caller-supplied `--tol <eps>`, canonical table-name matching, ID remapping, relative `draw_order` permutation, geometry canonicalization such as arc angle wrap-around and `extrusion` `None` vs `+Z`, byte-exact unknown extension payloads). Host-specific conformance policies (e.g., AutoCAD/BricsCAD default `Layout1`, host-specific `--tol`, fallback warning allowances) live strictly in `cadf-adapter` / 4-Host test harness, never in `cadf` core. |
| **D6** | **Dependency Unblock**: `01M8BBS9BS` depends on `01M8K5TKMH` (`done`) and proceeds directly through Step 5 and Step 6. |

---

## 2. Slice S1 (`01M8KMKBD`): Workspace, Host-Neutral Semantic Diff, and `cadf-adapter`

### 2.1 Cargo Workspace Layout

- Root `Cargo.toml`:
  - Preserves `[package] name = "cadf"` and all existing features (`default = ["std", "lz4"]`, `std`, `lz4`, `codec-pco`, `codec-zstd`, `codec-zstd-native`).
  - Adds `[workspace] resolver = "2"` and `members = [".", "crates/cadf-adapter", "crates/cadf-ffi"]`.
  - Updates `[package] exclude = ["/.ah", "/crates", "/adapters"]` so `cargo package` for `cadf` remains self-contained.
- `crates/cadf-adapter`:
  - `#![forbid(unsafe_code)]`, `#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic))]`, `#![warn(missing_docs)]`.
  - `#![no_std]` with `extern crate alloc`, optional `std` feature (`default = ["std"]`), deterministic collections (`BTreeMap`/`BTreeSet` only).
- `crates/cadf-ffi`:
  - Scaffolded in S1 (if needed for workspace resolution) and fully implemented in S2.

### 2.2 Host-Neutral Semantic Diff (`cadf` Core & CLI)

- **Default `cadf diff <left> <right>`**: Unchanged, strictly bit-exact chunk-level / container-level comparison.
- **Opt-In Semantic Diff**:
  - Core API in `cadf::document`: `SemanticDiffOptions { pub tol: f64, pub ignore_metadata_timestamps: bool, pub ignore_unreferenced_tables: bool }`, `SemanticDiffReport`, `SemanticDiffEntry`, and `diff_documents_semantic(&Document, &Document, &SemanticDiffOptions) -> Result<SemanticDiffReport>` + `diff_containers_semantic(&[u8], &[u8], &Limits, &SemanticDiffOptions) -> Result<SemanticDiffReport>`.
  - CLI: `cadf diff [--semantic] [--tol <eps>] <left> <right>` (`--tol` defaults to `1e-9` when `--semantic` is set; rejects non-finite or negative `--tol`). Exit `0` when zero semantic differences, exit `1` when differences exist, exit `2` on usage/parse errors.
  - **Host-Neutral Rules ONLY**:
    1. Table entries matched by canonical name (layers, linetypes, text styles, block definitions, layouts, views) independent of numeric table IDs.
    2. Entities matched by persistent `EntityId` when both sides share non-zero IDs (or remapped deterministically by `IdRemap` when `EntityId`s differ within a space), comparing canonicalized geometry within `tol`.
    3. Geometry canonicalization:
       - `extrusion`: `None` equivalent to unit `+Z` (`[0.0, 0.0, 1.0]` within `tol`).
       - `Arc` / `Ellipse` angles: wrap-around modulo `2*pi` within `tol`; `Ellipse` axis orientation equivalence when major/minor ratio is `1.0`.
       - `Line` / `Polyline` / `LwPolyline`: finite floating-point coordinates compared with `|a - b| <= tol` (plus `-0.0 == +0.0`).
       - `DrawOrder`: relative ordering preserved within each space (`draw_order` values may re-index monotonically without changing relative permutation).
    4. `CustomEntityEnvelope` and `ExtensionRecord` payloads MUST match **byte-for-byte** (never approximated by `tol`), matched by `(namespace, kind, target_entity_id_or_global)`.
    5. Zero AutoCAD/BricsCAD/host-specific strings, layout names, or policy overrides inside `cadf` core/CLI.

### 2.3 `crates/cadf-adapter` Architecture

- **Required Core Traits**:
  - `HostReader`: enumerates metadata, units, core tables (`CoreTables`), spaces, and streams entities in deterministic batches (`read_metadata`, `read_tables`, `read_entities`).
  - `HostWriter`: receives metadata, units, topologically ordered `CoreTables` (blocks ordered leaf-first), and batched entities (`begin_write`, `write_metadata`, `write_tables`, `write_entities`, `finish_write`).
- **Optional Capability Ports** (default `None` on host adapter, advertised via `HostCapabilities`):
  - `DrawOrderPort`: read/write per-space relative draw order (`SpaceId`, ordered `&[EntityId]`).
  - `PersistentHandlePort`: map host persistent handles (`u64` / string handles) to/from `EntityId`.
  - `ExtensionDataPort`: read/write `ExtensionRecord` and unmapped `Metadata.properties` sidecar blobs.
  - `CustomEntityPort`: read/write `CustomEntityEnvelope` payloads + proxy geometry.
  - `ProgressPort`: cooperative progress reporting and cancellation checks.
- **Fallback Policy (`FallbackPolicy`)**:
  - `DegradeWithWarning` (default) vs `StrictReject` (opt-in).
  - Deterministic lowering routines with explicit `AdapterDiagnostic` warnings when a host lacks native capability:
    - `Spline` -> chord-tolerance sampled `Polyline` / `LwPolyline`.
    - `Ellipse` -> sampled closed/open polyline.
    - `Hatch` -> boundary contour outlines.
    - `LwPolyline` bulge arcs -> subdivided planar polyline segments.
    - `BlockInsert` `MINSERT` grid (`row_count > 1 || col_count > 1`) -> expanded individual `BlockInsert` instances.
    - `CustomEntityEnvelope` -> `proxy_geometry` entities when `CustomEntityPort` unavailable.
- **Validation & Pre-Write Safety Guards**:
  - Iterative Kahn topological sort over `BlockDefinition` -> `BlockInsert` dependency graph; rejects cyclic block definitions with structured error (`AdapterError::CyclicBlockReference`).
  - Explicit check that `BlockDefinition::space_id` and `Layout::space_id` sets are strictly disjoint.
  - Explicit check that `EntityId` is globally unique across all spaces before save/reconciliation.
- **Coordinate Math & Units (`cadf_adapter::math`, `cadf_adapter::units`)**:
  - Arbitrary Axis Algorithm (`arbitrary_axis_basis(normal) -> (u, v, w)`), `ocs_to_wcs`, `wcs_to_ocs`, `normalize_unit_extrusion(n, eps=1e-12) -> Option<[f64; 3]>`.
  - Explicit bidirectional `$INSUNITS` lookup table handling the `cadf::Units` `11..=14` (`Microns=11, Decimeters=12, Decameters=13, Hectometers=14`) <-> DWG/DXF `$INSUNITS` `13..=16` divergence (never raw integer casts).
- **Host Conformance Policy Helpers (`cadf_adapter::conformance`)**:
  - Holds host-specific conformance filters (e.g., tolerating default host `Layout1` / standard `*Model_Space`/`*Paper_Space` entries, host tolerance profiles, and expected degradation warning sets) strictly outside `cadf` core.

---

## 3. Slice S2 (`01M8KMKBE3`): Batch C-ABI Crate (`cadf-ffi`) & `cadf.h`

### 3.1 Safety, Packaging, and ABI Contract

- `crates/cadf-ffi/Cargo.toml`:
  - `crate-type = ["staticlib", "cdylib", "rlib"]`.
  - `#![deny(unsafe_op_in_unsafe_fn)]`, `#![warn(missing_docs)]`.
  - `cbindgen` in `[dev-dependencies]` (pinned compatible version) driving an automated `cargo test` check that regenerates `cadf.h` in memory and fails if it differs byte-for-byte from committed `crates/cadf-ffi/include/cadf.h`.
- **Uniform Error & Panic Boundary**:
  - `CadfStatus` (`#[repr(i32)]`): `CADF_OK = 0`, negative error codes (`CADF_ERR_NULL_POINTER = -1`, `CADF_ERR_INVALID_ARG = -2`, `CADF_ERR_ABI_MISMATCH = -3`, `CADF_ERR_IO = -4`, `CADF_ERR_FORMAT = -5`, `CADF_ERR_BUDGET = -6`, `CADF_ERR_CANCELLED = -7`, `CADF_ERR_UNSUPPORTED = -8`, `CADF_ERR_PANIC = -99`).
  - Every `#[no_mangle] pub extern "C" fn cadf_*` wraps its entire body in `ffi_guard!` (`std::panic::catch_unwind(AssertUnwindSafe(...))`), storing formatted error detail in thread-local storage retrievable via `cadf_last_error_message()` (returns borrowed NUL-terminated `*const c_char`, valid until next FFI call on same thread).
  - `cadf_abi_version() -> u32` and `struct_size: usize` validation on all config/options structs (`CadfLimits`, `CadfSaveOptions`, `CadfLoadOptions`, etc.); `NULL` limits pointer maps to `cadf::Limits::default()`.
  - Every `cadf_*_free(ptr)` accepts `NULL` cleanly as a no-op.

### 3.2 Opaque Handles & Batch SoA Surface

- **Opaque Handles**:
  - `CadfDoc` (in-memory editable CADF document + tables + spaces + entities + extensions + custom entities)
  - `CadfIndexedReader` (streaming spatial-indexed reader over file/buffer)
  - `CadfByteBuffer` (Rust-owned byte slice returned to C/C++, freed via `cadf_byte_buffer_free`)
  - `CadfCancelToken` (atomic cooperative cancel flag for background encode/save)
  - `CadfReadBatchView` (cursor-owned borrowed SoA arrays returned per batch step; valid until next `cadf_doc_read_next_batch` or `cadf_read_batch_free`)
- **Write (Push) API**:
  - Metadata & units (`cadf_doc_set_metadata`, `cadf_doc_set_metadata_property`, `cadf_doc_set_units`).
  - Tables (`cadf_doc_upsert_layer`, `cadf_doc_upsert_linetype`, `cadf_doc_upsert_text_style`, `cadf_doc_upsert_block_def`, `cadf_doc_upsert_layout`, `cadf_doc_upsert_view`).
  - 12 per-kind typed SoA batch push functions (`cadf_doc_push_points`, `cadf_doc_push_lines`, `cadf_doc_push_circles`, `cadf_doc_push_arcs`, `cadf_doc_push_ellipses`, `cadf_doc_push_polylines`, `cadf_doc_push_lwpolylines`, `cadf_doc_push_splines`, `cadf_doc_push_hatches`, `cadf_doc_push_texts`, `cadf_doc_push_block_inserts`, `cadf_doc_push_custom_entities`), using CSR offset arrays for variable-length vertices/knots/loops and sparse override arrays (`common_props`) to avoid per-entity FFI overhead.
  - Extensions & draw order (`cadf_doc_push_extension_record`, `cadf_doc_set_space_draw_order`).
  - File & buffer save (`cadf_doc_save_path`, `cadf_doc_save_buffer`, optional background save / cancellation via `CadfCancelToken`).
- **Read (Pull) API**:
  - `cadf_doc_open_path`, `cadf_doc_open_buffer`, `cadf_indexed_reader_open_path`.
  - Metadata, units, table getters, extension getters, draw order getters.
  - Cursor-based per-space reader yielding entities sorted deterministically by `(draw_order, entity_id)` in typed `CadfReadBatchView` chunks.
- **Compiled C99 & C++17 ABI Test Harness**:
  - Compiled in CI/test via `clang -std=c99 -Wall -Wextra -Werror` and `clang++ -std=c++17 -Wall -Wextra -Werror` linking `libcadf_ffi.a`.
  - Asserts `cadf_abi_version()`, struct `sizeof`/`offsetof`, NULL-pointer & bad `struct_size` rejection, panic guard status, and end-to-end C->Rust->C round-trip of all 12 entity kinds + tables + extensions.

---

## 4. Slice S3 (`01M8KMKBEB`): Standalone C++17 ARX & BRX Adapter (`adapters/arx`)

### 4.1 License & Dependency Hygiene

- Clean-room C++17 implementation under `MIT OR Apache-2.0` in `adapters/arx/`.
- Links ONLY `crates/cadf-ffi/include/cadf.h` + `libcadf_ffi.a` (`staticlib`) + host SDK libraries located via environment variables (`ARX_SDK_DIR`, `BRX_SDK_DIR`, `AUTOCAD_APP_DIR`, `BRICSCAD_APP_DIR`).
- Zero vendored vendor SDK headers/binaries, zero `cader-ffi`/`cxx`/`wgpu`/TCP dependencies.
- Strict UTF-8 <-> `ACHAR`/`wchar_t` transcoding helper (`utf8_to_achar` / `achar_to_utf8`) handling 4-byte UTF-32 on macOS and 2-byte UTF-16 on Windows without `std::wstring(s.begin(), s.end())`.
- Strict RAII `AcDbObjectPointer<T>` / scoped close discipline on all `AcDbObject` handles.

### 4.2 Entity, Table, Geometry, and Sidecar Mapping

- **Tables**: `AcDbLayerTable`, `AcDbLinetypeTable`, `AcDbTextStyleTable`, `AcDbBlockTable` (topologically ordered leaf-first), `AcDbLayout` dictionary, `AcDbViewTable`, `$INSUNITS` via explicit lookup table.
- **Entities (All 12 v0.1 Kinds)**:
  - `Point` (`AcDbPoint`), `Line` (`AcDbLine`), `Circle` (`AcDbCircle`), `Arc` (`AcDbArc`), `Ellipse` (`AcDbEllipse`), `Polyline` (`AcDb3dPolyline` / `AcDb2dPolyline`), `LwPolyline` (`AcDbPolyline` — OCS 2D + elevation + normal), `Spline` (`AcDbSpline`), `Hatch` (`AcDbHatch` — `setNormal`/`setElevation`/`setPattern` + `appendLoop` BEFORE `evaluateHatch()`), `Text` (`AcDbText` / `AcDbMText`), `BlockInsert` (`AcDbBlockReference` / `AcDbMInsertBlock`), `CustomEntityEnvelope` (proxy geometry + D2 sidecar).
- **Properties & Draw Order**:
  - `CommonProps`: ACI / TrueColor (`AcCmColor`), `AcDb::LineWeight`, `linetypeScale`, `AcCmTransparency`, visibility.
  - `AcDbSortentsTable`: `getFullDrawOrder` on save, `setRelativeDrawOrder` on open.
- **D2 Host-DB Sidecar**:
  - Register `RegApp "CADF"` in `AcDbRegAppTable`.
  - Store `CADF_EID` (`uint64_t` decimal/hex string or binary XDATA under `RegApp "CADF"`) on every imported/exported entity to preserve persistent `EntityId` across saves.
  - Store `ACAD_NOD -> CADF_SIDECAR` `AcDbXrecord` containing deterministic length-prefixed binary chunks for:
    - `CustomEntityEnvelope` records (keyed by `EntityId`)
    - `ExtensionRecord` blobs (preserving `cadf.draft.*` and unknown namespaces byte-for-byte)
    - Unmapped `Metadata.properties` key-value pairs.
  - Note: Respect DWG Xrecord/XDATA 16 KiB single-chunk limits by splitting large payloads into ordered `AcDb::kDxfBinaryChunk` (`310`) groups (`<= 127` bytes per `310` group per DXF/DWG spec, reassembled verbatim on read).
- **D3 Commands & LISP Entrypoints**:
  - `ACRX_CMD_MODAL` commands `CADFOPEN` (clears active/blank `AcDbDatabase` ModelSpace + recreates imported entities/tables/sidecar) and `CADFSAVE` (exports active `AcDbDatabase` + sidecar to `.cadf`).
  - Non-interactive AutoLISP functions registered via `acedDefun`: `(cadf-open "path/to/in.cadf")` and `(cadf-save "path/to/out.cadf")` returning `T` on success or `nil` (with error printed via `acutPrintf`) on failure.

### 4.3 4-Host Build Targets

1. **macOS AutoCAD 2025 (`arm64`)**: `cadf_adapter.bundle` (`Contents/MacOS/cadf_adapter` + `Info.plist`), linked against `ARX_SDK_DIR` + `AUTOCAD_APP_DIR` frameworks (`acfirst`, `acdb`, `accore`, `gelib`, `AcPal`, `WinAPI`, `c++`) + `aarch64-apple-darwin` `libcadf_ffi.a`.
2. **macOS BricsCAD V24 (`x86_64` Rosetta 2)**: `cadf_adapter.mrx`, compiled with `-arch x86_64`, `__BRXTARGET=25` (restricted to V24/V25 common BRX API subset), `-Wl,-force_load,<BRICSCAD_APP_DIR>/Contents/MacOS/libdrx_entrypoint.a`, linked against `libbrx24.dylib` + `x86_64-apple-darwin` `libcadf_ffi.a`.
3. **Windows AutoCAD 2024 (`x64`)**: `cadf_adapter.arx`, MSVC `/MD /std:c++17 /EHsc /bigobj`, `/EXPORT:acrxEntryPoint` + `/EXPORT:acrxGetApiVersion`, linked against `x86_64-pc-windows-msvc` `cadf_ffi.lib`.
4. **Windows BricsCAD V25 (`x64`)**: `cadf_adapter.brx`, MSVC `/MD /std:c++17 /EHsc /bigobj`, `/EXPORT:acrxEntryPoint`, linked against `x86_64-pc-windows-msvc` `cadf_ffi.lib`.

---

## 5. Slices S4 & S5 (`01M8KMKBEK`, `01M8KMKBET`): 4-Host Live Verification & Conformance Audit

### 5.1 Fixture Corpus (4 `.cadf` Files)

1. `core_12_entities.cadf` — all 12 core v0.1 entities (2D + 3D), all 7 tables, `CommonProps` (TrueColor, lineweight, ltscale, transparency), non-default extrusion normal, explicit `draw_order`.
2. `nested_blocks_and_hatches.cadf` — multi-level nested `BlockDefinition` + `BlockInsert` + `MINSERT` + `LwPolyline` with bulges + multi-loop `Hatch` (outer + island).
3. `utf8_and_units.cadf` — Korean/CJK layer names, text strings, block names, and `Units::Microns`/`Decimeters` (`$INSUNITS` divergence coverage).
4. `extensions_and_custom.cadf` — `cadf.draft.*` `ExtensionRecord` payloads + unknown-namespace extension blob (> 2 KiB to exercise multi-`310` Xrecord chunking) + `CustomEntityEnvelope` with proxy geometry + custom `Metadata.properties`.

(Primary source: TechtonCAD exports in `/tmp/cadf-p2-fixtures/`; if any fixture is not yet delivered by TechtonCAD when S4 starts, generate deterministic canonical fixtures via `cadf` Rust builder and cross-verify once TechtonCAD fixtures arrive.)

### 5.2 Live Round-Trip Protocol (AC-2 / AC-3)

For each of the 4 hosts:
1. Launch blank drawing (`cad instance start --blank` on macOS; COM/CLI launch + security dialog handler on Windows).
2. Load compiled adapter plugin (`.bundle` / `.mrx` / `.arx` / `.brx`).
3. For each fixture `F`: invoke `(cadf-open "<F>")` -> `(cadf-save "<out_host_F>")`.
4. Run `cadf verify <out_host_F>` (must exit `0` with `0` issues).
5. Run `cadf diff --semantic --tol 1e-9 <F> <out_host_F>` (must exit `0` with host-conformance policy applied for host-synthesized defaults such as `Layout1`, and 0 diffs on geometry, tables, draw order, `EntityId`, and byte-exact extension payloads).

### 5.3 Read-Only Conformance Audit (S5)

- Spawn dedicated high-capability read-only auditor (`gemini-4-neon-high`) inspecting all modified/added Rust crates, `cadf.h`, `adapters/arx`, and 4-host verification logs.
- Zero merge to `main`, zero push to `origin`, zero `crates.io` publish until audit verdict is **PASS (0 Blocker, 0 Minor)** and Manager/User signs off.

---

## 6. Failure-Mode Verification Assertions

1. **Workspace & External Consumer Isolation (`S1`)**:
   - `cargo check --manifest-path /tmp/cadf-p2-worktree/Cargo.toml` succeeds for root `cadf` and all workspace members; external scratch crate referencing `cadf = { path = "/tmp/cadf-p2-worktree" }` compiles cleanly; `cargo package --list` for `cadf` excludes `/crates` and `/adapters`.
2. **Host-Neutral Semantic Diff (`S1`)**:
   - Default `cadf diff` detects single-bit / metadata / ID / chunk-layout differences (strictly bit-exact).
   - `cadf diff --semantic --tol 1e-9` passes when table IDs are permuted, `extrusion: None` vs `Some([0,0,1])`, arc angles shifted by `2*pi`, coordinates perturbed by `5e-10`, and `draw_order` re-indexed monotonically.
   - `cadf diff --semantic --tol 1e-9` FAILS when coordinate delta exceeds `tol` (`2e-9`), relative `draw_order` swaps two entities, or 1 bit flips inside an unknown `ExtensionRecord` or `CustomEntityEnvelope` payload.
3. **`cadf-adapter` Guards & Fallbacks (`S1`)**:
   - Cyclic `BlockInsert` graph (A -> B -> A) rejected deterministically with `AdapterError::CyclicBlockReference` (no stack overflow).
   - Overlapping `BlockDefinition::space_id` and `Layout::space_id` rejected before write; duplicate `EntityId` across spaces rejected.
   - `$INSUNITS` round-trip tests verify `cadf::Units` `0..=14` bijectively including `11..=14 <-> 13..=16`.
   - `DegradeWithWarning` produces deterministic fallback entities + structured warnings for unsupported `Spline`/`Ellipse`/`Hatch`/bulge/`MINSERT`/`CustomEntityEnvelope`, whereas `StrictReject` aborts with error.
   - `cadf-adapter` compiles cleanly under `--no-default-features` (`no_std + alloc`) and `wasm32-unknown-unknown`.
4. **`cadf-ffi` Safety, Drift, and ABI (`S2`)**:
   - `cargo test -p cadf-ffi` verifies `cbindgen` output matches committed `crates/cadf-ffi/include/cadf.h` byte-for-byte.
   - Compiled `clang -std=c99 -Werror` and `clang++ -std=c++17 -Werror` harnesses verify `sizeof`/`offsetof`, NULL pointers -> `CADF_ERR_NULL_POINTER`, wrong `struct_size` -> `CADF_ERR_ABI_MISMATCH`, injected Rust panic -> `CADF_ERR_PANIC` (no unwinding across C boundary) with populated `cadf_last_error_message()`, and full 12-entity SoA round-trip.
5. **C++17 Adapter & 4-Host Live Round-Trip (`S3`, `S4`, `S5`)**:
   - Zero vendor SDK headers/binaries tracked in git (`git ls-files adapters/arx`).
   - UTF-8 Korean/CJK round-trip preserves exact bytes across macOS UTF-32 `wchar_t` and Windows UTF-16 `wchar_t`.
   - Large (> 2 KiB) `ExtensionRecord` survives `ACAD_NOD -> CADF_SIDECAR` multi-`310` chunk split/reassembly byte-for-byte.
   - All 4 live hosts (macOS AutoCAD 2025 `arm64`, macOS BricsCAD V24 `x86_64`, Windows AutoCAD 2024 `x64`, Windows BricsCAD V25 `x64`) pass `cadf verify` (exit `0`) + `cadf diff --semantic --tol 1e-9` across all 4 fixtures (or Windows blocker reported concretely if host/license unavailable).
