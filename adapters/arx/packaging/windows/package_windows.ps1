# SPDX-License-Identifier: MIT OR Apache-2.0
# Packages Windows CADF.bundle, cadf_launcher.exe, portable zip, WiX v4 .msi, and SHA256SUMS.txt.
# Supports secret-gated -Mode release (fail-closed) and -Mode unsigned-preview.

param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [ValidateSet("release", "unsigned-preview")]
    [string]$Mode = "unsigned-preview",
    [Parameter(Mandatory = $true)]
    [string]$OutDir,
    [switch]$SkipMsi
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$PackagingDir = (Resolve-Path (Join-Path $ScriptDir "..")).Path
$TemplateXml = Join-Path $PackagingDir "PackageContents.xml.in"
$LauncherSrcDir = Join-Path $ScriptDir "launcher"
$WxsPath = Join-Path $ScriptDir "CADFAdapter.wxs"

$TimestampUrl = if ($env:WIN_SIGN_TIMESTAMP_URL) { $env:WIN_SIGN_TIMESTAMP_URL } else { "http://timestamp.digicert.com" }
$TempPfxPath = $null

if ($Mode -eq "release") {
    if (-not $env:WIN_SIGN_CERT_PFX -and -not $env:WIN_SIGN_CERT_SHA1) {
        throw "release mode requires WIN_SIGN_CERT_PFX or WIN_SIGN_CERT_SHA1 to be set."
    }
    if (-not (Get-Command signtool.exe -ErrorAction SilentlyContinue)) {
        throw "release mode requires signtool.exe on PATH."
    }
    if (-not $SkipMsi -and -not (Get-Command wix -ErrorAction SilentlyContinue)) {
        throw "release mode requires WiX v4 CLI ('wix') on PATH."
    }
}

function Invoke-CodeSign {
    param([string]$FilePath)
    if ($Mode -ne "release") {
        return
    }
    $SignArgs = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256")
    if ($env:WIN_SIGN_CERT_SHA1) {
        $SignArgs += @("/sha1", $env:WIN_SIGN_CERT_SHA1)
    } else {
        if (-not $script:TempPfxPath) {
            if (Test-Path $env:WIN_SIGN_CERT_PFX) {
                $script:TempPfxPath = $env:WIN_SIGN_CERT_PFX
            } else {
                $script:TempPfxPath = Join-Path $WorkDir "signing_cert.pfx"
                [IO.File]::WriteAllBytes($script:TempPfxPath, [Convert]::FromBase64String($env:WIN_SIGN_CERT_PFX))
            }
        }
        $SignArgs += @("/f", $script:TempPfxPath)
        if ($env:WIN_SIGN_CERT_PASSWORD) {
            $SignArgs += @("/p", $env:WIN_SIGN_CERT_PASSWORD)
        }
    }
    $SignArgs += $FilePath
    Write-Host "[cadf-pkg-win] Signing: $FilePath"
    & signtool.exe @SignArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool.exe failed for $FilePath (exit $LASTEXITCODE)"
    }
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path

$WorkDir = Join-Path ([IO.Path]::GetTempPath()) ("cadf-win-pkg-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null

try {
    $StageDir = Join-Path $WorkDir "stage"
    $BundleDir = Join-Path $StageDir "CADF.bundle"
    $ContentsWin64 = Join-Path $BundleDir "Contents\Win64"
    $ScriptsDir = Join-Path $BundleDir "Contents\Scripts"
    New-Item -ItemType Directory -Force -Path $ContentsWin64, $ScriptsDir | Out-Null

    Write-Host "[cadf-pkg-win] Rendering PackageContents.xml (version $Version)..."
    $XmlContent = (Get-Content -Raw -Path $TemplateXml) -replace "@CADF_VERSION@", $Version
    Set-Content -Path (Join-Path $BundleDir "PackageContents.xml") -Value $XmlContent -Encoding UTF8

    Copy-Item (Join-Path $ScriptDir "register_bricscad_demandload.ps1") $ScriptsDir
    Copy-Item (Join-Path $LauncherSrcDir "register_file_assoc.ps1") $ScriptsDir

    $BinaryMap = @(
        @{ Env = "CADF_WIN_ARX_24_ARX"; Sub = "AutoCAD2024"; Name = "cadf_adapter.arx" },
        @{ Env = "CADF_WIN_ARX_25_ARX"; Sub = "AutoCAD2025"; Name = "cadf_adapter.arx" },
        @{ Env = "CADF_WIN_ARX_27_ARX"; Sub = "AutoCAD2027"; Name = "cadf_adapter.arx" },
        @{ Env = "CADF_WIN_BRX_24_BRX"; Sub = "BricsCAD24";  Name = "cadf_adapter.brx" },
        @{ Env = "CADF_WIN_BRX_25_BRX"; Sub = "BricsCAD25";  Name = "cadf_adapter.brx" }
    )

    $StagedBinaries = @()
    foreach ($Entry in $BinaryMap) {
        $SrcPath = [Environment]::GetEnvironmentVariable($Entry.Env)
        if ($SrcPath -and (Test-Path $SrcPath)) {
            $DestSub = Join-Path $ContentsWin64 $Entry.Sub
            New-Item -ItemType Directory -Force -Path $DestSub | Out-Null
            $DestFile = Join-Path $DestSub $Entry.Name
            Copy-Item -Path $SrcPath -Destination $DestFile -Force
            $StagedBinaries += $DestFile
            Write-Host "[cadf-pkg-win] Staged $($Entry.Sub)\$($Entry.Name)"
        }
    }

    if ($StagedBinaries.Count -eq 0) {
        throw "At least one Windows adapter binary input must exist (CADF_WIN_ARX_*_ARX or CADF_WIN_BRX_*_BRX)."
    }

    Write-Host "[cadf-pkg-win] Building cadf_launcher.exe..."
    $LauncherBuild = Join-Path $WorkDir "launcher-build"
    & cmake -S $LauncherSrcDir -B $LauncherBuild -A x64
    if ($LASTEXITCODE -ne 0) { throw "CMake configure for cadf_launcher failed" }
    & cmake --build $LauncherBuild --config Release
    if ($LASTEXITCODE -ne 0) { throw "CMake build for cadf_launcher failed" }

    $LauncherExe = Join-Path $LauncherBuild "Release\cadf_launcher.exe"
    if (-not (Test-Path $LauncherExe)) {
        throw "Built cadf_launcher.exe not found at $LauncherExe"
    }
    $StagedLauncher = Join-Path $StageDir "cadf_launcher.exe"
    Copy-Item -Path $LauncherExe -Destination $StagedLauncher -Force

    if ($Mode -eq "release") {
        foreach ($Bin in $StagedBinaries) {
            Invoke-CodeSign -FilePath $Bin
        }
        Invoke-CodeSign -FilePath $StagedLauncher
    } else {
        Write-Host "[cadf-pkg-win] unsigned-preview mode: skipping signtool.exe binary signing."
    }

    $Artifacts = @()

    $ZipName = "CADFAdapter-v$Version-win64-bundle-portable.zip"
    $ZipPath = Join-Path $OutDir $ZipName
    if (Test-Path $ZipPath) { Remove-Item $ZipPath -Force }
    Write-Host "[cadf-pkg-win] Creating portable archive: $ZipName..."
    Compress-Archive -Path @($BundleDir, $StagedLauncher) -DestinationPath $ZipPath
    $Artifacts += $ZipPath

    if (-not $SkipMsi) {
        if (-not (Get-Command wix -ErrorAction SilentlyContinue)) {
            throw "WiX v4 CLI ('wix') not found on PATH. Install WiX v4 or pass -SkipMsi for unsigned-preview."
        }
        $MsiName = "CADFAdapter-v$Version-win64.msi"
        $MsiPath = Join-Path $OutDir $MsiName
        Write-Host "[cadf-pkg-win] Building WiX v4 MSI: $MsiName..."
        & wix build $WxsPath -arch x64 -d "CadfVersion=$Version" -d "StageDir=$StageDir" -o $MsiPath
        if ($LASTEXITCODE -ne 0) { throw "wix build failed (exit $LASTEXITCODE)" }

        if ($Mode -eq "release") {
            Invoke-CodeSign -FilePath $MsiPath
        } else {
            Write-Host "[cadf-pkg-win] unsigned-preview mode: skipping signtool.exe MSI signing."
        }
        $Artifacts += $MsiPath
    }

    Write-Host "[cadf-pkg-win] Writing SHA256SUMS.txt..."
    $ChecksumLines = @()
    foreach ($File in $Artifacts) {
        $Hash = (Get-FileHash -Algorithm SHA256 -Path $File).Hash.ToLowerInvariant()
        $Leaf = Split-Path -Leaf $File
        $ChecksumLines += "$Hash  $Leaf"
    }
    Set-Content -Path (Join-Path $OutDir "SHA256SUMS.txt") -Value $ChecksumLines -Encoding ASCII
    Write-Host "[cadf-pkg-win] Done. Outputs in $OutDir."
} finally {
    if ($WorkDir -and (Test-Path $WorkDir)) {
        Remove-Item -Recurse -Force $WorkDir -ErrorAction SilentlyContinue
    }
}
