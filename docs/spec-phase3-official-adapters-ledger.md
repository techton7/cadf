# CADF Phase 3 Specification & Implementation Ledger (Official AutoCAD & BricsCAD Adapters)

- **Status**: Ratified (Manager Dispatch `#120`, Isolated Worktree Track `feat/phase3-official-adapters`, 2026-11-30)
- **Parent Spec**: `01M8BBS9C1Z49C4QBY30WTQWG2` (`01M8BBS9C`, `Official AutoCAD and BricsCAD CADF Adapters`)
- **In-Scope Tasks (`ah work`)**:
  - `P3-S1` — `01M8KXTYKYXMJF0QSZ235A21R9` (`01M8KXTYK`, `phase-1`): 100k-Entity Core, FFI, and Adapter Performance Optimizations and Benchmark Suite
  - `P3-S2` — `01M8KXTYN6HH4SJMZYCTDMAPZC` (`01M8KXTYN6`, `phase-1`, depends on `P3-S1`): Modular Core Refactor and MDI, `QSAVE`, `SAVEAS`, `DBMOD`, and Close Lifecycle Reactors
  - `P3-S3` — `01M8KXTYNGVQ9E2THP2M4AEZ57` (`01M8KXTYNG`, `phase-2`, depends on `P3-S2`): Autoloader Bundle, Non-Clobbering OS Launchers, Public CI, and Signing and Packaging Scripts
  - `P3-S4` — `01M8KXTYNTHZ6CW7276Z97GRX5` (`01M8KXTYNT`, `phase-2`, depends on `P3-S3`): 4-Host Live Lifecycle, 50k and 100k Benchmarks, Multi-Version SDK Matrix, and Package Verification
  - `P3-S5` — `01M8KXTYP3S6XH58V2PG7DJTRB` (`01M8KXTYP`, `phase-2`, depends on `P3-S4`): Read-Only Phase 3 Ledger Conformance Audit
- **Isolation & Publication Boundaries**:
  - Main repository `<repo-root>` stays strictly clean at `b3b8556` while Phase 3 runs in `/tmp/cadf-p3-worktree` (`feat/phase3-official-adapters`) with `CARGO_TARGET_DIR=/tmp/cadf-p3-target`.
  - No merge to `main`, no GitHub push, no external repo creation (`techton7/cadf-release`), and no GitHub Release publication until read-only audit verdict is **PASS (0 Blocker, 0 Minor)** and Manager/User approves.

---

## 1. Ratified Decisions (`P3-D1`–`P3-D7`)

| ID | Ratified Decision |
| --- | --- |
| **P3-D1** | **CADF-Bound `QSAVE` & `SAVEAS` Interception**: Intercept `QSAVE` on CADF-bound docs (`SessionStore`) via `AcApDocManagerReactor::documentLockModeChanged` + `veto()` -> queue `CADFSAVE_BOUND` -> save directly to bound `.cadf` path + `acdbSetDbmod(db, 0)`. Intercept `SAVEAS` on **CADF-bound docs ONLY** (zero impact on regular `.dwg` docs): veto native `SAVEAS` safely inside `documentLockModeChanged` and queue a deferred dispatcher command (`CADFSAVEAS_DISPATCH`, executed outside the lock notification!) prompting `.cadf` vs native DWG/DXF (`FILEDIA=1` dialog or `FILEDIA=0` command-line `[Cadf/Dwg] <Cadf>`). If `.cadf` -> invoke `CADFSAVEAS` (new `.cadf` path, rebind session, `acdbSetDbmod(db, 0)`); if DWG/DXF -> set one-shot `bypass_next_saveas` guard and invoke native `_.SAVEAS` (detaching `.cadf` binding on `saveComplete`). Keep explicit `CADFSAVEAS` available anytime. |
| **P3-D2** | **`DBMOD` Reset Strategy**: Use documented `AcApDocument::pushDbmod()`/`popDbmod()` around `CADFOPEN` import + binary-verified `acdbSetDbmod(db, 0)` after `CADFSAVE`, `CADFSAVEAS`, `CADFOPEN`, and close-"No" (verified exported across ARX Mac 25, ARX Win 24–27, BRX Mac V24, BRX Win 25). |
| **P3-D3** | **OS `.cadf` Associations & Drag-Drop**: Non-clobbering "Open With" via macOS launcher app (`UTImportedTypeDeclarations`/`UTExportedTypeDeclarations` UTI `org.techton7.cadf`, `LSHandlerRank="Alternate"`) + Windows `HKCU\Software\Classes\.cadf\OpenWithProgids` (`CADF.AutoCAD.1` / `CADF.BricsCAD.1`) so TechtonCAD retains default `.cadf` ownership. Defer Windows MFC `COleDropTarget` canvas drag-drop to preserve zero-MFC clean-room CMake builds. |
| **P3-D4** | **Two-Tier CI & Release Isolation**: Tier 1 public GitHub-hosted CI in `techton7/cadf` (`.github/workflows/ci.yml`, 0 proprietary SDKs, 0 self-hosted runners). Tier 2 private release orchestrator workflow/scripts (`docs/release-orchestrator/` + `adapters/arx/packaging/`) designed for `techton7/cadf-release` on self-hosted Mac + `<self-hosted-windows-runner>` runners (never running untrusted PRs on self-hosted machines). |
| **P3-D5** | **Extensible Secret-Gated Signing & Notarization**: Wire complete macOS `codesign`/`productsign`/`xcrun notarytool` + Windows `signtool.exe` signing hooks driven by environment/secret parameters (allowing future org certs and downstream custom-adapter builders to inject their own identity), with `unsigned-preview` mode (ad-hoc + `SHA256SUMS.txt`) for immediate AC-4 verification. |
| **P3-D6** | **Packaging Formats**: Windows WiX v4 `.msi` + macOS `.pkg` (`pkgbuild`/`productbuild`) + cross-platform portable `CADF.bundle.zip` + `SHA256SUMS.txt`. |
| **P3-D7** | **SDK Matrix & Live Test Hosts**: Build matrix covers Windows AutoCAD 2024 (`R24.3`), 2025 (`R25.0`), 2026 (`R25.1`), 2027 (`R26.0`), macOS AutoCAD 2024/2025, macOS BricsCAD V24, and Windows BricsCAD V24/V25. Live verification runs on macOS AutoCAD 2025, macOS BricsCAD V24, Windows AutoCAD 2027, and Windows BricsCAD V24 (with Windows BricsCAD V25 `brx25.lib` compile/link cleanly verified). |

---

## 2. Slice `P3-S1` (`01M8KXTYK`): 100k-Entity Performance Optimizations & Benchmark Suite

### 2.1 Concrete Bottlenecks Addressed

1. **Core `cadf` (`src/document.rs`)**: Eliminate unnecessary 3x deep clones of entity vectors during `build_canonical_chunks` (borrow `&[Entity]` when `extensions.records.is_empty()` and avoid cloning `local.entities` during tile encoding).
2. **FFI (`crates/cadf-ffi/src/reader.rs`, `tables.rs`)**:
   - Wrap `StringPool` in `Arc<StringPool>` shared between `CadfSpaceReader` and `BatchBacking` (eliminating per-batch full `StringPool::clone()`).
   - Skip redundant `O(N log N)` re-sort when entities are already sorted by `(draw_order, entity_id)`.
   - Raise default batch chunk size in `importer.cpp` to `16384`.
3. **C++17 Adapter Core (`adapters/arx/src/`)**:
   - **Undo Suppression (`importer.cpp`)**: Add RAII `ScopedUndoDisable` calling `db->disableUndoRecording(true)` during bulk import and restoring previous state on exit.
   - **Skip Redundant `AcDbSortentsTable` (`importer.cpp`)**: When importing into a freshly cleared BTR where entities are appended in exact `(draw_order, entity_id)` order with no interleaved pre-existing entities, skip creating/populating `AcDbSortentsTable` (BTR order already equals draw order!). Keep `setRelativeDrawOrder` only when pre-existing entities remain (e.g., PaperSpace viewports).
   - **Zero-Alloc XDATA (`sidecar.cpp`)**: Cache `ACRX_T("CADF")`; format `CADF_EID:%016llx` into stack `ACHAR[32]` and pass a stack-allocated 2-node `resbuf` pair to `setXData` (0 heap allocations per entity); parse hex directly from `ACHAR*` in `read_entity_id` without UTF-8 conversion.
   - **`LwPolyline` Fast Path (`importer.cpp`)**: When `b0 == b1 && w0 == w1`, call `addVertexAt(k, pt, 0.0, 0.0, 0.0)` directly without allocating 3 temporary `std::vector<double>` per polyline.
   - **Chunked/Pre-Reserved Exporter (`exporter.cpp`)**: Pre-reserve `used_entity_ids`, `seen`, and `space_draw_order` to `ordered_oids.size()`; flush SoA accumulators to `cadf-ffi` in bounded `16384`-entity chunks to halve peak RSS; skip `cadf_doc_set_space_draw_order` when `custom_entities` is empty and `draw_order` is already dense `0..N-1`.
   - **BRX Leak Fix (`entry.cpp`)**: Call `acutRelRb(args)` after reading `acedGetArgs()` (per `brx/25/KnownDifferences.txt:26-40`, safe no-op on ARX).

### 2.2 Deterministic Synthetic Benchmark Suite (`cadf-bench`)

- Add deterministic seeded generator/benchmark binary or example in workspace (`crates/cadf-adapter/examples/cadf_bench.rs` or `cadf-bench` binary/test):
  - Tiers: `10k`, `50k`, `100k` mixed AEC entities (35% `Line`, 25% `LwPolyline` w/ bulges/widths, 10% `Circle`/`Arc`, 5% `Ellipse`/`Spline`/`Polyline3d`, 10% `Text`/`MText` UTF-8 + CJK, 5% `Hatch`, 10% `BlockInsert`/`MINSERT`, 5% tilted OCS, 50 nested blocks depth-3, 1 PaperSpace layout, 200 layers, 200 extension records, 1 custom entity envelope, 1 blob).
  - Supports `--generate <count> <out.cadf>` (to feed 4-host live benchmarks) and `--bench <count>` (measures Rust encode, decode, `CadfSpaceReader` full drain, and verifies `verify_container` + `diff_containers_semantic`).
  - Target Budgets (100k entities, release build): Rust encode `<= 450 ms`, Rust open `<= 350 ms`, FFI full drain `<= 80 ms`; live 4-host 50k `CADFOPEN <= 6 s` / `CADFSAVE <= 3 s`, 100k `CADFOPEN <= 15 s` / `CADFSAVE <= 7 s`.

---

## 3. Slice `P3-S2` (`01M8KXTYN6`): Modular Core (AC-1) & MDI/Reactor Lifecycle (AC-2)

### 3.1 AC-1 Zero-Duplication CMake Refactor

Split `adapters/arx/CMakeLists.txt` into:
1. `cadf_arx_core` (`OBJECT`/`STATIC`): `utf8_conv`, `sidecar`, `importer`, `exporter`, `host_compat`.
2. `cadf_arx_lifecycle` (`OBJECT`/`STATIC`): `session_store`, `doc_lifecycle`, `file_dialogs` (compiled when `CADF_ENABLE_LIFECYCLE_REACTORS=ON`, default `ON`).
3. Single unified `cadf_adapter` `MODULE` target (`entry.cpp`), preserving all Phase 2 non-interactive LISP entrypoints `(cadf-open path)`, `(cadf-save path)`, `(cadf-last-error)` and adding `(cadf-open-new path)`, `(cadf-saveas path)`, `(cadf-session-path)`, `(cadf-dbmod)` for deterministic lifecycle testing.

### 3.2 AC-2 MDI, `QSAVE`, `SAVEAS`, `DBMOD`, and Close State Machine

- **Host Parity Shim (`host_compat.{hpp,cpp}`)**:
  - `set_doc_title(AcApDocument*, const std::string& utf8)` -> `AcApDocument::setDocTitle`.
  - `reset_dbmod(AcDbDatabase*)` -> `acdbSetDbmod(db, 0)` (`extern int acdbSetDbmod(AcDbDatabase*, int);` declared uniformly for both ARX and BRX without including MFC-dependent `ArxUndocumented.h`).
  - Zero `ACRX_DECLARE_MEMBERS` on transient reactor subclasses (BRX `KnownDifferences.txt:85-94`); zero ARX-only overrides (`documentTitleUpdated`, `beginCloseAll`, `getDocumentIterator`).
- **`SessionStore` (`session_store.{hpp,cpp}`)**:
  - Keyed by `AcDbDatabase*`: `{ bound_cadf_path, in_cadf_op, bypass_next_saveas, prompt_in_progress }`.
  - Cleaned up on both `AcApDocManagerReactor::documentToBeDestroyed` and `AcEditorReactor::databaseToBeDestroyed`.
- **Commands & Reactors (`doc_lifecycle.{hpp,cpp}`)**:
  1. `CADFOPEN` (`ACRX_CMD_MODAL | ACRX_CMD_SESSION`): prompts via `acedGetFileNavDialog` (`FILEDIA=1`) or `acedGetString` (`FILEDIA=0`), opens new MDI tab via `acDocManager->appContextNewDocument(nullptr)` (or reuses unnamed unmodified empty blank doc), locks document, runs `pushDbmod()` -> `cadf_import_into_db` -> `popDbmod()` + `acdbSetDbmod(db, 0)`, calls `setDocTitle(basename)`, binds `bound_cadf_path`. On failure, closes newly created empty tab and reports error.
  2. `QSAVE` interception (`AcApDocManagerReactor::documentLockModeChanged`): for CADF-bound docs when `!in_cadf_op`, calls `veto()` and queues `_.CADFSAVE_BOUND ` via `sendStringToExecute`, which exports to `bound_cadf_path` and calls `acdbSetDbmod(db, 0)`. Non-CADF `.dwg` docs are untouched.
  3. `SAVEAS` interception (`AcApDocManagerReactor::documentLockModeChanged`, P3-D1): for CADF-bound docs when `!in_cadf_op`:
     - If `bypass_next_saveas` is true: clear `bypass_next_saveas` and allow native `SAVEAS` through (`saveComplete` then detaches `bound_cadf_path` since document is now saved as `.dwg`/`.dxf`).
     - Otherwise: call `veto()` and queue deferred command `_.CADFSAVEAS_DISPATCH ` (zero modal UI inside lock notification!).
     - `CADFSAVEAS_DISPATCH` prompts the user: `[Cadf/Dwg] <Cadf>` (command-line keywords when `FILEDIA=0` or headless, and clean host choice prompt when `FILEDIA=1`). Choosing `Cadf` runs `CADFSAVEAS` (prompts new `.cadf` path, exports, rebinds `bound_cadf_path`, updates `setDocTitle`, calls `acdbSetDbmod(db, 0)`); choosing `Dwg` sets `bypass_next_saveas = true` and queues `_.SAVEAS `.
  4. `CADFSAVEAS` (`ACRX_CMD_MODAL`): available anytime to export active doc to a new `.cadf` path, rebind session, update title, and zero `DBMOD`.
  5. Close (`AcEditorReactor::beginDocClose`): if CADF-bound and `DBMOD != 0` and not headless/script (`EXPERT < 2` and `!in_cadf_op`), prompts Save/Discard/Cancel for `<file>.cadf`:
     - Save -> export to `bound_cadf_path`, `acdbSetDbmod(db, 0)`, allow close.
     - Discard -> `acdbSetDbmod(db, 0)`, allow close (no "Save changes to Drawing1.dwg?" prompt).
     - Cancel -> `veto()`.
     - Unmodified (`DBMOD == 0`) CADF docs close silently with zero prompts.

---

## 4. Slice `P3-S3` (`01M8KXTYNG`): Autoloader, OS Launchers, Public CI, and Signing/Packaging

### 4.1 Autoloader `.bundle` & Host Registration (`adapters/arx/packaging/`)

- Unified `CADF.bundle` layout with `PackageContents.xml`:
  - macOS AutoCAD: `/Applications/Autodesk/ApplicationAddins/CADF.bundle` (or `~/Library/Application Support/Autodesk/ApplicationAddins/CADF.bundle`), `OS="MacOS"`, `SeriesMin="R24.3"` / `R25.0` components (`AutoCAD2024`, `AutoCAD2025`).
  - Windows AutoCAD: `%ProgramData%\Autodesk\ApplicationPlugins\CADF.bundle` (or `%APPDATA%`), `OS="Win64"`, per-ABI components (`R24.3` AutoCAD 2024, `R25.0`–`R25.1` AutoCAD 2025/2026, `R26.0` AutoCAD 2027).
  - BricsCAD: Windows V24/V25 `HKCU\Software\Bricsys\BricsCAD\V{24,25}x64\<lang>\Applications\CADFAdapter` (`LOADCTRLS=2`, `LOADER=<path>`); macOS V24 idempotent marker-delimited `on_doc_load.lsp` installer/uninstaller block; `PackageContents.xml` BricsCAD V26+ component for forward compatibility.

### 4.2 Non-Clobbering OS `.cadf` Launchers (P3-D3)

- **macOS (`adapters/arx/packaging/macos/launcher/`)**: lightweight native helper app `CADF Launcher.app` (`Info.plist` declaring UTI `org.techton7.cadf` + `CFBundleDocumentTypes` with `LSHandlerRank="Alternate"` so TechtonCAD retains default `Owner` rank). On file open, forwards `(cadf-open-new "<path>")` to AutoCAD/BricsCAD.
- **Windows (`adapters/arx/packaging/windows/launcher/`)**: lightweight native `cadf_launcher.exe` (zero MFC, pure Win32/COM) registered ONLY under `HKCU\Software\Classes\.cadf\OpenWithProgids` (`CADF.AutoCAD.1`, `CADF.BricsCAD.1`), never overwriting `.cadf`'s `(Default)` handler. Dispatches via COM `GetActiveObject` (`AutoCAD.Application` / `BricscadApp.AcadApplication`) or launches host with `/b <temp.scr>`.

### 4.3 Tier 1 Public CI & Tier 2 Release Orchestrator / Packaging (P3-D4, P3-D5, P3-D6)

- **Tier 1 Public CI (`.github/workflows/ci.yml`)**: runs on `pull_request` and `push` to `main` across `ubuntu-latest`, `macos-latest`, `windows-latest` with zero proprietary SDKs and zero self-hosted runners (fmt, test, clippy, rustdoc, `no_std`, `wasm32`, `header_drift`, C99/C++17 ABI harness, 10k/100k Rust benchmark smoke).
- **Tier 2 Release Orchestrator Templates (`docs/release-orchestrator/`)**: documented `release-adapters.yml` + runbook ready for private repo `techton7/cadf-release` (self-hosted Mac + `<self-hosted-windows-runner>`), completely isolating proprietary SDKs and signing secrets from public `techton7/cadf`.
- **Packaging & Secret-Gated Signing Scripts (`adapters/arx/packaging/`)**:
  - `package_macos.sh`: builds `CADF.bundle`, `CADF Launcher.app`, portable `CADFAdapter-vX.Y.Z-bundle-portable.zip`, macOS `.pkg` (`pkgbuild`/`productbuild`), and `SHA256SUMS.txt`. Supports `--mode release` (fails closed if `MACOS_SIGN_IDENTITY`/`MACOS_INSTALLER_IDENTITY`/`NOTARY_*` missing) and `--mode unsigned-preview` (ad-hoc sign + checksums).
  - `package_windows.ps1` + WiX v4 `CADFAdapter.wxs`: builds portable `CADF.bundle`, `cadf_launcher.exe`, WiX v4 `.msi` (`wix build`), optional `signtool.exe` signing (`WIN_SIGN_CERT_PFX`/`WIN_SIGN_CERT_SHA1` + RFC 3161 timestamp, fail-closed in `release`, clean skip in `unsigned-preview`), and `SHA256SUMS.txt`.

---

## 5. Failure-Mode Verification Assertions

1. **100k-Entity Rust & FFI Performance (`P3-S1`)**:
   - `cadf-bench --bench 100000` (release) finishes within budgets (`encode <= 450ms`, `open <= 350ms`, `ffi_drain <= 80ms`) with `verify_container` 0 issues and `diff_containers_semantic` 0 diffs.
2. **Modular Core & Lifecycle Safety (`P3-S2`, `P3-S4`)**:
   - `CADF_ENABLE_LIFECYCLE_REACTORS=OFF` and `ON` both compile cleanly on macOS ARX/BRX and Windows ARX/BRX.
   - Live MDI test on macOS AutoCAD 2025, macOS BricsCAD V24, Windows AutoCAD 2027, and Windows BricsCAD V24 confirms:
     - `(cadf-open-new "<fixture>")` creates a new doc (or reuses empty blank), imports cleanly, sets `(cadf-session-path)`, and leaves `DBMOD == 0`.
     - Editing the doc sets `DBMOD != 0`; triggering `QSAVE` on the CADF-bound doc writes directly to the bound `.cadf` path without DWG dialog and resets `DBMOD == 0`.
     - Triggering `SAVEAS` on the CADF-bound doc with `FILEDIA=0` routes cleanly through `[Cadf/Dwg]`: choosing `Cadf` saves to new `.cadf` path and rebinds; choosing `Dwg` saves `.dwg` via `bypass_next_saveas` and detaches `.cadf` binding so subsequent `QSAVE` does NOT overwrite `.cadf`.
     - Regular non-CADF `.dwg` documents remain 100% unaffected by `QSAVE`/`SAVEAS`/close reactors.
3. **4-Host Large-Drawing & Round-Trip Regression (`P3-S4`)**:
   - 50k and 100k synthetic fixtures round-trip on live hosts within budget (or exact measured telemetry recorded), passing `cadf verify` (exit `0`) and `cadf diff --semantic --tol 1e-9 --ignore-unreferenced-tables` (`semantically identical`), alongside all 4 Phase 2 TechtonCAD golden fixtures (`16/16 PASS`).
   - Multi-version compile matrix passes: Win AutoCAD 2024/2025/2026/2027, Mac AutoCAD 2024/2025, Mac BricsCAD V24, Win BricsCAD V24 & V25.
4. **Packaging, Non-Clobbering Associations & Audit (`P3-S3`, `P3-S4`, `P3-S5`)**:
   - `package_macos.sh --mode unsigned-preview` produces valid `CADFAdapter-*-macos.pkg`, `CADFAdapter-*-bundle-portable.zip`, `PackageContents.xml` (`OS="MacOS"`, `ApplicationAddins`), `CADF Launcher.app` (`LSHandlerRank="Alternate"`), and `SHA256SUMS.txt` (verified via `shasum -a 256 -c`).
   - `package_windows.ps1 -Mode unsigned-preview` produces valid WiX v4 `.msi` (or verifies `.wxs` + portable zip + `cadf_launcher.exe` + `SHA256SUMS.txt` on `<windows-test-host>`).
   - Zero vendor SDK headers/binaries and zero private machine paths in `git ls-files`.
   - Read-only `gemini-4-neon-high` conformance audit achieves **PASS (0 Blocker, 0 Minor)**.
