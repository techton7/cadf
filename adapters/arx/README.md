# CADF ObjectARX / BRX Custom Adapter (`adapters/arx`)

Clean-room C++17 adapter (`MIT OR Apache-2.0`) bridging AutoCAD ObjectARX and BricsCAD BRX `AcDbDatabase` with `.cadf` via `crates/cadf-ffi/include/cadf.h` and `libcadf_ffi.a` (`staticlib`).

No vendor SDK headers or binaries are vendored in this repository; all host SDK paths are resolved at build time via environment variables.

## Features

- **Commands (`ACRX_CMD_MODAL`, group `CADF_ADAPTER`)**:
  - `CADFOPEN`: clears active/blank `AcDbDatabase` ModelSpace/PaperSpace and imports a `.cadf` file.
  - `CADFSAVE`: exports the active `AcDbDatabase` to a `.cadf` file.
- **AutoLISP Entrypoints**:
  - `(cadf-open "path/to/in.cadf")` -> `T` on success, `nil` on failure.
  - `(cadf-save "path/to/out.cadf")` -> `T` on success, `nil` on failure.
- **Core Coverage**:
  - Tables: `AcDbLinetypeTable`, `AcDbTextStyleTable`, `AcDbLayerTable`, `AcDbBlockTable` (leaf-first topological order), `AcDbLayout` (ModelSpace + PaperSpace), `$INSUNITS` explicit mapping.
  - Entities: all 12 CADF v0.1 core kinds (`Point`, `Line`, `Circle`, `Arc`, `Ellipse`, `Polyline3d`, `LwPolyline`, `Spline`, `Hatch`, `Text`, `MText`, `BlockInsert`/`MINSERT`).
  - Properties & Draw Order: `CommonProps` (ACI, TrueColor, ByLayer, ByBlock, lineweight, ltscale, transparency, visibility) and `AcDbSortentsTable`.
  - D2 Host-DB Sidecar: `RegApp "CADF"` (`CADF_EID` / `CADF_SID` / `CADF_LID` XDATA) + `ACAD_NOD -> CADF_SIDECAR` Xrecord storing `CSDC` blobs split into ordered `310` binary chunks (`<= 127` bytes each).
  - Strict UTF-8 <-> `ACHAR`/`wchar_t` transcoding (UTF-32 on macOS, UTF-16 with surrogate pairs on Windows).

## Building

### macOS (AutoCAD 2025 `arm64` `.bundle` & BricsCAD V24 `x86_64` `.mrx`)

```bash
export ARX_SDK_DIR=/path/to/ObjectARX_2025_Mac
export AUTOCAD_FRAMEWORKS="/Applications/Autodesk/AutoCAD 2025/AutoCAD 2025.app/Contents/Frameworks"
export BRX_SDK_DIR=/path/to/BRX_SDK_25
export BRICSCAD_APP="/Applications/BricsCAD V24.app/Contents/MacOS"

./adapters/arx/scripts/build_macos.sh all   # or: arx | brx
```

### Windows (AutoCAD 2024 `x64` `.arx` & BricsCAD V25 `x64` `.brx`)

```powershell
$env:ARX_SDK_DIR = "C:\SDK\ObjectARX_2024"
$env:BRX_SDK_DIR = "C:\SDK\BRX_SDK_25"

.\adapters\arx\scripts\build_windows.ps1 -Target all   # or: arx | brx
```
