# SPDX-License-Identifier: MIT OR Apache-2.0
# Non-clobbering per-user Windows .cadf "Open With" ProgID registration (P3-D3).
# Registers CADF.AutoCAD.1 and CADF.BricsCAD.1 ONLY under HKCU\Software\Classes\.cadf\OpenWithProgids
# and NEVER modifies HKCU\Software\Classes\.cadf\(Default).

param(
    [switch]$Install,
    [switch]$Uninstall,
    [string]$LauncherPath = ""
)

$ErrorActionPreference = "Stop"

if ($Install -and $Uninstall) {
    throw "Specify either -Install or -Uninstall, not both."
}
if (-not $Install -and -not $Uninstall) {
    throw "Specify -Install -LauncherPath <path> or -Uninstall."
}
if ($Install -and [string]::IsNullOrWhiteSpace($LauncherPath)) {
    throw "-Install requires -LauncherPath <path-to-cadf_launcher.exe>."
}

$ClassesRoot = "HKCU:\Software\Classes"
$OpenWithKey = Join-Path $ClassesRoot ".cadf\OpenWithProgids"

$ProgIds = @(
    @{ Id = "CADF.AutoCAD.1"; Name = "CADF Document (AutoCAD)"; Host = "autocad" },
    @{ Id = "CADF.BricsCAD.1"; Name = "CADF Document (BricsCAD)"; Host = "bricscad" }
)

if ($Install) {
    New-Item -Path $OpenWithKey -Force | Out-Null

    foreach ($Entry in $ProgIds) {
        $ProgKey = Join-Path $ClassesRoot $Entry.Id
        $CmdKey = Join-Path $ProgKey "shell\open\command"

        New-Item -Path $CmdKey -Force | Out-Null
        Set-ItemProperty -Path $ProgKey -Name "(Default)" -Value $Entry.Name
        $CommandLine = "`"$LauncherPath`" --host $($Entry.Host) `"%1`""
        Set-ItemProperty -Path $CmdKey -Name "(Default)" -Value $CommandLine

        # Register under OpenWithProgids ONLY (never touch .cadf (Default) value).
        New-ItemProperty -Path $OpenWithKey -Name $Entry.Id -Value "" -PropertyType String -Force | Out-Null
        Write-Host "[cadf-assoc] Registered non-clobbering OpenWithProgids entry: $($Entry.Id)"
    }
} else {
    foreach ($Entry in $ProgIds) {
        if (Test-Path $OpenWithKey) {
            Remove-ItemProperty -Path $OpenWithKey -Name $Entry.Id -ErrorAction SilentlyContinue
        }
        $ProgKey = Join-Path $ClassesRoot $Entry.Id
        if (Test-Path $ProgKey) {
            Remove-Item -Path $ProgKey -Recurse -Force
        }
        Write-Host "[cadf-assoc] Removed OpenWithProgids entry: $($Entry.Id)"
    }
}
