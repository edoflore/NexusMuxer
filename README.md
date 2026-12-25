# NexusMuxer (NexMux) v1.5.0

**NexusMuxer** (CLI alias: **NexMux**) is a native **Windows x64** desktop suite and high-performance muxing engine for video, audio, subtitles, chapters, HDR10+, and dynamic HDR (DV) streams — built to handle everything from everyday remuxes to 70–400 GB 4K/8K UHD files safely and atomically.

It unifies a **5-crate Rust backend** (`nexusmuxer.exe` / `nexmux.exe`) with a **Tauri v2 + React/TypeScript desktop GUI** featuring light/dark/system themes, Windows taskbar progress integration, persistent window placement, live queue logs, batch folder processing, and custom Smart Presets.

---

## Download & Installation

Pre-built Windows x64 binaries are available on the [Releases page](https://github.com/edoflore/nexusmuxer/releases/latest):

- **Installer (`.exe` — Recommended):** `NexusMuxer-v1.5.0-Setup.exe` — Complete desktop suite with the bundled open-source toolchain. Supports per-user installation without administrator privileges (`%LocalAppData%\Programs\NexusMuxer`) or system-wide installation (`%ProgramFiles%\NexusMuxer`).
- **Portable (`.zip`):** `NexusMuxer-v1.5.0-Portable-x64.zip` — Extract anywhere and launch `NexusMuxer-v1.5.0.exe` directly (no installation required).
- **Checksums:** `SHA256SUMS.txt` — Verify downloaded files with PowerShell `Get-FileHash`.

---

## Key Features

- **Unified Media Engine:** Orchestrates an isolated external toolchain (`FFmpeg`, `MKVToolNix`, `GPAC/MP4Box`, `dovi_tool`, `hdr10plus_tool`, `tsMuxeR`, `MediaInfo CLI`, `NVEncC64`, `QSVEncC64`, `VCEEncC64`, `SubtitleEdit CLI / SeConv`).
- **Safe High-Volume I/O:** Atomic `.part.<ext>` writes with commit-on-zero-exit, pre-flight free-space checks (`GetDiskFreeSpaceExW`), Windows Job Objects (`KILL_ON_JOB_CLOSE`), and `BelowNormal` CPU priority with EcoQoS disabled.
- **Dynamic HDR & DV Workflows:** Profile 7 to 8.1 conversion, RPU/HDR10+ sidecar extraction and injection, streaming in-RAM pipe nodes (`ffmpeg | dovi_tool/hdr10plus_tool`), and hardware auto-crop.
- **Smart MP4/MOV Remux:** Direct single-pass FFmpeg remux for standard (non-DV) MP4/MOV outputs (preserving MPEG-TS PTS/DTS/sync tables on Open-GOP 8K/4K HEVC streams) with automatic `MP4Box` routing for DV streams (`dvcC`/`dvvC`).
- **First-Class Chapters Track:** Embedded and standalone (XML/OGM) chapters are inspected, previewed, copied, delayed, or dropped just like video, audio, and subtitle tracks.
- **CPU `x264`/`x265` Transcoding, Hardware-Filtered Menus, MP4/MKV Fixes & OS Theme Fix (v1.5.0):** High-quality CPU software video transcoding (`x264` / `x265` via `VideoEncoderBackend::FfmpegCpu`, IPC protocol **v1.11.0**) with CRF/ABR control, presets (`veryfast..veryslow`, default `slow`), 10-bit HDR10/HLG signaling, and Dolby Vision Profile 8.1 RPU + HDR10+ injection for `libx265`; hardware-filtered encoder backend menus across Track Properties and Preset Editor (both Video Transcode and FEL Bake) hiding unavailable GPU vendors/encoders and removing checkmarks from backend options; MP4/MKV muxing fixes (`mkvmerge -J` container identification across all containers with native track-number matching, FFmpeg fallback extraction when a track lacks a `mkvmerge` ID, and `mov_text`/`tx3g` timed-text subtitle extraction as `.srt` via `-c:s srt -f srt`); and true Windows OS theme detection via `HKCU\...\Themes\Personalize\AppsUseLightTheme` so the `System (Default)` `OS: Dark/Light` badge stays accurate when overriding the window theme.
- **Fast Single-Pass MP4/DV Remux, Info Tool Tabs, Auto-Updater & UI Polish (v1.4.0):** Optional **FFmpeg Single-Pass (Fast Remux)** mode for dynamic HDR (DV) Profile 5/8.x container-to-container MP4 copy (dynamic `dvh1`/`hvc1` FourCC tagging, automatic fallback to `MP4Box` for Profile 7, `.mov`, or processed/encoded video, and mandatory post-mux `ffprobe` `dvcC`/`dvvC` + `MediaInfo` HDR verification); `-movflags +faststart` disabled by default and exposed as an optional checkbox for true single-pass local MP4/MOV remux speed; multi-tab **Info Tool** workspace matching the Multiplexer tab bar (independent MediaGraph, Auto-Crop, FEL, and HDR state per tab plus multi-file drag-and-drop) with an always-clickable single-tab `X` close button resetting to the default empty state in both Multiplexer and Info Tool; streamlined Job Queue layout (removed `Nodes` column, dynamic `Folder` column width with reserved scrollbar gutter so only `Telemetry` resizes); theme-aware ISO 639-2 language combobox; transparent installer header logo; and a **secure opt-out auto-updater** (native Windows WinHTTP TLS 1.2/1.3, strict GitHub host allowlist, manual redirect validation, mandatory `SHA256SUMS.txt` constant-time SHA-256 + `WinVerifyTrust` Authenticode verification, strict WebView CSP, and zero network activity when disabled in Settings).
- **GPU Video FPS Conversion, FFmpeg NVENC Pre-Flight & UI Ergonomics (v1.3.0):** Target frame-rate conversion inside GPU video transcoding (common presets + custom FPS) with selectable **Keep duration** (frame resampling) or **Change duration** (1:1 frame pacing with automatic same-input audio tempo/pitch, subtitle, and chapter recalibration); live FFmpeg NVENC runtime driver/API capability probing with one-click `NVEncC64` fallback and clean raw-stream metadata; instant cancellation of in-progress Dynamic HDR / RPU analyses (`cancel_analysis` with orphan-free Win32 process cleanup); compact collapsible Job Queue rows with expandable error logs; and per-track detail/JSON copy actions in Info Tool.
- **Streamlined DV/HDR & Demux Workflows (v1.2.0):** Composable Advanced DV & HDR track options, independent subordinate DV/HDR10+ demux tracks (RPU, BL.hevc, EL.hevc, HDR10+ JSON), smart conditional audio core extraction, automatic output collision suffixing (`_2`, `_3`, …), persistent error toasts, cached fast PNG plot export, and timeout-free long dynamic HDR analyses.
- **Complex FEL Detection & Baking (v1.1.0):** Inspects Dolby Vision Profile 7 streams for complex Enhancement Layer brightness/reshaping data (with optional VapourSynth pixel verification) and supports automated Profile 7 → 8.1 FEL baking via `VapourSynth` + `felbaker` piped to `NVEncC64`, `QSVEncC64`, `VCEEncC64`, or `libx265`.
- **Dynamic HDR Diagnostics & RPU Studio (v1.1.0):** Interactive L1/L2/L8 Dolby Vision and HDR10+ luminance/trim charts, static/fake Dolby Vision detection, high-resolution PNG plot export, and atomic RPU metadata editing (`dovi_tool editor`) with before/after summaries.
- **Instant GPU Caching & Multi-GPU Routing (v1.0.1):** Persistent GPU & toolchain caches in `%AppData%\NexusMuxer\` (<30 ms warm startup), non-blocking GUI boot, separate encode/decode capability tracking, and workload-aware hybrid GPU routing (e.g. Intel QSV AV1 decode alongside discrete GPU HEVC 10-bit / DV encode).
- **Desktop UX (v1.0.0+):**
  - Native Windows taskbar progress bar during active jobs.
  - Persistent window position, size, and maximized state (multi-monitor aware).
  - Visual theme selector: **System (default)**, **Dark**, or **Light**.
  - 8 UI languages (`en`, `it`, `es`, `fr`, `pt`, `de`, `ru`, `zh`).
  - Non-admin per-user installation (`%LocalAppData%\Programs\NexusMuxer`) and admin system-wide installation (`%ProgramFiles%\NexusMuxer`).

---

## Repository Structure

| Path | Description |
| :--- | :--- |
| `crates/nexusmuxer-protocol` | Shared IPC protocol v1.11.0 structs & JSON Schema export |
| `crates/nexusmuxer-win32` | Native Windows primitives (Job Objects, Mutex, Named Pipe ACL, disk space) |
| `crates/nexusmuxer-adapters` | Adapters for `ffprobe`, `MediaInfo`, `mkvmerge -J`, and GPU auto-crop |
| `crates/nexusmuxer-core` | Inspector, Validator, Planner, DAG executor, Presets, Batch, and Queue |
| `crates/nexusmuxer-daemon` | `nexusmuxer.exe` / `nexmux.exe` CLI and Named Pipe IPC server |
| `gui/` | Tauri v2 + React/TypeScript desktop application |
| `packaging/` | Inno Setup 6 script, local signing certificates, and third-party license notices |
| `schemas/` | 21 generated JSON Schemas for IPC protocol v1.11.0 |
| `scripts/` | Toolchain fetch, release build, brand asset, and certificate scripts |

---

## Development & Build Commands

```powershell
# Verify backend workspace
cargo check --workspace
cargo test --workspace

# Export IPC protocol JSON schemas and regenerate TypeScript types
cargo run --bin nexmux -- export-schema --out .\schemas
Push-Location .\gui
npm ci
npm run gen:types
npx tsc --noEmit
Pop-Location

# Check Tauri desktop backend
Push-Location .\gui\src-tauri
cargo check
Pop-Location

# Full local release build (backend + GUI + Portable ZIP + Inno Setup installer)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-release.ps1
```

See [docs/GUI_HANDOFF.md](docs/GUI_HANDOFF.md) for IPC protocol details and [scripts/fetch-tools.ps1](scripts/fetch-tools.ps1) for downloading the isolated external toolchain into `./tools/`.

---

## Integrity & Code Signing

Release builds generate `dist\SHA256SUMS.txt` for verifying downloaded artifacts and support Authenticode signing via `scripts/build-release.ps1`. See [packaging/certs/README.md](packaging/certs/README.md) for the public `Edoardo Flore` local signing certificate and verification helper (`Trust-EdoardoFlore-Cert.ps1`).

---

## Licenses & Third-Party Notices

NexusMuxer's own source code is dual-licensed under either:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.

External command-line tools bundled inside the isolated `tools/` directory of official release archives remain unmodified and are governed by their respective upstream licenses (including GPLv2, GPLv3, LGPLv2.1, Apache-2.0, MIT, and BSD-2-Clause). See [packaging/THIRD_PARTY_NOTICES.md](packaging/THIRD_PARTY_NOTICES.md) and `packaging/licenses/` for full license texts and source code links.

---

## Disclaimer

NexusMuxer is an independent open-source project and is not affiliated with, endorsed by, or sponsored by any hardware vendor, platform provider, or upstream tool maintainer.
