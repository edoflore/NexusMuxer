<#
.SYNOPSIS
    Downloads, compiles (minimal GPAC MP4Box), and SHA-256 verifies all external
    Windows x64 binaries for NexusMuxer (NexMux) into .\tools and vc_redist.x64.exe
    into .\packaging\redist.
#>
[CmdletBinding()]
param(
    [string]$ToolsDir = "",
    [string]$RedistDir = "",
    [switch]$Force,
    [switch]$VerifyOnly,
    [switch]$IncludeExtras
)

$ErrorActionPreference = "Stop"
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
$ProgressPreference = "SilentlyContinue"

$ScriptDir = if (-not [string]::IsNullOrWhiteSpace($PSScriptRoot)) {
    $PSScriptRoot
} else {
    Split-Path -Parent $MyInvocation.MyCommand.Path
}
$BaseDir = Split-Path -Parent $ScriptDir
$LockPath = Join-Path $ScriptDir "tools-lock.json"

if (-not (Test-Path $LockPath)) {
    throw "Toolchain lock file not found: $LockPath"
}
$Lock = Get-Content -Path $LockPath -Raw | ConvertFrom-Json

if ([string]::IsNullOrWhiteSpace($ToolsDir)) {
    $ToolsDir = Join-Path $BaseDir "tools"
}
if ([string]::IsNullOrWhiteSpace($RedistDir)) {
    $RedistDir = Join-Path $BaseDir "packaging\redist"
}

function Write-Step([string]$msg) {
    Write-Host "`n==> $msg" -ForegroundColor Cyan
}

function Get-Sha256Lower([string]$Path) {
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Assert-FileSha256([string]$Path, [string]$ExpectedSha256, [string]$Label) {
    if (-not (Test-Path $Path)) {
        throw "Missing file for SHA-256 verification ($Label): $Path"
    }
    $actual = Get-Sha256Lower $Path
    $expected = $ExpectedSha256.Trim().ToLowerInvariant()
    if ($actual -ne $expected) {
        Remove-Item -Path $Path -Force -ErrorAction SilentlyContinue
        throw "SHA-256 mismatch for $Label ($Path): expected=$expected, actual=$actual"
    }
    Write-Host "    SHA-256 OK ($Label): $actual" -ForegroundColor DarkGreen
}

function Get-PeImports([string]$Path) {
    $bytes = [System.IO.File]::ReadAllBytes($Path)
    $peOffset = [BitConverter]::ToInt32($bytes, 0x3C)
    $magic = [BitConverter]::ToUInt16($bytes, $peOffset + 24)
    $isPe32Plus = ($magic -eq 0x20B)
    $numSections = [BitConverter]::ToUInt16($bytes, $peOffset + 6)
    $optSize = [BitConverter]::ToUInt16($bytes, $peOffset + 20)
    $ddOffset = if ($isPe32Plus) { $peOffset + 24 + 112 } else { $peOffset + 24 + 96 }
    $importRva = [BitConverter]::ToUInt32($bytes, $ddOffset + 8)
    if ($importRva -eq 0) { return @() }
    $secStart = $peOffset + 24 + $optSize
    $sections = @()
    for ($i = 0; $i -lt $numSections; $i++) {
        $off = $secStart + ($i * 40)
        $sections += [PSCustomObject]@{
            VA = [BitConverter]::ToUInt32($bytes, $off + 12)
            VSize = [BitConverter]::ToUInt32($bytes, $off + 8)
            RawSize = [BitConverter]::ToUInt32($bytes, $off + 16)
            RawPtr = [BitConverter]::ToUInt32($bytes, $off + 20)
        }
    }
    $dlls = @()
    $impOff = -1
    foreach ($s in $sections) {
        $sz = [Math]::Max($s.VSize, $s.RawSize)
        if ($importRva -ge $s.VA -and $importRva -lt ($s.VA + $sz)) {
            $impOff = ($importRva - $s.VA) + $s.RawPtr
            break
        }
    }
    if ($impOff -lt 0) { return @() }
    while ($true) {
        $nameRva = [BitConverter]::ToUInt32($bytes, $impOff + 12)
        if ($nameRva -eq 0) { break }
        $nameOff = -1
        foreach ($s in $sections) {
            $sz = [Math]::Max($s.VSize, $s.RawSize)
            if ($nameRva -ge $s.VA -and $nameRva -lt ($s.VA + $sz)) {
                $nameOff = ($nameRva - $s.VA) + $s.RawPtr
                break
            }
        }
        if ($nameOff -ge 0) {
            $sb = New-Object System.Text.StringBuilder
            while ($nameOff -lt $bytes.Length -and $bytes[$nameOff] -ne 0) {
                [void]$sb.Append([char]$bytes[$nameOff])
                $nameOff++
            }
            $dlls += $sb.ToString()
        }
        $impOff += 20
    }
    return $dlls
}

function Invoke-VerifyOnly {
    Write-Step "Verifying toolchain integrity (SHA-256 + security audit)"
    $manifestPath = Join-Path $ToolsDir "tools-manifest.json"
    if (-not (Test-Path $manifestPath)) {
        throw "Missing manifest: $manifestPath. Run fetch-tools.ps1."
    }
    $manifest = Get-Content -Path $manifestPath -Raw | ConvertFrom-Json

    foreach ($prop in $Lock.tools.PSObject.Properties) {
        $key = $prop.Name
        $spec = $prop.Value
        $entry = $manifest.tools.$key
        if (-not $entry) {
            throw "Tool '$key' missing from tools-manifest.json."
        }
        if ($entry.version -ne $spec.version) {
            throw "Version mismatch for '$key': manifest=$($entry.version), lock=$($spec.version)"
        }
        if ($entry.archive_sha256 -ne $spec.sha256) {
            throw "Archive SHA-256 mismatch for '$key': manifest=$($entry.archive_sha256), lock=$($spec.sha256)"
        }
        if (-not $entry.files -or $entry.files.Count -eq 0) {
            throw "No files recorded in manifest for '$key'."
        }
        foreach ($f in $entry.files) {
            $rel = $f.path -replace '/', '\'
            $full = Join-Path $ToolsDir $rel
            Assert-FileSha256 $full $f.sha256 "$key/$($f.path)"
        }
    }

    $vcPath = Join-Path $RedistDir "vc_redist.x64.exe"
    Assert-FileSha256 $vcPath $Lock.redist.vc_redist_x64.sha256 "vc_redist.x64.exe"

    # Security audit: no SoX, no OpenSSL 1.1.0f, no duplicate FFmpeg DLLs
    if (Test-Path (Join-Path $ToolsDir "sox")) {
        throw "Audit failed: found legacy tools\sox directory"
    }
    $soxExe = Get-ChildItem -Path $ToolsDir -Recurse -Filter "sox.exe" -ErrorAction SilentlyContinue
    if ($soxExe) {
        throw "Audit failed: found sox.exe at $($soxExe.FullName)"
    }
    $badSsl = Get-ChildItem -Path $ToolsDir -Recurse -File | Where-Object {
        $_.Name -ieq "libsslMD.dll" -or $_.Name -ieq "libcryptoMD.dll"
    }
    if ($badSsl) {
        throw "Audit failed: found legacy OpenSSL DLL at $($badSsl[0].FullName)"
    }
    $ffmpegDir = (Join-Path $ToolsDir "ffmpeg").ToLowerInvariant()
    $dupAv = Get-ChildItem -Path $ToolsDir -Recurse -File | Where-Object {
        ($_.Name -match '^(avcodec|avformat|avfilter|avdevice|avutil|swresample|swscale)-\d+\.dll$') -and
        ($_.DirectoryName.ToLowerInvariant() -ne $ffmpegDir)
    }
    if ($dupAv) {
        throw "Audit failed: duplicate FFmpeg DLL outside tools\ffmpeg\: $($dupAv[0].FullName)"
    }

    $toolCount = @($Lock.tools.PSObject.Properties).Count
    Write-Host "`nSHA-256 verification and security audit passed for all $toolCount tools + vc_redist.x64.exe!" -ForegroundColor Green
}

if ($VerifyOnly) {
    Invoke-VerifyOnly
    exit 0
}

function Find-7Zip {
    $cmd = Get-Command "7z.exe" -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $candidates = @(
        "$env:ProgramFiles\7-Zip\7z.exe",
        "${env:ProgramFiles(x86)}\7-Zip\7z.exe"
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) { return $c }
    }
    return $null
}

function Find-MSBuild {
    $cmd = Get-Command "MSBuild.exe" -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $found = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\MSBuild.exe" 2>$null | Select-Object -First 1
        if ($found -and (Test-Path $found)) { return $found }
    }
    return $null
}

function Download-Verified([string]$Url, [string]$OutFile, [string]$ExpectedSha256, [string]$Label) {
    Write-Host "    Download: $Url" -ForegroundColor DarkGray
    $maxAttempts = 3
    $ok = $false
    for ($attempt = 1; $attempt -le $maxAttempts; $attempt++) {
        & curl.exe -fL --retry 5 --retry-delay 2 --retry-all-errors --progress-bar -o $OutFile $Url
        if ($LASTEXITCODE -eq 0) {
            $ok = $true
            break
        }
        if ($attempt -lt $maxAttempts) {
            Write-Warning "Download attempt $attempt/$maxAttempts failed (curl exit $LASTEXITCODE) for $Label; retrying in 2s..."
            Start-Sleep -Seconds 2
        }
    }
    if (-not $ok) {
        throw "Download failed (curl exit $LASTEXITCODE): $Url"
    }
    Assert-FileSha256 $OutFile $ExpectedSha256 $Label
}

function Extract-Zip([string]$ZipPath, [string]$DestDir) {
    New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    Expand-Archive -Path $ZipPath -DestinationPath $DestDir -Force
}

function Extract-7z([string]$SevenZipExe, [string]$ArchivePath, [string]$DestDir) {
    New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    & $SevenZipExe x $ArchivePath "-o$DestDir" -y | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "7-Zip extraction failed on $ArchivePath (exit $LASTEXITCODE)"
    }
}

function New-ManifestEntry([string]$Key, $Spec, [string[]]$RelPaths) {
    $filesArr = @()
    foreach ($rel in ($RelPaths | Sort-Object -Unique)) {
        $full = Join-Path $ToolsDir ($rel -replace '/', '\')
        if (-not (Test-Path $full)) {
            throw "Expected file missing for manifest ($Key): $full"
        }
        $filesArr += [ordered]@{
            path   = ($rel -replace '\\', '/')
            sha256 = (Get-Sha256Lower $full)
            bytes  = (Get-Item $full).Length
        }
    }
    return [ordered]@{
        version         = $Spec.version
        license         = $Spec.license
        source          = $Spec.url
        source_code_url = $Spec.source_code_url
        archive_sha256  = $Spec.sha256
        subdir          = $Spec.subdir
        files           = $filesArr
    }
}

$TempDir = Join-Path $env:TEMP ("nexmux_fetch_" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Path $ToolsDir -Force | Out-Null
New-Item -ItemType Directory -Path $RedistDir -Force | Out-Null
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

$Manifest = [ordered]@{
    generated_at_utc = (Get-Date).ToUniversalTime().ToString("o")
    architecture     = $Lock.architecture
    tools            = [ordered]@{}
}

$SevenZip = Find-7Zip
if (-not $SevenZip) {
    Write-Warning "7z.exe not found. MKVToolNix (.7z) and GPU encoders (.7z) require 7-Zip."
    Write-Warning "Install it with: winget install --id 7zip.7zip"
}

try {
    # Preemptive cleanup of any obsolete remnants (SoX, GPAC OpenSSL, legacy root ffmpeg)
    $legacySoxDir = Join-Path $ToolsDir "sox"
    if (Test-Path $legacySoxDir) {
        Write-Step "Removing legacy SoX (replaced by FFmpeg libsoxr/rubberband)"
        Remove-Item -Path $legacySoxDir -Recurse -Force
    }
    foreach ($legacy in @("ffmpeg.exe", "ffprobe.exe")) {
        $legacyPath = Join-Path $ToolsDir $legacy
        if (Test-Path $legacyPath) { Remove-Item -Path $legacyPath -Force }
    }

    # ------------------------------------------------------------------
    # 1. FFmpeg + FFprobe (pinned 9.1 win64-gpl-shared)
    # ------------------------------------------------------------------
    $ffSpec = $Lock.tools.ffmpeg
    Write-Step "FFmpeg & FFprobe ($($ffSpec.version))"
    $FfmpegDir = Join-Path $ToolsDir "ffmpeg"
    if ($Force -or -not (Test-Path (Join-Path $FfmpegDir "ffmpeg.exe")) -or -not (Test-Path (Join-Path $FfmpegDir "ffprobe.exe"))) {
        $zip = Join-Path $TempDir "ffmpeg_shared.zip"
        $ext = Join-Path $TempDir "ffmpeg_shared"
        Download-Verified $ffSpec.url $zip $ffSpec.sha256 "ffmpeg"
        Extract-Zip $zip $ext
        if (Test-Path $FfmpegDir) { Remove-Item -Path $FfmpegDir -Recurse -Force }
        New-Item -ItemType Directory -Path $FfmpegDir -Force | Out-Null
        Get-ChildItem -Path $ext -Recurse -File | Where-Object {
            $_.Name -eq "ffmpeg.exe" -or $_.Name -eq "ffprobe.exe" -or $_.Extension -eq ".dll"
        } | ForEach-Object {
            Copy-Item $_.FullName -Destination (Join-Path $FfmpegDir $_.Name) -Force
        }
    } else {
        Write-Host "    Already present in tools\ffmpeg (use -Force to re-download)." -ForegroundColor Green
    }
    $ffFiles = Get-ChildItem -Path $FfmpegDir -File | ForEach-Object { "ffmpeg/$($_.Name)" }
    $Manifest.tools["ffmpeg"] = New-ManifestEntry "ffmpeg" $ffSpec $ffFiles

    # ------------------------------------------------------------------
    # 2. dovi_tool (pinned)
    # ------------------------------------------------------------------
    $dvSpec = $Lock.tools.dovi_tool
    Write-Step "dovi_tool ($($dvSpec.version))"
    if ($Force -or -not (Test-Path (Join-Path $ToolsDir "dovi_tool.exe"))) {
        $zip = Join-Path $TempDir "dovi_tool.zip"
        $ext = Join-Path $TempDir "dovi_tool"
        Download-Verified $dvSpec.url $zip $dvSpec.sha256 "dovi_tool"
        Extract-Zip $zip $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "dovi_tool.exe" | Select-Object -First 1
        Copy-Item $exe.FullName -Destination (Join-Path $ToolsDir "dovi_tool.exe") -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $Manifest.tools["dovi_tool"] = New-ManifestEntry "dovi_tool" $dvSpec @("dovi_tool.exe")

    # ------------------------------------------------------------------
    # 3. hdr10plus_tool (pinned)
    # ------------------------------------------------------------------
    $h10Spec = $Lock.tools.hdr10plus_tool
    Write-Step "hdr10plus_tool ($($h10Spec.version))"
    if ($Force -or -not (Test-Path (Join-Path $ToolsDir "hdr10plus_tool.exe"))) {
        $zip = Join-Path $TempDir "hdr10plus_tool.zip"
        $ext = Join-Path $TempDir "hdr10plus_tool"
        Download-Verified $h10Spec.url $zip $h10Spec.sha256 "hdr10plus_tool"
        Extract-Zip $zip $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "hdr10plus_tool.exe" | Select-Object -First 1
        Copy-Item $exe.FullName -Destination (Join-Path $ToolsDir "hdr10plus_tool.exe") -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $Manifest.tools["hdr10plus_tool"] = New-ManifestEntry "hdr10plus_tool" $h10Spec @("hdr10plus_tool.exe")

    # ------------------------------------------------------------------
    # 4. tsMuxeR (pinned)
    # ------------------------------------------------------------------
    $tsSpec = $Lock.tools.tsmuxer
    Write-Step "tsMuxeR ($($tsSpec.version))"
    if ($Force -or -not (Test-Path (Join-Path $ToolsDir "tsMuxeR.exe"))) {
        $zip = Join-Path $TempDir "tsmuxer.zip"
        $ext = Join-Path $TempDir "tsmuxer"
        Download-Verified $tsSpec.url $zip $tsSpec.sha256 "tsmuxer"
        Extract-Zip $zip $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "tsMuxeR.exe" | Select-Object -First 1
        Copy-Item $exe.FullName -Destination (Join-Path $ToolsDir "tsMuxeR.exe") -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $Manifest.tools["tsmuxer"] = New-ManifestEntry "tsmuxer" $tsSpec @("tsMuxeR.exe")

    # ------------------------------------------------------------------
    # 5. MediaInfo CLI (pinned)
    # ------------------------------------------------------------------
    $miSpec = $Lock.tools.mediainfo_cli
    Write-Step "MediaInfo CLI ($($miSpec.version))"
    if ($Force -or -not (Test-Path (Join-Path $ToolsDir "MediaInfo.exe"))) {
        $zip = Join-Path $TempDir "mediainfo_cli.zip"
        $ext = Join-Path $TempDir "mediainfo_cli"
        Download-Verified $miSpec.url $zip $miSpec.sha256 "mediainfo_cli"
        Extract-Zip $zip $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "MediaInfo.exe" | Select-Object -First 1
        Copy-Item $exe.FullName -Destination (Join-Path $ToolsDir "MediaInfo.exe") -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $miDllPath = Join-Path $ToolsDir "MediaInfo.dll"
    if (-not $IncludeExtras -and (Test-Path $miDllPath)) {
        Remove-Item -Path $miDllPath -Force
    }
    $Manifest.tools["mediainfo_cli"] = New-ManifestEntry "mediainfo_cli" $miSpec @("MediaInfo.exe")

    # ------------------------------------------------------------------
    # 6. MKVToolNix (pinned)
    # ------------------------------------------------------------------
    $mkvSpec = $Lock.tools.mkvtoolnix
    Write-Step "MKVToolNix Portable 64-bit ($($mkvSpec.version))"
    $needMkv = $Force -or -not (Test-Path (Join-Path $ToolsDir "mkvmerge.exe")) -or -not (Test-Path (Join-Path $ToolsDir "mkvextract.exe")) -or -not (Test-Path (Join-Path $ToolsDir "mkvpropedit.exe"))
    if ($needMkv) {
        if (-not $SevenZip) {
            throw "7z.exe is required to extract MKVToolNix (.7z). Install it with: winget install --id 7zip.7zip"
        }
        $arch = Join-Path $TempDir "mkvtoolnix.7z"
        $ext = Join-Path $TempDir "mkvtoolnix"
        Download-Verified $mkvSpec.url $arch $mkvSpec.sha256 "mkvtoolnix"
        Extract-7z $SevenZip $arch $ext
        foreach ($bin in @("mkvmerge.exe", "mkvextract.exe", "mkvpropedit.exe")) {
            $f = Get-ChildItem -Path $ext -Recurse -Filter $bin | Select-Object -First 1
            if (-not $f) { throw "$bin not found in MKVToolNix archive" }
            Copy-Item $f.FullName -Destination (Join-Path $ToolsDir $bin) -Force
        }
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $Manifest.tools["mkvtoolnix"] = New-ManifestEntry "mkvtoolnix" $mkvSpec @("mkvmerge.exe", "mkvextract.exe", "mkvpropedit.exe")

    # ------------------------------------------------------------------
    # 7. GPAC / MP4Box minimal (built from v26.07.0 MP4Box_only|x64, zero OpenSSL & zero FFmpeg)
    # ------------------------------------------------------------------
    $gpacSpec = $Lock.tools.gpac
    Write-Step "GPAC / MP4Box minimal ($($gpacSpec.version) - zero OpenSSL)"
    $GpacDir = Join-Path $ToolsDir "gpac"
    $Mp4BoxExe = Join-Path $GpacDir "MP4Box.exe"
    $hasLegacyGpacDlls = (Test-Path $GpacDir) -and ((Get-ChildItem -Path $GpacDir -Filter "*.dll" -ErrorAction SilentlyContinue).Count -gt 0)
    if ($Force -or $hasLegacyGpacDlls -or -not (Test-Path $Mp4BoxExe)) {
        $msbuild = Find-MSBuild
        if (-not $msbuild) {
            throw "MSBuild.exe (Visual Studio 2022 Build Tools) not found to compile minimal GPAC MP4Box."
        }
        $tgz = Join-Path $TempDir "gpac.tar.gz"
        $srcRoot = Join-Path $TempDir "gpac_src"
        Download-Verified $gpacSpec.url $tgz $gpacSpec.sha256 "gpac"
        New-Item -ItemType Directory -Path $srcRoot -Force | Out-Null
        & tar.exe -xzf $tgz -C $srcRoot
        if ($LASTEXITCODE -ne 0) { throw "tar.gz extraction failed for GPAC" }

        $sln = Get-ChildItem -Path $srcRoot -Recurse -Filter "gpac_mp4box_mini.sln" | Select-Object -First 1
        if (-not $sln) { throw "gpac_mp4box_mini.sln not found in GPAC sources" }

        Write-Host "    Building with MSBuild (Release - MP4Box_only | x64)..." -ForegroundColor DarkGray
        & $msbuild $sln.FullName "/p:Configuration=Release - MP4Box_only" "/p:Platform=x64" "/p:PlatformToolset=v143" "/p:WindowsTargetPlatformVersion=10.0" "/m" "/v:minimal" "/nologo"
        if ($LASTEXITCODE -ne 0) {
            throw "MSBuild compilation of GPAC MP4Box_only failed (exit $LASTEXITCODE)"
        }

        $gpacRepoDir = Split-Path -Parent (Split-Path -Parent $sln.DirectoryName)
        $builtExe = Get-ChildItem -Path (Join-Path $gpacRepoDir "bin") -Recurse -Filter "mp4box.exe" | Where-Object {
            $_.FullName -match 'x64' -and $_.FullName -match 'MP4Box_only'
        } | Select-Object -First 1
        if (-not $builtExe) {
            $builtExe = Get-ChildItem -Path $gpacRepoDir -Recurse -Filter "mp4box.exe" | Select-Object -First 1
        }
        if (-not $builtExe) { throw "Compiled MP4Box.exe not found." }

        if (Test-Path $GpacDir) { Remove-Item -Path $GpacDir -Recurse -Force }
        New-Item -ItemType Directory -Path $GpacDir -Force | Out-Null
        Copy-Item $builtExe.FullName -Destination $Mp4BoxExe -Force

        # Smoke test & verify zero OpenSSL/FFmpeg PE imports
        $imports = Get-PeImports $Mp4BoxExe
        $badImports = $imports | Where-Object { $_ -match 'ssl|crypto|avcodec|avformat|avutil|gpac' }
        if ($badImports) {
            throw "Minimal MP4Box contains unwanted imports: $($badImports -join ', ')"
        }
        & $Mp4BoxExe -version | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Smoke check MP4Box.exe -version failed (exit $LASTEXITCODE)" }
        Write-Host "    Minimal MP4Box.exe ready (size=$([math]::Round((Get-Item $Mp4BoxExe).Length / 1MB, 2)) MB, imports=$($imports -join ', '))" -ForegroundColor Green
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $Manifest.tools["gpac"] = New-ManifestEntry "gpac" $gpacSpec @("gpac/MP4Box.exe")

    # ------------------------------------------------------------------
    # 8. NVEncC 64-bit (pinned 9.44, shares FFmpeg DLLs from tools\ffmpeg)
    # ------------------------------------------------------------------
    $nvSpec = $Lock.tools.nvencc
    Write-Step "NVEncC 64-bit ($($nvSpec.version) - shares FFmpeg DLLs)"
    $NvenccDir = Join-Path $ToolsDir "nvencc"
    if ($Force -or -not (Test-Path (Join-Path $NvenccDir "NVEncC64.exe"))) {
        if (-not $SevenZip) {
            throw "7z.exe is required to extract NVEncC (.7z)."
        }
        $arch = Join-Path $TempDir "nvencc.7z"
        $ext = Join-Path $TempDir "nvencc"
        Download-Verified $nvSpec.url $arch $nvSpec.sha256 "nvencc"
        Extract-7z $SevenZip $arch $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "NVEncC64.exe" | Select-Object -First 1
        if (-not $exe) { throw "NVEncC64.exe not found in archive." }
        if (Test-Path $NvenccDir) { Remove-Item -Path $NvenccDir -Recurse -Force }
        New-Item -ItemType Directory -Path $NvenccDir -Force | Out-Null
        Copy-Item -Path (Join-Path $exe.DirectoryName "*") -Destination $NvenccDir -Recurse -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }

    if (-not $IncludeExtras) {
        $extraNvenccFiles = @(
            "HWEncVppPreview.exe",
            "nvVFXVideoFrameGeneration.dll",
            "nvngx_vsr.dll",
            "nvrtc64_112_0.dll",
            "nvrtc-builtins64_118.dll",
            "libvship.dll",
            "libplacebo-387.dll",
            "nnedi3_weights.bin",
            "libvmaf.dll",
            "libass-9.dll",
            "nvngx_truehdr.dll",
            "NVCVImage.dll",
            "NvOFFRUC.dll",
            "NVEncNVSDKNGX.dll",
            "NVEncNVOFFRUC.dll",
            "NVVideoEffects.dll"
        )
        foreach ($f in $extraNvenccFiles) {
            $p = Join-Path $NvenccDir $f
            if (Test-Path $p) { Remove-Item -Path $p -Force }
        }
    }
    # Always remove duplicate FFmpeg DLLs (kept in tools\ffmpeg) and redundant VC++ DLLs (installed via vc_redist)
    Get-ChildItem -Path $NvenccDir -File | Where-Object {
        $_.Name -match '^(avcodec|avdevice|avfilter|avformat|avutil|swresample|swscale)-\d+\.dll$' -or
        $_.Name -in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")
    } | Remove-Item -Force

    # Smoke test NVEncC64 with tools\ffmpeg on PATH
    $oldPath = $env:PATH
    try {
        $env:PATH = "$FfmpegDir;$oldPath"
        & (Join-Path $NvenccDir "NVEncC64.exe") --check-avversion | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check NVEncC64 --check-avversion with shared FFmpeg DLLs failed (exit $LASTEXITCODE)"
        }
    } finally {
        $env:PATH = $oldPath
    }
    $nvFiles = Get-ChildItem -Path $NvenccDir -File | ForEach-Object { "nvencc/$($_.Name)" }
    $Manifest.tools["nvencc"] = New-ManifestEntry "nvencc" $nvSpec $nvFiles

    # ------------------------------------------------------------------
    # 8b. QSVEncC 64-bit (Intel Arc / QuickSync, pinned 8.40, shares FFmpeg DLLs)
    # ------------------------------------------------------------------
    $qsvSpec = $Lock.tools.qsvencc
    Write-Step "QSVEncC 64-bit ($($qsvSpec.version) - Intel Arc / QuickSync, shares FFmpeg DLLs)"
    $QsvenccDir = Join-Path $ToolsDir "qsvencc"
    if ($Force -or -not (Test-Path (Join-Path $QsvenccDir "QSVEncC64.exe"))) {
        if (-not $SevenZip) {
            throw "7z.exe is required to extract QSVEncC (.7z)."
        }
        $arch = Join-Path $TempDir "qsvencc.7z"
        $ext = Join-Path $TempDir "qsvencc"
        Download-Verified $qsvSpec.url $arch $qsvSpec.sha256 "qsvencc"
        Extract-7z $SevenZip $arch $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "QSVEncC64.exe" | Select-Object -First 1
        if (-not $exe) { throw "QSVEncC64.exe not found in archive." }
        if (Test-Path $QsvenccDir) { Remove-Item -Path $QsvenccDir -Recurse -Force }
        New-Item -ItemType Directory -Path $QsvenccDir -Force | Out-Null
        Copy-Item -Path (Join-Path $exe.DirectoryName "*") -Destination $QsvenccDir -Recurse -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }

    if (-not $IncludeExtras) {
        # Keep Intel oneVPL / MediaSDK runtime DLLs intact; remove optional VPP/AI/preview extras.
        $extraQsvenccFiles = @(
            "HWEncVppPreview.exe",
            "libvship.dll",
            "libplacebo-387.dll",
            "nnedi3_weights.bin",
            "libvmaf.dll",
            "libass-9.dll"
        )
        foreach ($f in $extraQsvenccFiles) {
            $p = Join-Path $QsvenccDir $f
            if (Test-Path $p) { Remove-Item -Path $p -Force }
        }
        # OpenVINO & TBB DLLs (~194 MB) are optional AI VPP filter runtimes not used by NexusMuxer.
        Get-ChildItem -Path $QsvenccDir -File | Where-Object {
            $_.Name -like "openvino*.dll" -or $_.Name -ieq "tbb12.dll"
        } | Remove-Item -Force
    }
    # Always remove duplicate FFmpeg DLLs (kept in tools\ffmpeg) and redundant VC++ DLLs (installed via vc_redist)
    Get-ChildItem -Path $QsvenccDir -File | Where-Object {
        $_.Name -match '^(avcodec|avdevice|avfilter|avformat|avutil|swresample|swscale)-\d+\.dll$' -or
        $_.Name -in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")
    } | Remove-Item -Force

    # Smoke test QSVEncC64 with tools\ffmpeg on PATH
    $oldPath = $env:PATH
    try {
        $env:PATH = "$FfmpegDir;$oldPath"
        & (Join-Path $QsvenccDir "QSVEncC64.exe") --check-avversion | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check QSVEncC64 --check-avversion with shared FFmpeg DLLs failed (exit $LASTEXITCODE)"
        }
    } finally {
        $env:PATH = $oldPath
    }
    $qsvFiles = Get-ChildItem -Path $QsvenccDir -File | ForEach-Object { "qsvencc/$($_.Name)" }
    $Manifest.tools["qsvencc"] = New-ManifestEntry "qsvencc" $qsvSpec $qsvFiles

    # ------------------------------------------------------------------
    # 8c. VCEEncC 64-bit (AMD Radeon / VCN / AMF, pinned 9.25, shares FFmpeg DLLs)
    # ------------------------------------------------------------------
    $vceSpec = $Lock.tools.vceencc
    Write-Step "VCEEncC 64-bit ($($vceSpec.version) - AMD Radeon / VCN, shares FFmpeg DLLs)"
    $VceenccDir = Join-Path $ToolsDir "vceencc"
    if ($Force -or -not (Test-Path (Join-Path $VceenccDir "VCEEncC64.exe"))) {
        if (-not $SevenZip) {
            throw "7z.exe is required to extract VCEEncC (.7z)."
        }
        $arch = Join-Path $TempDir "vceencc.7z"
        $ext = Join-Path $TempDir "vceencc"
        Download-Verified $vceSpec.url $arch $vceSpec.sha256 "vceencc"
        Extract-7z $SevenZip $arch $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "VCEEncC64.exe" | Select-Object -First 1
        if (-not $exe) { throw "VCEEncC64.exe not found in archive." }
        if (Test-Path $VceenccDir) { Remove-Item -Path $VceenccDir -Recurse -Force }
        New-Item -ItemType Directory -Path $VceenccDir -Force | Out-Null
        Copy-Item -Path (Join-Path $exe.DirectoryName "*") -Destination $VceenccDir -Recurse -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }

    if (-not $IncludeExtras) {
        # Keep AMD AMF runtime DLLs intact; remove optional VPP/AI/preview extras.
        $extraVceenccFiles = @(
            "HWEncVppPreview.exe",
            "libvship.dll",
            "libplacebo-387.dll",
            "nnedi3_weights.bin",
            "libvmaf.dll",
            "libass-9.dll"
        )
        foreach ($f in $extraVceenccFiles) {
            $p = Join-Path $VceenccDir $f
            if (Test-Path $p) { Remove-Item -Path $p -Force }
        }
        # ONNX Runtime DLLs (~16 MB) are optional AI VPP filter runtimes not used by NexusMuxer.
        Get-ChildItem -Path $VceenccDir -File | Where-Object {
            $_.Name -like "onnxruntime*.dll"
        } | Remove-Item -Force
    }
    # Always remove duplicate FFmpeg DLLs (kept in tools\ffmpeg) and redundant VC++ DLLs (installed via vc_redist)
    Get-ChildItem -Path $VceenccDir -File | Where-Object {
        $_.Name -match '^(avcodec|avdevice|avfilter|avformat|avutil|swresample|swscale)-\d+\.dll$' -or
        $_.Name -in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")
    } | Remove-Item -Force

    # Smoke test VCEEncC64 with tools\ffmpeg on PATH
    $oldPath = $env:PATH
    try {
        $env:PATH = "$FfmpegDir;$oldPath"
        & (Join-Path $VceenccDir "VCEEncC64.exe") --check-avversion | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check VCEEncC64 --check-avversion with shared FFmpeg DLLs failed (exit $LASTEXITCODE)"
        }
    } finally {
        $env:PATH = $oldPath
    }
    $vceFiles = Get-ChildItem -Path $VceenccDir -File | ForEach-Object { "vceencc/$($_.Name)" }
    $Manifest.tools["vceencc"] = New-ManifestEntry "vceencc" $vceSpec $vceFiles

    # ------------------------------------------------------------------
    # 9. SubtitleEdit CLI / SeConv 64-bit (pinned)
    # ------------------------------------------------------------------
    $seSpec = $Lock.tools.subtitleedit_seconv
    Write-Step "SubtitleEdit CLI / SeConv 64-bit ($($seSpec.version))"
    $SeDir = Join-Path $ToolsDir "subtitleedit"
    if ($Force -or -not (Test-Path (Join-Path $SeDir "seconv.exe"))) {
        $zip = Join-Path $TempDir "seconv.zip"
        $ext = Join-Path $TempDir "seconv"
        Download-Verified $seSpec.url $zip $seSpec.sha256 "subtitleedit_seconv"
        Extract-Zip $zip $ext
        $exe = Get-ChildItem -Path $ext -Recurse -Filter "seconv.exe" | Select-Object -First 1
        if (-not $exe) { throw "seconv.exe not found in archive." }
        if (Test-Path $SeDir) { Remove-Item -Path $SeDir -Recurse -Force }
        New-Item -ItemType Directory -Path $SeDir -Force | Out-Null
        Copy-Item -Path (Join-Path $exe.DirectoryName "*") -Destination $SeDir -Recurse -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }
    $seFiles = Get-ChildItem -Path $SeDir -File | ForEach-Object { "subtitleedit/$($_.Name)" }
    $Manifest.tools["subtitleedit_seconv"] = New-ManifestEntry "subtitleedit_seconv" $seSpec $seFiles

    # ------------------------------------------------------------------
    # 9b. Portable VapourSynth R82 + Python 3.12 Embeddable + felbaker + ffms2
    # ------------------------------------------------------------------
    $pySpec = $Lock.tools.python_embed
    $vsSpec = $Lock.tools.vapoursynth
    $felSpec = $Lock.tools.felbaker
    $ffmsSpec = $Lock.tools.ffms2
    $VsDir = Join-Path $ToolsDir "vs"
    $VsSiteDir = Join-Path $VsDir "Lib\site-packages"
    $VsPkgDir = Join-Path $VsSiteDir "vapoursynth"
    $VsPluginsDir = Join-Path $VsDir "plugins"
    $VsPipeExe = Join-Path $VsPkgDir "vspipe.exe"
    $PyExe = Join-Path $VsDir "python.exe"
    $FelDll = Join-Path $VsPluginsDir "felbaker.dll"
    $FfmsDll = Join-Path $VsPluginsDir "ffms2.dll"

    Write-Step "Python Embeddable ($($pySpec.version)) + VapourSynth Portable ($($vsSpec.version))"
    $needVsBase = $Force -or -not (Test-Path $PyExe) -or -not (Test-Path $VsPipeExe)
    if ($needVsBase) {
        if (Test-Path $VsDir) { Remove-Item -Path $VsDir -Recurse -Force }
        New-Item -ItemType Directory -Path $VsDir -Force | Out-Null
        New-Item -ItemType Directory -Path $VsSiteDir -Force | Out-Null
        New-Item -ItemType Directory -Path $VsPluginsDir -Force | Out-Null

        # Python 3.12.10 Embeddable
        $pyZip = Join-Path $TempDir "python_embed.zip"
        Download-Verified $pySpec.url $pyZip $pySpec.sha256 "python_embed"
        Extract-Zip $pyZip $VsDir

        # Enable Lib\site-packages and import site in python312._pth
        $pthFile = Get-ChildItem -Path $VsDir -Filter "python*._pth" | Select-Object -First 1
        if (-not $pthFile) { throw "python*._pth not found in Python embeddable archive." }
        $pthLines = Get-Content -Path $pthFile.FullName | ForEach-Object {
            if ($_ -match '^#\s*import site') { "import site" } else { $_ }
        }
        if ($pthLines -notcontains "Lib\site-packages") {
            $pthLines += "Lib\site-packages"
        }
        if ($pthLines -notcontains "import site") {
            $pthLines += "import site"
        }
        Set-Content -Path $pthFile.FullName -Value $pthLines -Encoding ASCII

        # VapourSynth64 Portable R82 wheel extraction
        $vsZip = Join-Path $TempDir "vapoursynth.zip"
        $vsExt = Join-Path $TempDir "vapoursynth"
        Download-Verified $vsSpec.url $vsZip $vsSpec.sha256 "vapoursynth"
        Extract-Zip $vsZip $vsExt

        $whl = Get-ChildItem -Path $vsExt -Recurse -Filter "vapoursynth-*.whl" | Select-Object -First 1
        if ($whl) {
            $whlZip = Join-Path $TempDir "vapoursynth_wheel.zip"
            Copy-Item -Path $whl.FullName -Destination $whlZip -Force
            Extract-Zip $whlZip $VsSiteDir
        } else {
            Copy-Item -Path (Join-Path $vsExt "*") -Destination $VsDir -Recurse -Force
        }
        if (-not (Test-Path $VsPipeExe)) {
            $foundVp = Get-ChildItem -Path $VsDir -Recurse -Filter "vspipe.exe" | Select-Object -First 1
            if (-not $foundVp) { throw "vspipe.exe not found after extracting VapourSynth portable." }
        }
    } else {
        Write-Host "    Python + VapourSynth already present." -ForegroundColor Green
    }

    Write-Step "felbaker ($($felSpec.version))"
    New-Item -ItemType Directory -Path $VsPluginsDir -Force | Out-Null
    if ($Force -or -not (Test-Path $FelDll)) {
        $felZip = Join-Path $TempDir "felbaker.zip"
        $felExt = Join-Path $TempDir "felbaker"
        Download-Verified $felSpec.url $felZip $felSpec.sha256 "felbaker"
        Extract-Zip $felZip $felExt
        $dll = Get-ChildItem -Path $felExt -Recurse -Filter "felbaker.dll" | Select-Object -First 1
        if (-not $dll) { throw "felbaker.dll not found in felbaker archive." }
        Copy-Item -Path $dll.FullName -Destination $FelDll -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }

    Write-Step "ffms2 ($($ffmsSpec.version))"
    if ($Force -or -not (Test-Path $FfmsDll)) {
        if (-not $SevenZip) {
            throw "7z.exe is required to extract ffms2 (.7z)."
        }
        $ffmsArch = Join-Path $TempDir "ffms2.7z"
        $ffmsExt = Join-Path $TempDir "ffms2"
        Download-Verified $ffmsSpec.url $ffmsArch $ffmsSpec.sha256 "ffms2"
        Extract-7z $SevenZip $ffmsArch $ffmsExt
        $dll = Get-ChildItem -Path $ffmsExt -Recurse -Filter "ffms2.dll" | Where-Object {
            $_.FullName -match 'x64'
        } | Select-Object -First 1
        if (-not $dll) {
            $dll = Get-ChildItem -Path $ffmsExt -Recurse -Filter "ffms2.dll" | Select-Object -First 1
        }
        if (-not $dll) { throw "ffms2.dll not found in ffms2 archive." }
        Copy-Item -Path $dll.FullName -Destination $FfmsDll -Force
    } else {
        Write-Host "    Already present." -ForegroundColor Green
    }

    # Smoke tests for VapourSynth + plugins with isolated Python env
    $oldPath = $env:PATH
    $oldPyPath = $env:PYTHONPATH
    $oldPyHome = $env:PYTHONHOME
    $oldNoUser = $env:PYTHONNOUSERSITE
    $oldNoByte = $env:PYTHONDONTWRITEBYTECODE
    try {
        $env:PATH = "$VsDir;$VsPkgDir;$oldPath"
        $env:PYTHONPATH = $null
        $env:PYTHONHOME = $null
        $env:PYTHONNOUSERSITE = "1"
        $env:PYTHONDONTWRITEBYTECODE = "1"
        & $VsPipeExe --version | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check vspipe.exe --version failed (exit $LASTEXITCODE)"
        }
        $pyCheck = "import vapoursynth as vs; c=vs.core; c.std.LoadPlugin(r'$($FfmsDll.Replace("'", "\\'"))'); c.std.LoadPlugin(r'$($FelDll.Replace("'", "\\'"))'); assert hasattr(c, 'fel')"
        & $PyExe -c $pyCheck | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check loading ffms2.dll + felbaker.dll in VapourSynth failed (exit $LASTEXITCODE)"
        }
    } finally {
        $env:PATH = $oldPath
        $env:PYTHONPATH = $oldPyPath
        $env:PYTHONHOME = $oldPyHome
        $env:PYTHONNOUSERSITE = $oldNoUser
        $env:PYTHONDONTWRITEBYTECODE = $oldNoByte
    }

    # Ensure zero stale __pycache__ folders leak into VapourSynth manifest
    Get-ChildItem -Path $VsDir -Recurse -Directory -Filter "__pycache__" -ErrorAction SilentlyContinue |
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue

    # Non-overlapping manifest entries across python_embed, vapoursynth, felbaker, and ffms2
    $pyRelFiles = Get-ChildItem -Path $VsDir -File | ForEach-Object { "vs/$($_.Name)" }
    $vsRelFiles = Get-ChildItem -Path $VsSiteDir -Recurse -File | ForEach-Object {
        $rel = $_.FullName.Substring($ToolsDir.Length).TrimStart('\', '/').Replace('\', '/')
        $rel
    }
    $Manifest.tools["python_embed"] = New-ManifestEntry "python_embed" $pySpec $pyRelFiles
    $Manifest.tools["vapoursynth"] = New-ManifestEntry "vapoursynth" $vsSpec $vsRelFiles
    $Manifest.tools["felbaker"] = New-ManifestEntry "felbaker" $felSpec @("vs/plugins/felbaker.dll")
    $Manifest.tools["ffms2"] = New-ManifestEntry "ffms2" $ffmsSpec @("vs/plugins/ffms2.dll")

    # ------------------------------------------------------------------
    # 9c. Tesseract 5 (slim PE-import closure) + tessdata_fast
    # ------------------------------------------------------------------
    $tessSpec = $Lock.tools.tesseract
    Write-Step "Tesseract OCR 5 ($($tessSpec.version))"
    $TessDir = Join-Path $ToolsDir "tesseract"
    $TessExe = Join-Path $TessDir "tesseract.exe"
    $TessMarker = Join-Path $TessDir ".nexmux_tesseract_ver"
    $needTess = $Force -or -not (Test-Path $TessExe) -or -not (Test-Path $TessMarker)
    if (-not $needTess) {
        if ((Get-Content -Path $TessMarker -Raw).Trim() -ne $tessSpec.version) {
            $needTess = $true
        }
    }
    if ($needTess) {
        if (-not $SevenZip) {
            throw "7z.exe is required to extract Tesseract installer payload."
        }
        $tessArch = Join-Path $TempDir "tesseract-setup.exe"
        $tessExt = Join-Path $TempDir "tesseract_ext"
        Download-Verified $tessSpec.url $tessArch $tessSpec.sha256 "tesseract"
        Extract-7z $SevenZip $tessArch $tessExt
        if (Test-Path $TessDir) { Remove-Item -Path $TessDir -Recurse -Force }
        New-Item -ItemType Directory -Path $TessDir -Force | Out-Null

        # Compute exact transitive DLL closure imported by tesseract.exe (skips unused ICU/Cairo/Pango/text2image DLLs).
        $excludedRuntime = @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")
        $availableTess = @{}
        Get-ChildItem -Path $tessExt -File | Where-Object {
            $_.Name -ieq "tesseract.exe" -or $_.Extension -ieq ".dll"
        } | Where-Object {
            $excludedRuntime -notcontains $_.Name.ToLowerInvariant()
        } | ForEach-Object {
            $availableTess[$_.Name.ToLowerInvariant()] = $_
        }
        if (-not $availableTess.ContainsKey("tesseract.exe")) {
            throw "tesseract.exe missing in extracted Tesseract archive."
        }
        $visitedTess = New-Object 'System.Collections.Generic.HashSet[string]'
        $queueTess = New-Object 'System.Collections.Generic.Queue[string]'
        $queueTess.Enqueue("tesseract.exe")
        while ($queueTess.Count -gt 0) {
            $curName = $queueTess.Dequeue()
            if (-not $visitedTess.Add($curName)) { continue }
            $curFile = $availableTess[$curName]
            foreach ($dep in (Get-PeImports $curFile.FullName)) {
                $depLower = $dep.ToLowerInvariant()
                if ($availableTess.ContainsKey($depLower) -and -not $visitedTess.Contains($depLower)) {
                    $queueTess.Enqueue($depLower)
                }
            }
        }
        foreach ($keepName in ($visitedTess | Sort-Object)) {
            $srcFile = $availableTess[$keepName]
            Copy-Item -Path $srcFile.FullName -Destination (Join-Path $TessDir $srcFile.Name) -Force
        }
        Set-Content -Path $TessMarker -Value $tessSpec.version -Encoding ASCII
        Write-Host "    Extracted slim Tesseract payload ($($visitedTess.Count) files)." -ForegroundColor DarkGreen
    } else {
        Write-Host "    Already present in tools\tesseract ($($tessSpec.version))." -ForegroundColor Green
    }
    # Remove stale tessdata_best directory if left over from an older toolchain run.
    $staleTessBest = Join-Path $TessDir "tessdata_best"
    if (Test-Path $staleTessBest) {
        Remove-Item -Path $staleTessBest -Recurse -Force
    }
    if (-not (Test-Path $TessExe)) {
        throw "tesseract.exe missing after extraction."
    }
    $oldTessPath = $env:PATH
    try {
        $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
        & $TessExe --version | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check tesseract.exe --version failed with isolated PATH (exit $LASTEXITCODE)"
        }
    } finally {
        $env:PATH = $oldTessPath
    }
    $tessFiles = Get-ChildItem -Path $TessDir -File | ForEach-Object { "tesseract/$($_.Name)" }
    $Manifest.tools["tesseract"] = New-ManifestEntry "tesseract" $tessSpec $tessFiles

    foreach ($tdKey in @("tessdata_fast")) {
        $tdSpec = $Lock.tools.$tdKey
        Write-Step "Tesseract traineddata: $tdKey ($($tdSpec.version))"
        $tdDir = Join-Path $ToolsDir ($tdSpec.subdir -replace '/', '\')
        New-Item -ItemType Directory -Path $tdDir -Force | Out-Null
        $tdRel = @()
        foreach ($item in $tdSpec.items) {
            $dest = Join-Path $tdDir $item.filename
            $need = $Force -or -not (Test-Path $dest)
            if (-not $need) {
                if ((Get-Sha256Lower $dest) -ne $item.sha256.ToLowerInvariant()) {
                    $need = $true
                }
            }
            if ($need) {
                Download-Verified $item.url $dest $item.sha256 "$tdKey/$($item.filename)"
            }
            $tdRel += "$($tdSpec.subdir)/$($item.filename)"
        }
        $Manifest.tools[$tdKey] = New-ManifestEntry $tdKey $tdSpec $tdRel
    }

    # ------------------------------------------------------------------
    # 9d. SubtitleEdit OCR Dictionaries (OCRFixReplaceList + WordSplitList + Hunspell)
    # ------------------------------------------------------------------
    $dictSpec = $Lock.tools.subtitleedit_dictionaries
    Write-Step "SubtitleEdit OCR Dictionaries ($($dictSpec.version))"
    $DictDir = Join-Path $SeDir "Dictionaries"
    if ($Force -or -not (Test-Path (Join-Path $DictDir "ita_OCRFixReplaceList.xml"))) {
        $seSrcTgz = Join-Path $TempDir "se_src.tar.gz"
        $seSrcExt = Join-Path $TempDir "se_src"
        Download-Verified $dictSpec.url $seSrcTgz $dictSpec.sha256 "subtitleedit_dictionaries"
        New-Item -ItemType Directory -Path $seSrcExt -Force | Out-Null
        & tar.exe -xzf $seSrcTgz -C $seSrcExt "*/Dictionaries/*"
        if ($LASTEXITCODE -ne 0) {
            # Fallback: extract full archive if glob fails in bsdtar
            & tar.exe -xzf $seSrcTgz -C $seSrcExt
            if ($LASTEXITCODE -ne 0) { throw "tar.gz extraction failed for SubtitleEdit dictionaries" }
        }
        $foundDictDir = Get-ChildItem -Path $seSrcExt -Recurse -Directory -Filter "Dictionaries" | Select-Object -First 1
        if (-not $foundDictDir) {
            throw "Dictionaries directory not found in SubtitleEdit archive."
        }
        if (Test-Path $DictDir) { Remove-Item -Path $DictDir -Recurse -Force }
        New-Item -ItemType Directory -Path $DictDir -Force | Out-Null
        Get-ChildItem -Path $foundDictDir.FullName -File | ForEach-Object {
            Copy-Item $_.FullName -Destination (Join-Path $DictDir $_.Name) -Force
        }
    } else {
        Write-Host "    Already present in tools\subtitleedit\Dictionaries." -ForegroundColor Green
    }
    $dictRel = Get-ChildItem -Path $DictDir -File | ForEach-Object { "subtitleedit/Dictionaries/$($_.Name)" }
    $Manifest.tools["subtitleedit_dictionaries"] = New-ManifestEntry "subtitleedit_dictionaries" $dictSpec $dictRel

    # ------------------------------------------------------------------
    # 9e. PaddleOCR PP-OCRv5 Mobile ONNX runtime (tools\ocr\pylibs) & models (tools\ocr\models)
    # ------------------------------------------------------------------
    $OcrDir = Join-Path $ToolsDir "ocr"
    $OcrPyLibsDir = Join-Path $OcrDir "pylibs"
    $OcrModelsDir = Join-Path $OcrDir "models"
    New-Item -ItemType Directory -Path $OcrDir -Force | Out-Null
    New-Item -ItemType Directory -Path $OcrPyLibsDir -Force | Out-Null
    New-Item -ItemType Directory -Path $OcrModelsDir -Force | Out-Null

    $pylibsSpec = $Lock.tools.paddleocr_pylibs
    Write-Step "PaddleOCR Python ONNX Runtime DirectML libraries ($($pylibsSpec.version))"
    $markerFile = Join-Path $OcrPyLibsDir ".nexmux_pylibs_ok"
    $expectedPylibsMarker = "$($pylibsSpec.version)-slim1"
    $needPylibs = $Force -or -not (Test-Path $markerFile)
    if (-not $needPylibs) {
        if ((Get-Content -Path $markerFile -Raw).Trim() -ne $expectedPylibsMarker) {
            $needPylibs = $true
        }
    }
    if ($needPylibs) {
        if (Test-Path $OcrPyLibsDir) { Remove-Item -Path $OcrPyLibsDir -Recurse -Force }
        New-Item -ItemType Directory -Path $OcrPyLibsDir -Force | Out-Null
        foreach ($item in $pylibsSpec.items) {
            $whlPath = Join-Path $TempDir ($item.filename + ".zip")
            Download-Verified $item.url $whlPath $item.sha256 "paddleocr_pylibs/$($item.filename)"
            Expand-Archive -Path $whlPath -DestinationPath $OcrPyLibsDir -Force
        }

        # Deterministic pruning of unused Pillow codecs, ONNX tooling, NumPy tests/dev headers, and bytecode.
        $pilDir = Join-Path $OcrPyLibsDir "PIL"
        if (Test-Path $pilDir) {
            Get-ChildItem -Path $pilDir -File | Where-Object {
                $_.Name -match '^(_avif|_imagingft|_webp|_imagingcms).+\.pyd$'
            } | Remove-Item -Force -ErrorAction SilentlyContinue
        }
        $pruneDirs = @(
            "onnxruntime\transformers",
            "onnxruntime\quantization",
            "onnxruntime\tools",
            "onnxruntime\datasets",
            "numpy\f2py",
            "numpy\testing",
            "numpy\doc",
            "numpy\_core\include",
            "numpy\_core\lib",
            "numpy\typing"
        )
        foreach ($relDir in $pruneDirs) {
            $targetDir = Join-Path $OcrPyLibsDir $relDir
            if (Test-Path $targetDir) {
                Remove-Item -Path $targetDir -Recurse -Force -ErrorAction SilentlyContinue
            }
        }
        $npDir = Join-Path $OcrPyLibsDir "numpy"
        if (Test-Path $npDir) {
            Get-ChildItem -Path $npDir -Recurse -Directory -Filter "tests" -ErrorAction SilentlyContinue |
                Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
        }
        Get-ChildItem -Path $OcrPyLibsDir -Recurse -File -ErrorAction SilentlyContinue | Where-Object {
            $_.Extension -in @(".pyi", ".h", ".lib", ".a", ".c")
        } | Remove-Item -Force -ErrorAction SilentlyContinue
        Get-ChildItem -Path $OcrPyLibsDir -Recurse -Directory -Filter "__pycache__" -ErrorAction SilentlyContinue |
            Remove-Item -Recurse -Force -ErrorAction SilentlyContinue

        Set-Content -Path $markerFile -Value $expectedPylibsMarker -Encoding ASCII
    } else {
        Write-Host "    Already present in tools\ocr\pylibs ($expectedPylibsMarker)." -ForegroundColor Green
    }
    $pylibsRel = Get-ChildItem -Path $OcrPyLibsDir -Recurse -File | ForEach-Object {
        $_.FullName.Substring($ToolsDir.Length).TrimStart('\', '/').Replace('\', '/')
    }
    $Manifest.tools["paddleocr_pylibs"] = New-ManifestEntry "paddleocr_pylibs" $pylibsSpec $pylibsRel

    $modelsSpec = $Lock.tools.paddleocr_models
    Write-Step "PaddleOCR PP-OCRv5 Mobile ONNX models ($($modelsSpec.version))"
    $expectedModelNames = @($modelsSpec.items | ForEach-Object { $_.filename.ToLowerInvariant() })
    Get-ChildItem -Path $OcrModelsDir -Filter "*.onnx" -File -ErrorAction SilentlyContinue | Where-Object {
        $expectedModelNames -notcontains $_.Name.ToLowerInvariant()
    } | ForEach-Object {
        Write-Host "    Removing obsolete ONNX model: $($_.Name)" -ForegroundColor DarkGray
        Remove-Item -Path $_.FullName -Force
    }
    $modelRel = @()
    foreach ($item in $modelsSpec.items) {
        $dest = Join-Path $OcrModelsDir $item.filename
        $need = $Force -or -not (Test-Path $dest)
        if (-not $need) {
            if ((Get-Sha256Lower $dest) -ne $item.sha256.ToLowerInvariant()) {
                $need = $true
            }
        }
        if ($need) {
            Download-Verified $item.url $dest $item.sha256 "paddleocr_models/$($item.filename)"
        }
        $modelRel += "ocr/models/$($item.filename)"
    }
    $Manifest.tools["paddleocr_models"] = New-ManifestEntry "paddleocr_models" $modelsSpec $modelRel

    # Sync unified OCR runner script from scripts\ocr\nexmux_ocr.py
    $ocrScriptSrc = Join-Path $ScriptDir "ocr\nexmux_ocr.py"
    if (Test-Path $ocrScriptSrc) {
        Copy-Item -Path $ocrScriptSrc -Destination (Join-Path $OcrDir "nexmux_ocr.py") -Force
    }

    # Smoke test PaddleOCR ONNX imports + numpy/PIL ops + model load + dictionary metadata check
    $oldPath = $env:PATH
    $oldPyPath = $env:PYTHONPATH
    $oldPyHome = $env:PYTHONHOME
    $oldNoUser = $env:PYTHONNOUSERSITE
    $oldNoByte = $env:PYTHONDONTWRITEBYTECODE
    try {
        $env:PATH = "$VsDir;$oldPath"
        $env:PYTHONPATH = $OcrPyLibsDir
        $env:PYTHONHOME = $null
        $env:PYTHONNOUSERSITE = "1"
        $env:PYTHONDONTWRITEBYTECODE = "1"
        $ocrModelsPyPath = $OcrModelsDir.Replace("'", "\\'")
        $ocrPyLibsPyPath = $OcrPyLibsDir.Replace("'", "\\'")
        $ocrCheck = @"
import sys, io, os
sys.path.insert(0, r'$ocrPyLibsPyPath')
import onnxruntime as ort, numpy as np
from PIL import Image
arr = np.zeros((32, 64, 3), dtype=np.uint8)
arr[8:24, 10:54] = 255
img = Image.fromarray(arr).resize((128, 64), Image.Resampling.BICUBIC)
buf = io.BytesIO()
img.save(buf, format='PNG')
assert buf.tell() > 0
models_dir = r'$ocrModelsPyPath'
ort.InferenceSession(os.path.join(models_dir, 'ch_PP-OCRv5_det_mobile.onnx'), providers=['CPUExecutionProvider'])
lens = {}
for mn in ('latin_PP-OCRv5_rec_mobile.onnx', 'eslav_PP-OCRv5_rec_mobile.onnx', 'ch_PP-OCRv5_rec_mobile.onnx'):
    rec = ort.InferenceSession(os.path.join(models_dir, mn), providers=['CPUExecutionProvider'])
    chars = (rec.get_modelmeta().custom_metadata_map or {}).get('character', '').splitlines()
    assert len(chars) > 100, f'Empty charset metadata for {mn}'
    lens[mn.split('_')[0]] = len(chars)
print('OCR_SMOKE_OK providers=', ort.get_available_providers(), 'charsets=', lens)
"@
        $smokeOut = & $PyExe -c $ocrCheck
        if ($LASTEXITCODE -ne 0) {
            throw "Smoke check for PaddleOCR ONNX runtime/models failed (exit $LASTEXITCODE)"
        }
        Write-Host "    $smokeOut" -ForegroundColor DarkGreen
    } finally {
        $env:PATH = $oldPath
        $env:PYTHONPATH = $oldPyPath
        $env:PYTHONHOME = $oldPyHome
        $env:PYTHONNOUSERSITE = $oldNoUser
        $env:PYTHONDONTWRITEBYTECODE = $oldNoByte
    }

    # ------------------------------------------------------------------
    # 10. Microsoft Visual C++ 2015-2022 Redistributable (x64)
    # ------------------------------------------------------------------
    $vcSpec = $Lock.redist.vc_redist_x64
    Write-Step "Microsoft Visual C++ Redistributable x64 ($($vcSpec.version))"
    $VcExe = Join-Path $RedistDir "vc_redist.x64.exe"
    $needVc = $Force -or -not (Test-Path $VcExe)
    if (-not $needVc) {
        if ((Get-Sha256Lower $VcExe) -ne $vcSpec.sha256.ToLowerInvariant()) {
            $needVc = $true
        }
    }
    if ($needVc) {
        Download-Verified $vcSpec.url $VcExe $vcSpec.sha256 "vc_redist.x64.exe"
    } else {
        Write-Host "    Already present in packaging\redist\vc_redist.x64.exe (SHA-256 OK)." -ForegroundColor Green
    }
    $sig = Get-AuthenticodeSignature -FilePath $VcExe
    if ($sig.Status -ne "Valid" -or $sig.SignerCertificate.Subject -notmatch "Microsoft Corporation") {
        throw "Invalid Microsoft digital signature for vc_redist.x64.exe: Status=$($sig.Status)"
    }

    # Save complete manifest with SHA-256 hashes of all installed files
    $manifestPath = Join-Path $ToolsDir "tools-manifest.json"
    $Manifest | ConvertTo-Json -Depth 6 | Set-Content -Path $manifestPath -Encoding UTF8

    Invoke-VerifyOnly
    Write-Host "`nDone! Tools directory ready at: $ToolsDir" -ForegroundColor Green
    Write-Host "Now run: cargo run --bin nexmux -- doctor --no-system-path" -ForegroundColor Yellow
}
finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
