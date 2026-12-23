<#
.SYNOPSIS
    Cleans regenerable Rust/Tauri build caches and obsolete dist artifacts in NexusMuxer.

.DESCRIPTION
    By default, removes incremental caches, temporary staging folders (dist\staging,
    dist\portable_tmp), and superseded release packages in dist\ while keeping tools\,
    certs\, and the current Cargo.toml version artifacts.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\clean.ps1
    Removes incremental caches, dist staging, and old releases.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\clean.ps1 -DebugOnly
    Also removes target\debug and gui\src-tauri\target\debug, keeping release caches.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\clean.ps1 -All
    Runs full cargo clean on both workspaces and cleans staging + old releases.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\clean.ps1 -All -DryRun
    Reports what would be removed without deleting anything.
#>
[CmdletBinding()]
param(
    [switch]$DebugOnly,
    [switch]$All,
    [switch]$IncludeCurrentDist,
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"

$RootDir = if (-not [string]::IsNullOrWhiteSpace($PSScriptRoot)) {
    Split-Path -Parent $PSScriptRoot
} else {
    (Get-Location).Path
}

$CargoTomlPath = Join-Path $RootDir "Cargo.toml"
$CargoTomlRaw = Get-Content -Path $CargoTomlPath -Raw
if ($CargoTomlRaw -match '(?m)^version\s*=\s*"([^"]+)"') {
    $AppVersion = $Matches[1]
} else {
    throw "Failed to read version from Cargo.toml"
}

$GuiManifest = Join-Path $RootDir "gui\src-tauri\Cargo.toml"
$DistDir = Join-Path $RootDir "dist"

$KeepCurrentNames = @(
    "NexusMuxer-v$AppVersion.exe",
    "NexusMuxer-v$AppVersion-Portable-x64.zip",
    "NexusMuxer-v$AppVersion-Setup.exe",
    "SHA256SUMS.txt"
)

function Get-PathSizeBytes([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) {
        return 0L
    }
    $item = Get-Item -LiteralPath $Path -Force
    if (-not $item.PSIsContainer) {
        return [int64]$item.Length
    }
    $sum = (Get-ChildItem -LiteralPath $Path -Recurse -File -Force -ErrorAction SilentlyContinue |
        Measure-Object -Property Length -Sum).Sum
    if ($null -eq $sum) { return 0L }
    return [int64]$sum
}

function Format-Size([int64]$Bytes) {
    if ($Bytes -ge 1GB) {
        return ("{0:N2} GB" -f ($Bytes / 1GB))
    }
    return ("{0:N1} MB" -f ($Bytes / 1MB))
}

$script:ReclaimedBytes = 0L

function Remove-TargetPath([string]$Path, [string]$Label) {
    if (-not (Test-Path -LiteralPath $Path)) {
        return
    }
    $size = Get-PathSizeBytes $Path
    $script:ReclaimedBytes += $size
    $sizeText = Format-Size $size
    if ($DryRun) {
        Write-Host "[DryRun] Would remove $Label ($sizeText): $Path" -ForegroundColor Yellow
    } else {
        Write-Host "Removing $Label ($sizeText)..." -ForegroundColor Cyan
        Remove-Item -LiteralPath $Path -Recurse -Force
    }
}

$BeforeBytes = Get-PathSizeBytes $RootDir
Write-Host "NexusMuxer repo size before cleanup: $(Format-Size $BeforeBytes)" -ForegroundColor DarkGray

# 1. Cargo target directories
if ($All) {
    $rootTarget = Join-Path $RootDir "target"
    $guiTarget = Join-Path $RootDir "gui\src-tauri\target"
    if (Test-Path -LiteralPath $rootTarget) {
        $size = Get-PathSizeBytes $rootTarget
        $script:ReclaimedBytes += $size
        if ($DryRun) {
            Write-Host "[DryRun] Would run cargo clean (root, $(Format-Size $size))" -ForegroundColor Yellow
        } else {
            Write-Host "Running cargo clean (root, $(Format-Size $size))..." -ForegroundColor Cyan
            & cargo clean --manifest-path $CargoTomlPath
            if ($LASTEXITCODE -ne 0) { throw "cargo clean (root) failed with exit $LASTEXITCODE" }
        }
    }
    if ((Test-Path -LiteralPath $GuiManifest) -and (Test-Path -LiteralPath $guiTarget)) {
        $size = Get-PathSizeBytes $guiTarget
        $script:ReclaimedBytes += $size
        if ($DryRun) {
            Write-Host "[DryRun] Would run cargo clean (gui, $(Format-Size $size))" -ForegroundColor Yellow
        } else {
            Write-Host "Running cargo clean (gui, $(Format-Size $size))..." -ForegroundColor Cyan
            & cargo clean --manifest-path $GuiManifest
            if ($LASTEXITCODE -ne 0) { throw "cargo clean (gui) failed with exit $LASTEXITCODE" }
        }
    }
} elseif ($DebugOnly) {
    Remove-TargetPath (Join-Path $RootDir "target\debug") "root debug target"
    Remove-TargetPath (Join-Path $RootDir "gui\src-tauri\target\debug") "GUI debug target"
} else {
    foreach ($incRel in @(
        "target\debug\incremental",
        "target\release\incremental",
        "gui\src-tauri\target\debug\incremental",
        "gui\src-tauri\target\release\incremental"
    )) {
        Remove-TargetPath (Join-Path $RootDir $incRel) $incRel
    }
}

# 2. Temporary dist staging directories
Remove-TargetPath (Join-Path $DistDir "staging") "dist\staging"
Remove-TargetPath (Join-Path $DistDir "portable_tmp") "dist\portable_tmp"

# 3. Release artifacts in dist\
if (Test-Path -LiteralPath $DistDir) {
    $distFiles = Get-ChildItem -LiteralPath $DistDir -File -ErrorAction SilentlyContinue
    foreach ($f in $distFiles) {
        if ($IncludeCurrentDist) {
            Remove-TargetPath $f.FullName "dist\$($f.Name)"
        } elseif (($f.Name -match '^NexusMuxer-v\d+\.\d+\.\d+.*\.(exe|zip)$') -and ($KeepCurrentNames -notcontains $f.Name)) {
            Remove-TargetPath $f.FullName "old release dist\$($f.Name)"
        }
    }
}

if ($DryRun) {
    Write-Host "`n[DryRun] Total reclaimable: $(Format-Size $script:ReclaimedBytes)" -ForegroundColor Green
} else {
    $AfterBytes = Get-PathSizeBytes $RootDir
    Write-Host "`nCleanup complete. Reclaimed ~$(Format-Size $script:ReclaimedBytes)." -ForegroundColor Green
    Write-Host "NexusMuxer repo size after cleanup: $(Format-Size $AfterBytes)" -ForegroundColor Green
}
