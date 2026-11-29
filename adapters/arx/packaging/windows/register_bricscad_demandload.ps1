# SPDX-License-Identifier: MIT OR Apache-2.0
# Per-user HKCU DemandLoad registrar/unregistrar for Windows BricsCAD V24/V25.

param(
    [switch]$Install,
    [switch]$Uninstall,
    [string]$BrxPath = "",
    [string[]]$Versions = @("V24x64", "V25x64"),
    [string]$DefaultLanguage = "en_US"
)

$ErrorActionPreference = "Stop"

if ($Install -and $Uninstall) {
    throw "Specify either -Install or -Uninstall, not both."
}
if (-not $Install -and -not $Uninstall) {
    throw "Specify -Install -BrxPath <path> or -Uninstall."
}
if ($Install -and [string]::IsNullOrWhiteSpace($BrxPath)) {
    throw "-Install requires -BrxPath <path-to-cadf_adapter.brx>."
}

$AppName = "CADFAdapter"
$BaseRoot = "HKCU:\Software\Bricsys\BricsCAD"

function Get-TargetLanguages {
    param([string]$Version)
    $VerPath = Join-Path $BaseRoot $Version
    $Langs = @()
    if (Test-Path $VerPath) {
        Get-ChildItem -Path $VerPath -ErrorAction SilentlyContinue | ForEach-Object {
            $Name = $_.PSChildName
            if ($Name -match '^[a-z]{2}_[A-Z]{2}$') {
                $Langs += $Name
            }
        }
    }
    if ($Langs.Count -eq 0) {
        $Langs = @($DefaultLanguage)
    }
    return $Langs
}

foreach ($Ver in $Versions) {
    $Langs = Get-TargetLanguages -Version $Ver
    foreach ($Lang in $Langs) {
        $AppKey = Join-Path $BaseRoot "$Ver\$Lang\Applications\$AppName"
        if ($Install) {
            New-Item -Path $AppKey -Force | Out-Null
            New-ItemProperty -Path $AppKey -Name "LOADCTRLS" -Value 2 -PropertyType DWord -Force | Out-Null
            New-ItemProperty -Path $AppKey -Name "LOADER" -Value $BrxPath -PropertyType String -Force | Out-Null
            New-ItemProperty -Path $AppKey -Name "DESCRIPTION" -Value "CADF Official Adapter" -PropertyType String -Force | Out-Null

            $CmdKey = Join-Path $AppKey "Commands"
            New-Item -Path $CmdKey -Force | Out-Null
            New-ItemProperty -Path $CmdKey -Name "CADFOPEN" -Value "CADFOPEN" -PropertyType String -Force | Out-Null
            New-ItemProperty -Path $CmdKey -Name "CADFSAVE" -Value "CADFSAVE" -PropertyType String -Force | Out-Null
            New-ItemProperty -Path $CmdKey -Name "CADFSAVEAS" -Value "CADFSAVEAS" -PropertyType String -Force | Out-Null

            Write-Host "[cadf-brx] Registered DemandLoad: $AppKey -> $BrxPath"
        } else {
            if (Test-Path $AppKey) {
                Remove-Item -Path $AppKey -Recurse -Force
                Write-Host "[cadf-brx] Unregistered DemandLoad: $AppKey"
            }
        }
    }
}
