# SPDX-License-Identifier: MIT OR Apache-2.0
# Builds Windows AutoCAD (.arx, x64) and/or BricsCAD (.brx, x64) CADF adapters.

param(
    [ValidateSet("arx", "brx", "all")]
    [string]$Target = "all",
    [string]$BuildRoot = "$env:TEMP\cadf-p2-build",
    [string]$CargoTargetDir = "$env:TEMP\cadf-p2-target",
    [string]$ArxSdkDir = $env:ARX_SDK_DIR,
    [string]$BrxSdkDir = $env:BRX_SDK_DIR,
    [string]$ArxWinVer = "24",
    [string]$BrxWinLibName = "brx25",
    [ValidateSet("ON", "OFF")]
    [string]$EnableLifecycleReactors = $(if ($env:CADF_ENABLE_LIFECYCLE_REACTORS) { $env:CADF_ENABLE_LIFECYCLE_REACTORS } else { "ON" })
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$AdapterDir = (Resolve-Path (Join-Path $ScriptDir "..")).Path
$RepoRoot = (Resolve-Path (Join-Path $AdapterDir "..\..")).Path

Write-Host "[cadf-adapter] Building cadf-ffi staticlib (x86_64-pc-windows-msvc)..."
$env:CARGO_TARGET_DIR = $CargoTargetDir
cargo build --manifest-path (Join-Path $RepoRoot "Cargo.toml") --release -p cadf-ffi --target x86_64-pc-windows-msvc
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$FfiLib = Join-Path $CargoTargetDir "x86_64-pc-windows-msvc\release\cadf_ffi.lib"
if (-not (Test-Path $FfiLib)) {
    throw "Expected staticlib not found: $FfiLib"
}

function Build-HostTarget {
    param([string]$HostKind)

    $BuildDir = Join-Path $BuildRoot $HostKind.ToLower()
    New-Item -ItemType Directory -Force -Path $BuildDir | Out-Null

    $CmakeArgs = @(
        "-S", $AdapterDir,
        "-B", $BuildDir,
        "-A", "x64",
        "-DCADF_HOST_TARGET=$HostKind",
        "-DCADF_ENABLE_LIFECYCLE_REACTORS=$EnableLifecycleReactors",
        "-DCADF_FFI_LIB=$FfiLib"
    )

    if ($HostKind -eq "ARX") {
        if (-not $ArxSdkDir) { throw "ARX_SDK_DIR must be set for Windows ARX build" }
        $CmakeArgs += "-DARX_SDK_DIR=$ArxSdkDir"
        $CmakeArgs += "-DARX_WIN_VER=$ArxWinVer"
    } else {
        if (-not $BrxSdkDir) { throw "BRX_SDK_DIR must be set for Windows BRX build" }
        $CmakeArgs += "-DBRX_SDK_DIR=$BrxSdkDir"
        $CmakeArgs += "-DBRX_WIN_LIB_NAME=$BrxWinLibName"
    }

    Write-Host "[cadf-adapter] Configuring Windows $HostKind (x64)..."
    & cmake @CmakeArgs
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    Write-Host "[cadf-adapter] Building Windows $HostKind (x64)..."
    & cmake --build $BuildDir --config Release
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

if ($Target -eq "arx" -or $Target -eq "all") {
    Build-HostTarget -HostKind "ARX"
}
if ($Target -eq "brx" -or $Target -eq "all") {
    Build-HostTarget -HostKind "BRX"
}
