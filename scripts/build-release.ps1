<#
.SYNOPSIS
    Builds NexusMuxer (NexMux) back-end + Tauri v2 GUI in Release mode,
    verifies the toolchain via SHA-256 (tools-lock.json), strips local user paths
    from binaries, prepares staging with GPL/LGPL licenses and vc_redist.x64.exe,
    and generates the Portable .zip package, Inno Setup 6 installer, and dist\SHA256SUMS.txt.
#>
[CmdletBinding()]
param(
    [switch]$FetchTools,
    [switch]$SkipTests,
    [switch]$SkipGui,
    [switch]$SkipPortableZip,
    [switch]$SkipInstaller,
    [switch]$SkipSign,
    [switch]$PackageOnly,
    [switch]$KeepStaging,
    [switch]$KeepOldReleases,
    [switch]$KeepTargets,
    [string]$SignCertPfx = "",
    [string]$SignCertPassword = "",
    [string]$SignCertThumbprint = "",
    [string]$TimestampUrl = "http://timestamp.digicert.com"
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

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

$GuiExeName = "NexusMuxer-v$AppVersion.exe"
$ToolsSrcDir = Join-Path $RootDir "tools"
$RedistSrcExe = Join-Path $RootDir "packaging\redist\vc_redist.x64.exe"
$LicensesSrcDir = Join-Path $RootDir "packaging\licenses"
$DistDir = Join-Path $RootDir "dist"
$StagingDir = Join-Path $DistDir "staging"
$GuiDir = Join-Path $RootDir "gui"
$IssPath = Join-Path $RootDir "packaging\NexusMuxer.iss"
$FetchScript = Join-Path $RootDir "scripts\fetch-tools.ps1"

function Write-Step([string]$Msg) {
    Write-Host "`n==> $Msg" -ForegroundColor Cyan
}

function Ensure-MsvcEnv {
    if (Get-Command "link.exe" -ErrorAction SilentlyContinue) {
        return
    }
    $vcvarsCandidates = @(
        "${env:ProgramFiles(x86)}\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat",
        "$env:ProgramFiles\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat",
        "$env:ProgramFiles\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvars64.bat",
        "$env:ProgramFiles\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvars64.bat"
    )
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $instPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if ($instPath) {
            $vcvarsCandidates = @((Join-Path $instPath "VC\Auxiliary\Build\vcvars64.bat")) + $vcvarsCandidates
        }
    }
    foreach ($bat in $vcvarsCandidates) {
        if (Test-Path $bat) {
            Write-Step "Loading MSVC environment from $bat"
            $envLines = cmd /c "`"$bat`" >nul && set"
            foreach ($line in $envLines) {
                if ($line -match '^([^=]+)=(.*)$') {
                    [System.Environment]::SetEnvironmentVariable($Matches[1], $Matches[2], "Process")
                }
            }
            return
        }
    }
    throw "MSVC toolchain (vcvars64.bat / link.exe) not found."
}

function Ensure-NodePath {
    if (-not (Get-Command "node.exe" -ErrorAction SilentlyContinue)) {
        $nodeDir = "$env:ProgramFiles\nodejs"
        if (Test-Path (Join-Path $nodeDir "node.exe")) {
            $env:PATH = "$nodeDir;$env:PATH"
        }
    }
    if (-not (Get-Command "npm.cmd" -ErrorAction SilentlyContinue)) {
        throw "Node.js / npm.cmd not found in PATH."
    }
}

function Find-Iscc {
    $cmd = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $candidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )
    foreach ($c in $candidates) {
        if (Test-Path $c) { return $c }
    }
    return $null
}

function Find-SignTool {
    $cmd = Get-Command "signtool.exe" -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $kitsRoot = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    if (Test-Path $kitsRoot) {
        $st = Get-ChildItem -Path $kitsRoot -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match '\\x64\\' } |
            Sort-Object FullName -Descending |
            Select-Object -First 1
        if ($st) { return $st.FullName }
    }
    return $null
}

function Resolve-PfxLeafThumbprint([string]$PfxPath, [string]$Password) {
    $col = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2Collection
    $col.Import($PfxPath, $Password, [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::DefaultKeySet)

    $withKey = @($col | Where-Object { $_.HasPrivateKey })
    if ($withKey.Count -eq 0) {
        return $null
    }

    $leaf = $withKey | Where-Object {
        $isCa = $false
        foreach ($ext in $_.Extensions) {
            if ($ext -is [System.Security.Cryptography.X509Certificates.X509BasicConstraintsExtension] -and $ext.CertificateAuthority) {
                $isCa = $true
            }
        }
        $hasCodeSignEku = @($_.EnhancedKeyUsageList | Where-Object { $_.ObjectId -eq "1.3.6.1.5.5.7.3.3" }).Count -gt 0
        (-not $isCa) -and $hasCodeSignEku
    } | Select-Object -First 1

    if (-not $leaf) {
        $leaf = $withKey | Where-Object {
            @($_.EnhancedKeyUsageList | Where-Object { $_.ObjectId -eq "1.3.6.1.5.5.7.3.3" }).Count -gt 0
        } | Select-Object -First 1
    }
    if (-not $leaf) {
        $leaf = $withKey | Select-Object -First 1
    }
    return $leaf.Thumbprint
}

function Resolve-SigningConfig {
    if ($SkipSign) { return }
    if ([string]::IsNullOrWhiteSpace($SignCertPfx) -and [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
        $defaultPfx = Join-Path $RootDir "certs\NexusMuxer-CodeSign.pfx"
        $defaultPwdFile = Join-Path $RootDir "certs\cert-password.txt"
        if (Test-Path $defaultPfx) {
            $script:SignCertPfx = $defaultPfx
            if ([string]::IsNullOrWhiteSpace($SignCertPassword) -and (Test-Path $defaultPwdFile)) {
                $script:SignCertPassword = (Get-Content -Path $defaultPwdFile -Raw).Trim()
            }
            Write-Host "    Auto-detected local signing certificate: $defaultPfx" -ForegroundColor DarkGray
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($SignCertPfx) -and [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
        $resolvedThumb = Resolve-PfxLeafThumbprint -PfxPath $SignCertPfx -Password $SignCertPassword
        if (-not [string]::IsNullOrWhiteSpace($resolvedThumb)) {
            $script:SignCertThumbprint = $resolvedThumb
            Write-Host "    Selected leaf code-signing cert thumbprint: $resolvedThumb" -ForegroundColor DarkGray
        }
    }
}

function Sign-BinaryIfConfigured([string]$FilePath) {
    if ($SkipSign) { return }
    if (-not (Test-Path $FilePath)) { return }
    if ([string]::IsNullOrWhiteSpace($SignCertPfx) -and [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
        return
    }
    $signtool = Find-SignTool
    if (-not $signtool) {
        throw "Signing certificate specified, but signtool.exe was not found (install Windows 10/11 SDK)."
    }

    $baseArgs = @("sign", "/fd", "SHA256", "/d", "NexusMuxer")
    if (-not [string]::IsNullOrWhiteSpace($SignCertPfx)) {
        $baseArgs += @("/f", $SignCertPfx)
        if (-not [string]::IsNullOrWhiteSpace($SignCertPassword)) {
            $baseArgs += @("/p", $SignCertPassword)
        }
        if (-not [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
            $baseArgs += @("/sha1", $SignCertThumbprint)
        }
    } else {
        $baseArgs += @("/sha1", $SignCertThumbprint)
    }

    $tsServers = @($TimestampUrl, "http://timestamp.sectigo.com") | Select-Object -Unique
    $signed = $false
    foreach ($ts in $tsServers) {
        $tryArgs = $baseArgs + @("/tr", $ts, "/td", "SHA256", $FilePath)
        & $signtool @tryArgs
        if ($LASTEXITCODE -eq 0) {
            $signed = $true
            break
        }
        Write-Warning "Timestamping via $ts failed on $FilePath; trying fallback..."
    }

    if (-not $signed) {
        Write-Warning "All timestamp servers failed; signing without RFC 3161 timestamp: $FilePath"
        $offlineArgs = $baseArgs + @($FilePath)
        & $signtool @offlineArgs
        if ($LASTEXITCODE -ne 0) {
            throw "Authenticode signing failed on $FilePath (exit $LASTEXITCODE)"
        }
    }
    Write-Host "    Signed: $FilePath" -ForegroundColor Green
}

function Get-InnoSignToolCommand {
    if ($SkipSign) { return $null }
    if ([string]::IsNullOrWhiteSpace($SignCertPfx) -and [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
        return $null
    }
    $signtool = Find-SignTool
    if (-not $signtool) { return $null }
    $cmd = "`$q$signtool`$q sign /fd SHA256 /d `$qNexusMuxer`$q"
    if (-not [string]::IsNullOrWhiteSpace($SignCertPfx)) {
        $cmd += " /f `$q$SignCertPfx`$q"
        if (-not [string]::IsNullOrWhiteSpace($SignCertPassword)) {
            $cmd += " /p `$q$SignCertPassword`$q"
        }
        if (-not [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
            $cmd += " /sha1 $SignCertThumbprint"
        }
    } else {
        $cmd += " /sha1 $SignCertThumbprint"
    }
    $cmd += " /tr $TimestampUrl /td SHA256 `$f"
    return $cmd
}

function Assert-NoUserPathLeak([string]$BinaryPath) {
    if (-not (Test-Path $BinaryPath)) {
        throw "Missing binary for path-leak audit: $BinaryPath"
    }
    $bytes = [System.IO.File]::ReadAllBytes($BinaryPath)
    $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
    $utf16 = [System.Text.Encoding]::Unicode.GetString($bytes)

    $needles = @()
    if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
        $needles += $env:USERPROFILE
    }
    if (-not [string]::IsNullOrWhiteSpace($env:USERNAME)) {
        $needles += ("Users\" + $env:USERNAME)
        $needles += ("Users/" + $env:USERNAME)
    }
    foreach ($n in $needles) {
        if ($ascii.IndexOf($n, [System.StringComparison]::OrdinalIgnoreCase) -ge 0 -or
            $utf16.IndexOf($n, [System.StringComparison]::OrdinalIgnoreCase) -ge 0) {
            throw "Path-leak audit failed: user path '$n' found in binary $BinaryPath"
        }
    }
    Write-Host "    Path-leak audit OK (no user paths found): $(Split-Path -Leaf $BinaryPath)" -ForegroundColor DarkGreen
}

function Configure-SanitizedRustFlags {
    $cargoHome = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
        $env:CARGO_HOME
    } else {
        Join-Path $env:USERPROFILE ".cargo"
    }
    $rustupHome = if (-not [string]::IsNullOrWhiteSpace($env:RUSTUP_HOME)) {
        $env:RUSTUP_HOME
    } else {
        Join-Path $env:USERPROFILE ".rustup"
    }

    $flags = @()
    if (-not [string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
        $flags += $env:RUSTFLAGS
    }
    $flags += "--remap-path-prefix=$cargoHome=/cargo"
    $flags += "--remap-path-prefix=$rustupHome=/rustup"
    if (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
        $flags += "--remap-path-prefix=$($env:USERPROFILE)=/user"
    }
    $flags += "--remap-path-prefix=$RootDir=/src"
    $flags += "-C"
    $flags += "link-arg=/PDBALTPATH:%_PDB%"

    $env:RUSTFLAGS = ($flags -join " ")
    Write-Host "    RUSTFLAGS configured with --remap-path-prefix and /PDBALTPATH:%_PDB%" -ForegroundColor DarkGray
}

Push-Location $RootDir
try {
    Ensure-MsvcEnv
    Resolve-SigningConfig

    $StagedBackendExe = Join-Path $StagingDir "bin\nexusmuxer.exe"
    $StagedGuiExe = Join-Path $StagingDir $GuiExeName

    if (-not $PackageOnly) {
        # 1. Verify / download external toolchain + SHA-256 gate
        $hasFfmpeg = Test-Path (Join-Path $ToolsSrcDir "ffmpeg\ffmpeg.exe")
        if ($FetchTools -or -not $hasFfmpeg -or -not (Test-Path $RedistSrcExe)) {
            Write-Step "Downloading / preparing external toolchain via scripts\fetch-tools.ps1"
            & $FetchScript
            if ($LASTEXITCODE -ne 0) { throw "fetch-tools.ps1 failed (exit $LASTEXITCODE)" }
        } else {
            Write-Step "Verifying toolchain SHA-256 integrity (scripts\fetch-tools.ps1 -VerifyOnly)"
            & $FetchScript -VerifyOnly
            if ($LASTEXITCODE -ne 0) { throw "Toolchain SHA-256 verification failed (exit $LASTEXITCODE)" }
        }

        # 2. Workspace test suite
        if (-not $SkipTests) {
            Write-Step "Running workspace tests (cargo test --workspace)"
            & cargo test --workspace
            if ($LASTEXITCODE -ne 0) { throw "cargo test failed (exit $LASTEXITCODE)" }
        }

        # Configure RUSTFLAGS to strip local user paths from release binaries
        Write-Step "Configuring reproducible build (stripping local paths from binaries)"
        Configure-SanitizedRustFlags

        # 3. Optimized Release build for back-end (LTO + strip)
        Write-Step "Building Release Back-End v$AppVersion (cargo build --release --bin nexusmuxer)"
        & cargo build --release --bin nexusmuxer
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit $LASTEXITCODE)" }

        $ReleaseExe = Join-Path $RootDir "target\release\nexusmuxer.exe"
        if (-not (Test-Path $ReleaseExe)) {
            throw "Release binary not found: $ReleaseExe"
        }
        Assert-NoUserPathLeak $ReleaseExe

        # 4. Export updated IPC JSON schemas using the release binary
        Write-Step "Exporting IPC protocol JSON schemas"
        $SchemasDir = Join-Path $RootDir "schemas"
        & $ReleaseExe export-schema --out $SchemasDir
        if ($LASTEXITCODE -ne 0) { throw "export-schema failed (exit $LASTEXITCODE)" }

        # 5. Build Tauri v2 + React/TypeScript Desktop GUI
        $GuiReleaseExe = Join-Path $GuiDir "src-tauri\target\release\nexusmuxer-gui.exe"
        if (-not $SkipGui) {
            Ensure-NodePath
            Write-Step "Building Tauri v2 Desktop GUI (v$AppVersion)"
            Push-Location $GuiDir
            try {
                & npm.cmd run tauri -- build --no-bundle
                if ($LASTEXITCODE -ne 0) { throw "Tauri GUI build failed (exit $LASTEXITCODE)" }
            }
            finally {
                Pop-Location
            }
            if (-not (Test-Path $GuiReleaseExe)) {
                throw "Release GUI executable not found: $GuiReleaseExe"
            }
            Assert-NoUserPathLeak $GuiReleaseExe
        }

        # 6. Assemble staging directory
        Write-Step "Preparing staging directory: $StagingDir"
        if (Test-Path $StagingDir) {
            Remove-Item -Path $StagingDir -Recurse -Force
        }
        New-Item -ItemType Directory -Path (Join-Path $StagingDir "bin") -Force | Out-Null
        New-Item -ItemType Directory -Path (Join-Path $StagingDir "tools") -Force | Out-Null
        New-Item -ItemType Directory -Path (Join-Path $StagingDir "schemas") -Force | Out-Null
        New-Item -ItemType Directory -Path (Join-Path $StagingDir "licenses") -Force | Out-Null
        New-Item -ItemType Directory -Path (Join-Path $StagingDir "redist") -Force | Out-Null

        Copy-Item -Path $ReleaseExe -Destination $StagedBackendExe -Force
        $OcrScriptSrc = Join-Path $RootDir "scripts\ocr\nexmux_ocr.py"
        if (Test-Path $OcrScriptSrc) {
            $OcrToolsDst = Join-Path $ToolsSrcDir "ocr"
            New-Item -ItemType Directory -Path $OcrToolsDst -Force | Out-Null
            Copy-Item -Path $OcrScriptSrc -Destination (Join-Path $OcrToolsDst "nexmux_ocr.py") -Force
        }
        Copy-Item -Path (Join-Path $ToolsSrcDir "*") -Destination (Join-Path $StagingDir "tools") -Recurse -Force
        Copy-Item -Path (Join-Path $SchemasDir "*.json") -Destination (Join-Path $StagingDir "schemas") -Force
        Copy-Item -Path (Join-Path $RootDir "packaging\THIRD_PARTY_NOTICES.md") -Destination (Join-Path $StagingDir "licenses\THIRD_PARTY_NOTICES.md") -Force
        if (Test-Path $LicensesSrcDir) {
            Copy-Item -Path (Join-Path $LicensesSrcDir "*") -Destination (Join-Path $StagingDir "licenses") -Force
        }
        foreach ($reqLic in @("GPL-3.0.txt", "GPL-2.0.txt", "LGPL-2.1.txt", "SOURCE_OFFER.txt", "THIRD_PARTY_NOTICES.md")) {
            if (-not (Test-Path (Join-Path $StagingDir "licenses\$reqLic"))) {
                throw "Missing required license file in staging: licenses\$reqLic"
            }
        }

        if (-not (Test-Path $RedistSrcExe)) {
            throw "Missing vc_redist.x64.exe at $RedistSrcExe. Run scripts\fetch-tools.ps1."
        }
        Copy-Item -Path $RedistSrcExe -Destination (Join-Path $StagingDir "redist\vc_redist.x64.exe") -Force

        Sign-BinaryIfConfigured $StagedBackendExe

        if (Test-Path $GuiReleaseExe) {
            Copy-Item -Path $GuiReleaseExe -Destination $StagedGuiExe -Force
            Sign-BinaryIfConfigured $StagedGuiExe
        } elseif (-not $SkipGui) {
            throw "Release GUI executable not found: $GuiReleaseExe"
        }

        $ReadmeText = @"
NexusMuxer (NexMux) v$AppVersion - Windows x64 Desktop Suite & Video Muxing Engine
Author: Edoardo Flore
==================================================================================

Launch Desktop GUI:
  $GuiExeName

Non-Admin Installation:
  The Setup.exe installer supports both per-user installation without administrator
  rights (%LocalAppData%\Programs\NexusMuxer) and system-wide installation for all
  users (%ProgramFiles%\NexusMuxer).

Windows Prerequisite (Portable ZIP package only):
  If you run the Portable version on a clean Windows system and encounter a startup
  error (0xC0000135 / missing VCRUNTIME140.dll), run the following first:
    redist\vc_redist.x64.exe /install /quiet /norestart
  The Setup.exe installer installs this runtime automatically when needed.

Main CLI Commands (from Command Prompt or PowerShell):
  nexmux doctor                 Verify toolchain and NVIDIA/CUDA GPU
  nexmux hardware               Report NVIDIA, Intel Arc/QSV, and AMD Radeon/AMF GPU capabilities
  nexmux probe <file>           Unified MediaGraph analysis (HDR/DV/Audio/Sub)
  nexmux crop-detect <file>     NVDEC CUDA-accelerated black-bar detection
  nexmux presets                List Smart Presets (built-in + custom user presets)
  nexmux preset-save <json>     Save a custom Smart Preset
  nexmux apply-preset ...       Apply a Smart Preset and run the job
  nexmux batch ...              Batch-process entire folders/seasons
  nexmux quick-demux ...        Pure demux of all streams + RPU/HDR10+/chapters
  nexmux serve                  Start the Named Pipe IPC daemon (\\.\pipe\nexusmuxer-ipc)
  nexmux ipc-ping               Verify connection to the IPC daemon

Directories:
  bin\        Back-end daemon and CLI (nexusmuxer.exe + nexmux.exe alias)
  tools\      Isolated open-source toolchain (FFmpeg, MKVToolNix, GPAC MP4Box, dovi_tool, NVEncC, QSVEncC, VCEEncC, SeConv, Tesseract 5, PaddleOCR ONNX, VapourSynth, felbaker, ffms2, etc.)
  schemas\    IPC protocol v1.14.0 JSON Schemas
  licenses\   Full open-source licenses (GPL, LGPL, Apache, MIT, BSD) and written source offer
  redist\     Microsoft Visual C++ 2015-2022 Redistributable (x64)
"@
        Set-Content -Path (Join-Path $StagingDir "README.txt") -Value $ReadmeText -Encoding ASCII
    } else {
        Write-Step "PackageOnly mode: reusing existing staging directory $StagingDir"
        if (-not (Test-Path $StagedBackendExe)) {
            throw "PackageOnly requires staged back-end executable: $StagedBackendExe"
        }
        if (-not (Test-Path $StagedGuiExe)) {
            throw "PackageOnly requires staged GUI executable: $StagedGuiExe"
        }
    }

    # Health check of staged build before packaging
    Write-Step "Verifying staged build (nexusmuxer.exe doctor --no-system-path)"
    & $StagedBackendExe doctor --no-system-path
    if ($LASTEXITCODE -ne 0) { throw "Staged doctor check failed (exit $LASTEXITCODE)" }

    $Artifacts = @()

    # Copy versioned standalone GUI executable to dist\
    $StagedGuiExeCheck = Join-Path $StagingDir $GuiExeName
    if (Test-Path $StagedGuiExeCheck) {
        $DistGuiExe = Join-Path $DistDir $GuiExeName
        Copy-Item -Path $StagedGuiExeCheck -Destination $DistGuiExe -Force
        $Artifacts += $DistGuiExe
        Write-Host "    Created: $DistGuiExe" -ForegroundColor Green
    }

    # 7. Versioned Portable ZIP package (with lightweight nexmux.cmd wrapper)
    $PortableName = "NexusMuxer-v$AppVersion-Portable-x64.zip"
    $PortableZip = Join-Path $DistDir $PortableName
    if (-not $SkipPortableZip) {
        Write-Step "Creating Portable archive: dist\$PortableName"
        $PortableTmp = Join-Path $DistDir "portable_tmp"
        if (Test-Path $PortableTmp) { Remove-Item -Path $PortableTmp -Recurse -Force }
        Copy-Item -Path $StagingDir -Destination $PortableTmp -Recurse -Force
        Set-Content -Path (Join-Path $PortableTmp "bin\nexmux.cmd") -Value "@echo off`r`n`"%~dp0nexusmuxer.exe`" %*" -Encoding ASCII

        if (Test-Path $PortableZip) { Remove-Item -Path $PortableZip -Force }
        Compress-Archive -Path (Join-Path $PortableTmp "*") -DestinationPath $PortableZip -CompressionLevel Optimal
        Remove-Item -Path $PortableTmp -Recurse -Force
        $Artifacts += $PortableZip
        Write-Host "    Created: $PortableZip" -ForegroundColor Green
    } elseif (Test-Path $PortableZip) {
        $Artifacts += $PortableZip
    }

    # 8. Build unified NexusMuxer-v<ver>-Setup.exe installer via Inno Setup 6
    if (-not $SkipInstaller) {
        if (-not (Test-Path $StagedGuiExeCheck)) {
            throw "Cannot build installer without staged GUI executable: $StagedGuiExeCheck (re-run without -SkipGui)."
        }
        $Iscc = Find-Iscc
        if (-not $Iscc) {
            Write-Warning "Inno Setup 6 (ISCC.exe) not found."
            Write-Warning "Install it with: winget install --id JRSoftware.InnoSetup"
        } else {
            $SetupName = "NexusMuxer-v$AppVersion-Setup.exe"
            Write-Step "Building Windows installer: dist\$SetupName"
            $isccArgs = @("/DMyAppVersion=$AppVersion")
            $innoSignCmd = Get-InnoSignToolCommand
            if (-not [string]::IsNullOrWhiteSpace($innoSignCmd)) {
                $isccArgs += "/DEnableCodeSign"
                $isccArgs += "/Snexmuxsign=$innoSignCmd"
                Write-Host "    Inno Setup code signing enabled (Setup.exe + unins000.exe)" -ForegroundColor DarkGray
            }
            $isccArgs += $IssPath
            & $Iscc @isccArgs
            if ($LASTEXITCODE -ne 0) { throw "ISCC.exe failed (exit $LASTEXITCODE)" }
            $SetupExe = Join-Path $DistDir $SetupName
            if ([string]::IsNullOrWhiteSpace($innoSignCmd)) {
                Sign-BinaryIfConfigured $SetupExe
            }
            $Artifacts += $SetupExe
            Write-Host "    Created: $SetupExe" -ForegroundColor Green
        }
    }

    if ([string]::IsNullOrWhiteSpace($SignCertPfx) -and [string]::IsNullOrWhiteSpace($SignCertThumbprint)) {
        Write-Warning "Code signing not configured (-SignCertPfx / -SignCertThumbprint): unsigned executables may trigger a Windows SmartScreen warning."
    }

    # 9. Generate dist\SHA256SUMS.txt for release integrity verification
    if ($Artifacts.Count -gt 0) {
        Write-Step "Computing SHA-256 checksums (dist\SHA256SUMS.txt)"
        $SumLines = @()
        foreach ($art in $Artifacts) {
            if (Test-Path $art) {
                $hash = (Get-FileHash -Path $art -Algorithm SHA256).Hash.ToLowerInvariant()
                $fname = Split-Path -Leaf $art
                $SumLines += "$hash  $fname"
            }
        }
        $SumsPath = Join-Path $DistDir "SHA256SUMS.txt"
        Set-Content -Path $SumsPath -Value $SumLines -Encoding ASCII
        foreach ($line in $SumLines) {
            Write-Host "    $line" -ForegroundColor DarkGray
        }
    }

    # 10. Clean temporary staging directory, superseded releases, and Cargo targets
    if (-not $KeepOldReleases -and $Artifacts.Count -gt 0 -and (Test-Path -LiteralPath $DistDir)) {
        $KeepNames = @(
            "NexusMuxer-v$AppVersion.exe",
            "NexusMuxer-v$AppVersion-Portable-x64.zip",
            "NexusMuxer-v$AppVersion-Setup.exe"
        )
        $OldReleases = Get-ChildItem -LiteralPath $DistDir -File -ErrorAction SilentlyContinue | Where-Object {
            ($_.Name -match '^NexusMuxer-v\d+\.\d+\.\d+.*\.(exe|zip)$') -and
            ($KeepNames -notcontains $_.Name)
        }
        if ($OldReleases) {
            Write-Step "Removing superseded release artifacts from dist\"
            foreach ($old in $OldReleases) {
                Write-Host "    Removed: $($old.Name)" -ForegroundColor DarkGray
                Remove-Item -LiteralPath $old.FullName -Force
            }
        }
    }

    if (-not $KeepStaging -and -not $PackageOnly -and (Test-Path -LiteralPath $StagingDir)) {
        Write-Step "Removing temporary staging directory: $StagingDir"
        Remove-Item -LiteralPath $StagingDir -Recurse -Force
    }

    if (-not $KeepTargets -and -not $PackageOnly) {
        $RootTargetDir = Join-Path $RootDir "target"
        $GuiManifest = Join-Path $GuiDir "src-tauri\Cargo.toml"
        $GuiTargetDir = Join-Path $GuiDir "src-tauri\target"
        if ((Test-Path -LiteralPath $RootTargetDir) -or (Test-Path -LiteralPath $GuiTargetDir)) {
            Write-Step "Cleaning Cargo target directories (pass -KeepTargets to retain build caches)"
            if (Test-Path -LiteralPath $RootTargetDir) {
                & cargo clean
                if ($LASTEXITCODE -ne 0) { Write-Warning "cargo clean (root) exited with $LASTEXITCODE" }
            }
            if ((Test-Path -LiteralPath $GuiManifest) -and (Test-Path -LiteralPath $GuiTargetDir)) {
                & cargo clean --manifest-path $GuiManifest
                if ($LASTEXITCODE -ne 0) { Write-Warning "cargo clean (gui) exited with $LASTEXITCODE" }
            }
        }
    }

    Write-Host "`nBuild & Packaging v$AppVersion completed successfully!" -ForegroundColor Green
}
finally {
    Pop-Location
}
