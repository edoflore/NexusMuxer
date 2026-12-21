<#
.SYNOPSIS
    Uploads locally built NexusMuxer release artifacts to a GitHub Release via GitHub CLI (`gh`).

.DESCRIPTION
    Reads the current application version from Cargo.toml (unless -Tag is specified),
    verifies that the expected release files exist in dist\ and packaging\, checks that
    GitHub CLI is installed and authenticated, and creates (or updates) a Draft GitHub
    Release with the release assets attached.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\publish-release.ps1
    Creates/updates Draft Release v<Cargo.toml version> with auto-generated notes.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\publish-release.ps1 -NotesFile .\RELEASE_NOTES.md
    Creates/updates Draft Release using release notes from a Markdown file.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\publish-release.ps1 -Tag v1.0.2 -Publish
    Publishes the release immediately instead of creating a draft.
#>
[CmdletBinding()]
param(
    [string]$Tag = "",
    [string]$Title = "",
    [string]$NotesFile = "",
    [string]$Notes = "",
    [switch]$Publish,
    [switch]$SkipBuildCheck
)

$ErrorActionPreference = "Stop"

$RootDir = if (-not [string]::IsNullOrWhiteSpace($PSScriptRoot)) {
    Split-Path -Parent $PSScriptRoot
} else {
    (Get-Location).Path
}

function Write-Step([string]$Msg) {
    Write-Host "`n==> $Msg" -ForegroundColor Cyan
}

function Find-GhCli {
    $cmd = Get-Command "gh.exe" -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $candidates = @(
        "$env:ProgramFiles\GitHub CLI\gh.exe",
        "${env:ProgramFiles(x86)}\GitHub CLI\gh.exe",
        "$env:LOCALAPPDATA\Programs\GitHub CLI\gh.exe"
    )
    foreach ($path in $candidates) {
        if (Test-Path $path) { return $path }
    }
    throw "GitHub CLI (gh.exe) not found. Install it with: winget install --id GitHub.cli --exact"
}

$CargoTomlPath = Join-Path $RootDir "Cargo.toml"
$CargoTomlRaw = Get-Content -Path $CargoTomlPath -Raw
if ($CargoTomlRaw -match '(?m)^version\s*=\s*"([^"]+)"') {
    $AppVersion = $Matches[1]
} else {
    throw "Failed to read version from Cargo.toml"
}

if ([string]::IsNullOrWhiteSpace($Tag)) {
    $Tag = "v$AppVersion"
}
if ([string]::IsNullOrWhiteSpace($Title)) {
    $Title = "NexusMuxer $Tag"
}

$DistDir = Join-Path $RootDir "dist"
$SetupExe = Join-Path $DistDir "NexusMuxer-v$AppVersion-Setup.exe"
$PortableZip = Join-Path $DistDir "NexusMuxer-v$AppVersion-Portable-x64.zip"
$ChecksumsTxt = Join-Path $DistDir "SHA256SUMS.txt"
$NoticesMd = Join-Path $RootDir "packaging\THIRD_PARTY_NOTICES.md"

$Assets = @($SetupExe, $PortableZip, $ChecksumsTxt, $NoticesMd)

if (-not $SkipBuildCheck) {
    Write-Step "Verifying local release artifacts for v$AppVersion"
    $Missing = @()
    foreach ($asset in $Assets) {
        if (-not (Test-Path $asset)) {
            $Missing += $asset
        } else {
            $item = Get-Item $asset
            $sizeMb = [math]::Round($item.Length / 1MB, 2)
            Write-Host "  [OK] $($item.Name) ($sizeMb MB)"
        }
    }
    if ($Missing.Count -gt 0) {
        $list = ($Missing | ForEach-Object { "  - $_" }) -join "`n"
        throw "Missing required release artifact(s):`n$list`nRun .\scripts\build-release.ps1 first."
    }
}

Write-Step "Checking GitHub CLI authentication"
$GhExe = Find-GhCli
& $GhExe auth status
if ($LASTEXITCODE -ne 0) {
    throw "GitHub CLI is not authenticated. Run: `"$GhExe`" auth login"
}

Write-Step "Checking if release '$Tag' already exists on GitHub"
$prevEap = $ErrorActionPreference
$ErrorActionPreference = "Continue"
& $GhExe release view $Tag *> $null
$ReleaseExists = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = $prevEap

Push-Location $RootDir
try {
    if ($ReleaseExists) {
        Write-Step "Release '$Tag' already exists — uploading/overwriting assets"
        & $GhExe release upload $Tag $Assets --clobber
        if ($LASTEXITCODE -ne 0) {
            throw "gh release upload failed with exit code $LASTEXITCODE"
        }

        if (-not [string]::IsNullOrWhiteSpace($NotesFile)) {
            if (-not (Test-Path $NotesFile)) { throw "NotesFile not found: $NotesFile" }
            & $GhExe release edit $Tag --title $Title --notes-file $NotesFile
            if ($LASTEXITCODE -ne 0) { throw "gh release edit failed with exit code $LASTEXITCODE" }
        } elseif (-not [string]::IsNullOrWhiteSpace($Notes)) {
            & $GhExe release edit $Tag --title $Title --notes $Notes
            if ($LASTEXITCODE -ne 0) { throw "gh release edit failed with exit code $LASTEXITCODE" }
        }

        if ($Publish) {
            Write-Step "Publishing release '$Tag'"
            & $GhExe release edit $Tag --draft=false
            if ($LASTEXITCODE -ne 0) { throw "gh release edit --draft=false failed with exit code $LASTEXITCODE" }
        }
    } else {
        $ArgsList = @("release", "create", $Tag) + $Assets + @("--title", $Title)

        if (-not $Publish) {
            $ArgsList += "--draft"
        }

        if (-not [string]::IsNullOrWhiteSpace($NotesFile)) {
            if (-not (Test-Path $NotesFile)) { throw "NotesFile not found: $NotesFile" }
            $ArgsList += @("--notes-file", $NotesFile)
        } elseif (-not [string]::IsNullOrWhiteSpace($Notes)) {
            $ArgsList += @("--notes", $Notes)
        } else {
            $ArgsList += "--generate-notes"
        }

        $ModeLabel = if ($Publish) { "published" } else { "draft" }
        Write-Step "Creating $ModeLabel GitHub Release '$Tag'"
        & $GhExe @ArgsList
        if ($LASTEXITCODE -ne 0) {
            throw "gh release create failed with exit code $LASTEXITCODE"
        }
    }
} finally {
    Pop-Location
}

Write-Host "`nDone! View release with: gh release view $Tag --web" -ForegroundColor Green
