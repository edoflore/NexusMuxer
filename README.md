<div align="center">

![NexusMuxer — High-Performance Media Muxing, Dynamic HDR & Selective Transcoding Suite](assets/readme/banner-hero.png)

<p>
  <a href="https://github.com/edoflore/nexusmuxer/releases/latest">
    <img src="https://img.shields.io/badge/Release-v1.8.0-2d6cb5?style=flat-square" alt="Release v1.8.0" />
  </a>
  <img src="https://img.shields.io/badge/Platform-Windows%20x64-1e293b?style=flat-square" alt="Platform Windows x64" />
  <img src="https://img.shields.io/badge/Engine-Rust%20%2B%20Tauri%20v2-334155?style=flat-square" alt="Rust + Tauri v2" />
  <img src="https://img.shields.io/badge/IPC%20Protocol-v1.14.0-475569?style=flat-square" alt="IPC Protocol v1.14.0" />
  <img src="https://img.shields.io/badge/License-MIT%20%7C%20Apache--2.0-16a34a?style=flat-square" alt="License MIT OR Apache-2.0" />
</p>

<p>
  <a href="#download--installation"><strong>Download</strong></a> ·
  <a href="#interface-preview"><strong>Interface</strong></a> ·
  <a href="#technical-deep-dive"><strong>Technical Deep Dive</strong></a> ·
  <a href="#licenses--third-party-notices"><strong>Licenses</strong></a>
</p>

</div>

---

## What Is NexusMuxer?

**NexusMuxer** (CLI alias: **NexMux**) is a native **Windows x64** desktop suite and high-performance muxing engine for video, audio, subtitles, chapters, attachments, HDR10+, and dynamic HDR (DV) streams. It handles everything from quick remuxes and instant metadata edits to **80+ GB** 4K/8K UHD pipelines safely, atomically, and offline.

### Why It Was Built

Working with high-bitrate UHD media usually means juggling half a dozen command-line utilities, hand-written scripts, and massive temporary writes just to inspect dynamic HDR metadata, convert incompatible profiles, transcode surround audio, or OCR graphical subtitles. **NexusMuxer** was born to solve that workflow fragmentation: it places proven open-source media tools behind one deterministic **5-crate Rust engine** and a fast, responsive desktop interface — with pre-flight safety checks, in-RAM streaming pipes, and zero orphan processes.

### At a Glance

- **Unified Mux, Demux & In-Place Workflow:** Remux to MKV, MP4, MOV, MPEG-TS, M2TS, WebM, or Blu-ray (BDMV/ISO), demux elementary streams and HDR sidecars, manage chapters and cover art attachments, or patch MKV headers in-place (`<0.1s` via `mkvpropedit`) with 1-click undo snapshots.
- **Engineered for 80+ GB UHD Media:** Deterministic 5-crate Rust DAG scheduler with dual CPU/GPU semaphores (capped to your host hardware), always-on in-RAM streaming pipes (`ffmpeg | dovi_tool`), atomic `.part.<ext>` writes, free-space pre-flight checks, zero-trace cleanup, and zero orphan processes.
- **Dynamic HDR, DV & FEL Native:** Composable DV & HDR10+ workflows, lossless Profile 7 → 8.1 conversion with hardware auto-crop, Complex FEL detection and baking (`VapourSynth` + `felbaker`), interactive L1/L2/L8/HDR10+ charts, fake/static DV diagnostics, and an atomic RPU Metadata Studio.
- **Multi-Vendor GPU & CPU Transcoding, Audio & Local OCR Subtitles:** Hardware encoding (`NVEncC64`, `QSVEncC64`, `VCEEncC64`, FFmpeg hwaccel) and CPU `x264`/`x265` with target FPS conversion, lossless/lossy surround audio transcoding & core extraction, and 5-format subtitle conversion (`SRT`, `ASS`, `SUB/IDX`, `SUP`, `VTT`) powered by a 3-tier 100% local OCR engine (PaddleOCR DirectML/CPU, Tesseract 5, and optional local Vision-LLM).
- **Metadata Precision, Smart Presets & Batch Queues:** Full Matroska v4 / RFC 9559 accessibility flags, canonical BCP 47 `LanguageIETF` tags, template-based Track Auto-Naming, expandable per-track MediaInfo inspection, custom rule-based Smart Presets, and recursive folder batching.
- **Offline-First & Transparent:** Zero telemetry, an opt-out verified auto-updater that makes zero network requests when disabled, live telemetry KPIs & sparklines in the Job Queue, **8 UI languages**, and **System / Dark / Light** themes.

---

<div align="center">

![NexusMuxer Architecture — Inputs, Rust DAG Engine, Outputs](assets/readme/banner-architecture.png)

</div>

---

## Interface Preview

The desktop interface supports **System / Dark / Light** themes (with real Windows theme detection). Below is the unified **Workflow** workspace followed by key feature views:

<div align="center">
  <img src="assets/readme/gui-multiplexer-dark.png" alt="NexusMuxer v1.8.0 Unified Workflow Workspace (Dark Theme)" width="100%" />
  <sub><em>Multiplexer — Unified Workflow (Dark Theme): sources, tracks, chapters &amp; cover art, BCP 47 language selector, RFC 9559 flags, Track Auto-Namer, hardware-aware CPU/GPU parallelism, and In-Place Patch detection.</em></sub>
</div>

<br />

| Light Theme Workspace | Info Tool &amp; MediaInfo Details | Dynamic HDR &amp; FEL Diagnostics |
| :---: | :---: | :---: |
| ![Light Theme Workspace](assets/readme/gui-multiplexer-light.png) | ![Info Tool and MediaInfo Details](assets/readme/gui-infotool-mediainfo-dark.png) | ![Dynamic HDR and FEL Diagnostics](assets/readme/gui-hdr-diagnostics-dark.png) |
| <sub>High-contrast light interface matching the Windows OS theme automatically.</sub> | <sub>Container summary, track list with chapters &amp; cover art, and expandable per-track MediaInfo inspection with 1-click copy.</sub> | <sub>Complex FEL verdict, static/fake DV detector, interactive L1/L2/L8/HDR10+ charts, and RPU Studio.</sub> |

<br />

| In-Place MKV Header Patch (`<0.1s`) | Job Queue &amp; Live Telemetry | Smart Preset Editor |
| :---: | :---: | :---: |
| ![In-Place MKV Header Patch Modal](assets/readme/gui-inplace-patch-dark.png) | ![Job Queue and Live Telemetry Drawer](assets/readme/gui-queue-dark.png) | ![Smart Preset Editor](assets/readme/gui-presets-dark.png) |
| <sub>Patch EBML headers, flags, chapters &amp; attachments via `mkvpropedit` with command preview and 1-click undo snapshot.</sub> | <sub>Expanded telemetry drawer with active-node progress, live FPS/speed/bitrate/ETA KPIs, sparklines, and real-time logs.</sub> | <sub>Built-in and custom rule-based presets stored in `%AppData%\NexusMuxer\presets\` plus recursive folder batching.</sub> |

---

## Download & Installation

Pre-built Windows x64 binaries are available on the [Releases page](https://github.com/edoflore/nexusmuxer/releases/latest):

| Package | File | Notes |
| :--- | :--- | :--- |
| **Installer (`.exe` — Recommended)** | `NexusMuxer-v1.8.0-Setup.exe` | Complete suite with bundled isolated toolchain. Supports per-user install (`%LocalAppData%\Programs\NexusMuxer`, no admin required) or system-wide (`%ProgramFiles%\NexusMuxer`). |
| **Portable (`.zip`)** | `NexusMuxer-v1.8.0-Portable-x64.zip` | Extract anywhere and run `NexusMuxer-v1.8.0.exe` directly with no installation required. |
| **Checksums** | `SHA256SUMS.txt` | Verify download integrity via PowerShell `Get-FileHash`. |

---

<a id="technical-deep-dive"></a>

<details>
<summary><strong>Technical Deep Dive — Architecture, HDR/DV Engine, Encoders, IPC Protocol, CLI &amp; Release History</strong></summary>

<br />

### 1. Core Architecture &amp; 5-Crate Rust Workspace

NexusMuxer targets **`x86_64-pc-windows-msvc`** and separates its back-end into five focused Rust crates so the execution engine, OS supervision layer, external tool adapters, IPC contract, and desktop UI stay cleanly decoupled:

| Crate | Responsibility |
| :--- | :--- |
| `nexusmuxer-protocol` | Shared IPC protocol `v1.14.0` contract (`MediaGraph`, `JobSpec`, `DagPlan`, `ValidationReport`, `JobEvent`, `HardwareCapabilities`, `AutoCropResult`, `CustomPresetSpec`, `BatchScanResult`, `MkvHeaderPatchSpec`, `TrackFlagsRfc9559`, `TrackAutoNamerConfig`, `SubtitleOcrSpec` 3-tier local OCR, `TrackKind::Chapters`, `TrackKind::Attachment`, etc.) and automated JSON Schema export. |
| `nexusmuxer-win32` | Native Windows primitives: `CREATE_NO_WINDOW`, `Win32JobObject` (`KILL_ON_JOB_CLOSE`), `Win32AppMutex`, `ProcessPriority::BelowNormal`, EcoQoS opt-out, free-space probing via `GetDiskFreeSpaceExW`, Named Pipe ACLs, and extended-length `\\?\` paths. |
| `nexusmuxer-adapters` | Structured wrappers for `ffprobe`, `MediaInfo CLI`, `mkvmerge -J` container/track identification, and hardware-accelerated auto-crop detection. |
| `nexusmuxer-core` | `ToolchainManager`, `HardwareProber`, `MediaInspector`, `ScratchManager`, process supervisor, `DagExecutor`, `JobValidator`, `JobPlanner`, `RuleEngine` (built-in + custom Smart Presets), persistent `JobManager` queue, and batch folder engine. |
| `nexusmuxer-daemon` | Dual-executable entry point (`nexusmuxer.exe` and NTFS hardlink `nexmux.exe`), full CLI surface, and full-duplex NDJSON IPC server (`\\.\pipe\nexusmuxer-ipc` and `--stdio`). |

- **Windows MSVC Stack Stability:** Configures an explicit 8 MiB main-thread stack (`/STACK:8388608` in `crates/nexusmuxer-daemon/build.rs`) and isolates heavy schema/async paths so debug and release builds remain immune to Windows default 1 MiB stack overflows.
- **Clean Machine-Readable Streams:** `tracing` diagnostics write exclusively to `stderr`, guaranteeing `stdout` stays uncorrupted for `--json` CLI responses and `--stdio` NDJSON IPC framing.

---

### 2. DAG Execution Engine, In-RAM `PipeNode` &amp; High-Volume I/O Safety (80+ GB)

Every job is compiled into a directed acyclic graph (**DAG**) before a single byte is written to disk:

- **Parallel Scheduling with Dual Semaphores:** Independent branches (for example video processing, audio conversion, and subtitle OCR) run concurrently under separate `NodeResource::CpuIo` and `NodeResource::Gpu` semaphores, preventing GPU session exhaustion without throttling I/O or CPU workers.
- **In-RAM Streaming Pipes (`PipeNode`):** On container sources, single-pass dynamic HDR workflows (`ConvertDv7To81` without custom L5 crop, `StripDolbyVisionToHdr10`, `StripHdr10Plus`, `ExtractRpuOnly`) stream directly through a **256 KiB** in-RAM buffer (`ffmpeg | dovi_tool` or `hdr10plus_tool`). This completely eliminates **80+ GB** raw intermediate `.hevc` writes from scratch storage while delivering continuous progress percentages and ETA from the very first second.
- **Deterministic Checkpoints:** Each DAG node computes a deterministic `fingerprint()` recorded inside `manifest.json` within its isolated `nexmux_job_<id>` scratch workspace, enabling safe stage reuse and error diagnostics. Configurable cleanup policies support deleting intermediates on success while keeping them on failure, always deleting, or keeping all intermediates.
- **Atomic Output Commits &amp; Pre-Flight Checks:** All writes target temporary `.part.<ext>` files and are atomically committed to the final destination only when the process exits with code `0`. Before execution starts, `JobValidator` estimates peak scratch and output sizes and checks free space via `GetDiskFreeSpaceExW` on both scratch and target volumes.
- **Zero Orphan Processes:** Every spawned external binary is attached to a `Win32JobObject` configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, `CREATE_NO_WINDOW`, and `BelowNormal` CPU priority with EcoQoS disabled. Cancelling a job (`cancel_job`) or closing the daemon terminates every child process instantly while keeping the desktop responsive under heavy 80+ GB disk loads.

---

### 3. Dynamic HDR, DV, FEL &amp; RPU Diagnostics

- **Composable DV &amp; HDR Operations:** Configure dynamic HDR (DV) and HDR10+ independently per video track:
  - **DV operations:** Keep, strip to HDR10, lossless Profile 7 → 8.1 conversion (with optional automatic or manual L5 active-area crop), Profile 8.1 preserve-mapping (`-m 5`), Profile 7 MEL (`-m 1`), Profile 8.4 HLG (`-m 4`), inject external `RPU.bin`, or mux an external Enhancement Layer (`.hevc`).
  - **HDR10+ operations:** Keep, strip, inject external HDR10+ `.json`, or convert HDR10+ → DV Profile 8.1 with selectable peak-brightness source (`histogram`, `histogram99`, `max_scl`, `max_scl_luminance`) and optional HDR10+ removal after conversion.
  - Combined operations (such as DV conversion alongside HDR10+ stripping) run in a single pass where supported.
- **Complex FEL Detection &amp; Baking:** Analyzes DV Profile 7 streams for complex Enhancement Layer brightness/reshaping residuals (active NLQ, MMR chroma, non-identity mapping, and peak excess above Base Layer mastering luminance) with optional `VapourSynth` pixel verification. When complex FEL data is detected, automated Profile 7 → 8.1 FEL baking runs through `VapourSynth` + `felbaker` piped directly to `NVEncC64`, `QSVEncC64`, `VCEEncC64`, or CPU `libx265`.
- **Dynamic HDR Diagnostics &amp; RPU Studio:**
  - Interactive charts for **DV L1 luminance** (nits / PQ toggle, scene-cut markers), **L2 creative trims (CMv2.9)**, **L8 creative trims (CMv4.0)**, and **HDR10+ dynamic luminance**.
  - Automatic **genuine vs. static/fake DV assessment** inspecting scene counts, L1 variance/standard deviation, mapping curves, and active trim presence.
  - **RPU Metadata Studio (`dovi_tool editor`):** Atomic metadata edits (profile conversion mode, L5 crop/drop, L6 mastering/CLL/FALL override, L9 primaries, L11 content type, CMv4.0 add/remove, level transfer from an external RPU) with structured before/after summaries.
  - **Fast PNG Chart Export &amp; Cancellable Analysis:** High-resolution PNG exports reuse cached extracted RPU/HDR10+ artifacts; long-running HDR analyses report live progress (`AnalysisProgressEvent`) without arbitrary timeouts and can be aborted immediately via `cancel_analysis` with orphan-free cleanup.
- **Independent Demux Sidecars:** In Demux mode, `RPU.bin`, `BL.hevc`, `EL.hevc`, and HDR10+ `.json` extractions are listed as independent subordinate rows beneath each video track so they can be extracted even when the parent video stream is excluded.
- **Hardware Auto-Crop:** Detects active picture bounds and letterbox margins via hardware-accelerated decoding (with CPU fallback) and feeds coordinates directly into encoder crop settings or RPU L5 borders.

---

### 4. Containers, Multi-Vendor GPU &amp; CPU Transcoding, Audio &amp; Subtitles

- **Smart Container Routing:**
  - **Matroska (`.mkv`):** Full-featured remuxing and property editing via `MKVToolNix` (`mkvmerge`, `mkvextract`, `mkvpropedit`). Uses `mkvmerge -J` container identification across containers with native track-number matching and automatic `FFmpeg` fallback extraction when a track lacks a `mkvmerge` ID.
  - **MP4 / MOV (`.mp4` / `.mov`):** Direct single-pass `FFmpeg` remux for standard (non-DV) outputs preserving MPEG-TS PTS/DTS sync tables on Open-GOP 4K/8K HEVC streams. Includes an optional **FFmpeg Single-Pass (Fast Remux)** mode for DV Profile 5/8.x container-to-container MP4 copy with dynamic `dvh1`/`hvc1` FourCC tagging, automatic fallback to `MP4Box` for Profile 7, `.mov`, or processed/encoded video, and mandatory post-mux `ffprobe` `dvcC`/`dvvC` + `MediaInfo` HDR verification. `-movflags +faststart` is disabled by default and exposed as an opt-in checkbox so local playback remuxes stay single-pass. `mov_text`/`tx3g` timed-text subtitles extract cleanly as `.srt` (`-c:s srt -f srt`).
  - **MPEG-TS / M2TS / Blu-ray:** `.meta`-driven muxing and BDMV folder or `.iso` image generation via `tsMuxeR`.
- **Multi-Vendor GPU &amp; CPU Video Transcoding:**
  - Dedicated hardware encoder integration via `NVEncC64`, `QSVEncC64`, `VCEEncC64`, and `FFmpeg` hardware backends (HEVC 10-bit, AV1, H.264), with live runtime driver/API capability probing and **hardware-filtered backend menus** across Track Properties and Preset Editor that automatically hide unavailable hardware encoders.
  - **Workload-Aware Multi-GPU Routing:** Tracks encode and decode capabilities separately per detected adapter so hybrid systems can pair dedicated hardware decode with discrete 10-bit / dynamic HDR encoding.
  - **CPU Software Transcoding (`x264` / `x265`):** Exposed via `VideoEncoderBackend::FfmpegCpu` with CRF/ABR rate control, presets (`veryfast..veryslow`, default `slow`), 10-bit HDR10/HLG signaling, and DV Profile 8.1 RPU + HDR10+ injection for `libx265`.
  - **Target FPS Conversion:** Built into video transcoding with common presets and custom rational FPS input. Supports **Keep duration** (frame resampling) or **Change duration** (1:1 frame pacing with automatic same-input audio tempo/pitch, subtitle, and chapter recalibration).
- **Audio, Subtitles &amp; Chapters:**
  - Bit-exact audio stream copy, conditional **Extract Core** (AC3 core from TrueHD / DTS core), multi-codec conversion via `FFmpeg` (`E-AC3`, `AC3`, `AAC`, `FLAC`, `ALAC`, `Opus`, `PCM 16/24-bit`), **24-bit PCM WAV** with automatic RF64 header switching above 4 GiB, and high-precision speed/FPS conversion (`libsoxr` resampling or pitch-preserving `rubberband`).
  - Graphical subtitle OCR (`PGS`, `VobSub` → `SRT`, `ASS`, `WebVTT`) powered by a **3-tier 100% local OCR engine** — **PaddleOCR PP-OCRv5 ONNX** (`Balanced`, default, DirectML GPU / CPU), **Tesseract 5** (`Faster`, multi-threaded CPU), and an optional on-demand local **Vision-LLM** add-on (`Best quality`, `GLM-OCR 0.9B Q8_0` via `llama.cpp` Vulkan) — with italic detection, optional ASSA screen-alignment tags, and `SubtitleEdit CLI / SeConv` post-processing with bundled OCR dictionaries.
  - **First-Class Chapters &amp; Cover Art / Attachments:** Embedded and standalone XML/OGM chapters, cover art images (`.jpg`/`.png`/`.webp`), and font attachments (`.ttf`/`.otf`/`.woff`/`.woff2`) are inspected, displayed, kept, dropped, or patched directly alongside video, audio, and subtitle tracks.
  - **Instant In-Place MKV Header Patch (`<0.1s`):** When modifying only segment title, track names, BCP 47 languages, Default/Forced/RFC 9559 flags, chapters, or attachments on a single Matroska/WebM container, NexusMuxer surfaces **In-Place Patch Ready** and applies changes directly via `mkvpropedit` with command preview and optional lightweight metadata undo snapshots (`patch_mkv_headers` / `revert_mkv_header_patch`).
  - **Matroska v4 / RFC 9559 Flags, BCP 47 &amp; Track Auto-Namer:** Full read/write support for `Commentary`, `Hearing Impaired (SDH)`, `Visual Impaired`, `Text Descriptions`, `Original`, and `Enabled` flags, canonical `LanguageIETF` tags (`--normalize-language-ietf canonical` with automatic ISO 639-2 fallback for MP4/MOV/TS), and template-based **Track Auto-Naming** in both single tabs and batch queues.

---

### 5. Smart Presets, Folder Batching &amp; CLI (`nexmux`)

- **Rule-Based Smart Presets:** Ships with built-in compatibility, audio-extraction, and full-demux presets, plus a visual **Custom Preset Editor** mapped 1:1 to `CustomPresetSpec` JSON files persisted in `%AppData%\NexusMuxer\presets\`. Every preset application returns human-readable `decisions[]` explaining exactly why each track was copied, converted, OCR'd, or dropped.
- **Batch Folder Mode:** `scan_batch` previews recursive folder/season trees with total size and suggested outputs; `submit_batch` applies the selected preset across every matching file and enqueues them directly into `JobManager` with automatic output collision suffixing (`_2`, `_3`, …).
- **Companion CLI (`nexmux.exe`):**

```powershell
# Inspect detected external toolchain binaries and hardware capabilities
nexmux doctor

# Inspect a media container or elementary stream
nexmux probe "D:\Media\Sample_4K_UHD.mkv"

# Export the 21 IPC protocol JSON Schemas
nexmux export-schema --out .\schemas

# Start the background NDJSON IPC daemon (Named Pipe or --stdio)
nexmux serve --max-parallel-cpu 2 --max-concurrent-jobs 1
```

---

### 6. Desktop UX, Named Pipe IPC Protocol (`v1.14.0`) &amp; Security

- **Tauri v2 + React/TypeScript Desktop Shell:**
  - Native Windows taskbar progress bar mirroring queued/active jobs.
  - Multi-monitor-aware persistent window size, position, and maximized state.
  - Multi-tab **Multiplexer** and **Info Tool** workspaces with independent state per tab, multi-file drag-and-drop, and always-clickable single-tab `X` reset to empty state.
  - Streamlined **Job Queue** with dynamic `Folder` column width, reserved scrollbar gutter, collapsible error rows, live throughput/ETA telemetry, and filterable engine logs.
  - Theme-aware ISO 639-2 language combobox, **8 UI languages** (`en`, `it`, `es`, `fr`, `pt`, `de`, `ru`, `zh`), and **System (default) / Dark / Light** themes using real Windows registry detection (`HKCU\...\Themes\Personalize\AppsUseLightTheme`).
- **Instant Warm Startup:** Persistent GPU and toolchain caches stored in `%AppData%\NexusMuxer\` deliver `<30 ms` warm startup with non-blocking GUI boot.
- **Full-Duplex Named Pipe IPC (`v1.14.0`):** Single-line NDJSON protocol over `\\.\pipe\nexusmuxer-ipc` (with `nexusmuxer.exe serve --stdio` fallback), documented in [docs/GUI_HANDOFF.md](docs/GUI_HANDOFF.md) and backed by **21 JSON Schemas** in `schemas/`.
- **Secure Opt-Out Auto-Updater:** Built on native Windows WinHTTP (TLS 1.2/1.3) with strict release host allowlisting, manual redirect validation, mandatory `SHA256SUMS.txt` constant-time SHA-256 verification, `WinVerifyTrust` Authenticode validation, strict WebView CSP, and **zero network activity** when disabled in Settings.

---

### 7. Isolated Bundled Toolchain (`tools/`)

| Category | Tools |
| :--- | :--- |
| **Core Muxing &amp; Inspection** | `FFmpeg` / `ffprobe`, `MKVToolNix` (`mkvmerge`, `mkvextract`, `mkvpropedit`), `GPAC/MP4Box`, `tsMuxeR`, `MediaInfo CLI` |
| **Dynamic HDR &amp; DV** | `dovi_tool`, `hdr10plus_tool`, `VapourSynth` (`vspipe`), `felbaker`, `ffms2` |
| **Hardware Encoders** | `NVEncC64`, `QSVEncC64`, `VCEEncC64` |
| **Subtitles &amp; Local OCR** | `PaddleOCR` (`PP-OCRv5` ONNX via ONNX Runtime DirectML), `Tesseract 5` (`tessdata_fast`), `SubtitleEdit CLI / SeConv` (+ OCR dictionaries); optional local `llama.cpp` + `GLM-OCR 0.9B` add-on |

All external binaries remain isolated inside `tools/` (with dedicated subfolders to avoid DLL conflicts) and unmodified under their respective upstream open-source licenses.

---

### 8. Repository Structure

| Path | Description |
| :--- | :--- |
| `crates/nexusmuxer-protocol` | Shared IPC protocol `v1.14.0` structs &amp; JSON Schema export |
| `crates/nexusmuxer-win32` | Native Windows primitives (Job Objects, Mutex, Named Pipe ACL, disk space) |
| `crates/nexusmuxer-adapters` | Wrappers for `ffprobe`, `MediaInfo`, `mkvmerge -J`, and GPU auto-crop |
| `crates/nexusmuxer-core` | Inspector, Validator, Planner, DAG executor, Presets, Batch, and Queue |
| `crates/nexusmuxer-daemon` | `nexusmuxer.exe` / `nexmux.exe` CLI and Named Pipe IPC server |
| `gui/` | Tauri v2 + React/TypeScript desktop application |
| `packaging/` | Inno Setup 6 script, public signing certificate helper, and third-party license notices |
| `schemas/` | 21 generated JSON Schemas for IPC protocol `v1.14.0` |
| `scripts/` | Toolchain fetch, release build, publish, brand asset, and certificate scripts |

---

### 9. Development &amp; Build Commands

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

See [docs/GUI_HANDOFF.md](docs/GUI_HANDOFF.md) for IPC integration details and [scripts/fetch-tools.ps1](scripts/fetch-tools.ps1) for downloading the isolated external toolchain into `./tools/`.

---

### 10. Release History Highlights

- **v1.8.0:** Replaced legacy nOCR fallback with a **3-tier 100% local subtitle OCR engine** (**Tesseract 5.5.6** `Faster` with `tessdata_fast`, **PaddleOCR PP-OCRv5 ONNX** `Balanced` default with DirectML GPU / CPU covering Latin, Cyrillic, and CJK, and optional on-demand **Vision-LLM** `Best quality` using `GLM-OCR 0.9B Q8_0` + `llama.cpp` Vulkan); bundled SubtitleEdit OCR dictionaries for `Fix common OCR errors`; added vertically stacked engine selector &amp; engine-specific local parameter controls in Track Properties; added **Optional Add-ons — AI Vision-LLM OCR** manager in Settings (SHA-256 verified WinHTTP installer &amp; clean uninstaller); added **Reset** and **Clear** buttons to the Multiplexer `Source files` header; and ensured zero-residue uninstallation of `%LocalAppData%\NexusMuxer` and Python bytecode caches.
- **v1.7.0:** Unified **Workflow** multiplexer tab (merged Input/Output, removed redundant controls &amp; right quick-rail, moved MP4/MOV DV options into Track Properties, moved cleanup policy &amp; scratch directory into Settings, aligned inline Demux/Blu-ray options flush left of `Start multiplexing` with fixed 28 px height); first-class **Cover Art &amp; Attachments** (`TrackKind::Attachment`, `ContainerFormat::AttachmentFile`); **Instant In-Place MKV Header Patch (`<0.1s`)** via `mkvpropedit` (`patch_mkv_headers` / `revert_mkv_header_patch`) supporting metadata, RFC 9559 flags, external `.xml` chapters, and cover art/fonts with live diff modal, command preview, and 1-click undo snapshots; full **Matroska v4 / RFC 9559** flags (`Commentary`, `Hearing Impaired / SDH`, `Visual Impaired`, `Text Descriptions`, `Original`, `Enabled`) with 2×4 tri-state chips, canonical **BCP 47 `LanguageIETF`** normalization, and template-based **Track Auto-Namer** (`Auto-Name ▾`, persistent defaults, Batch integration); hardware-derived **CPU &amp; GPU parallel node limits** (`cpu_logical_cores`, `max_supported_gpu_jobs`) with configurable Settings defaults; vertical text centering in Queue rows; and repositioned installer wizard watermark.
- **v1.6.0:** Zero-trace temporary file cleanup enabled by default (removes scratch workspaces, partial `.part.*` files, and incomplete external outputs on failure or cancellation, with retry backoff for Windows file handles) and configurable in Settings — when disabled, scratch files are stored in the final output folder; expanded Job Queue telemetry drawer with animated active-node progress bar, live FPS/speed/frames/bitrate/output size/timecode/ETA finish-clock KPIs, and FPS/I/O sparklines; flush Queue header alignment; 5-format subtitle conversion (`SRT`, `ASS`, `SUB/IDX`, `SUP`, `VTT`) with explicit OCR vs direct conversion notices; refreshed `Copy track` / `Convert subtitle format` labels; and redesigned version-free installer wizard graphics using the chrome wordmark from the README hero banner.
- **v1.5.3:** Faster, smoother auto-updater downloads: best-effort HTTP/2 with a 4 MiB stream receive window (automatic HTTP/1.1 fallback), a decoupled writer/hasher thread with a 2 MiB `BufWriter` and fixed 4 MiB (16 × 256 KiB) buffer pool, `Content-Length` file pre-allocation to reduce NTFS overhead, and a sliding-window (1.5 s) + EMA throughput meter accurately labeled in `MiB/s`.
- **v1.5.2:** Rate-limit-resilient auto-updater with `ETag` / `If-None-Match` conditional caching to avoid consuming GitHub's 60 req/hr API quota, automatic zero-API-quota fallback to `github.com/.../releases/latest` redirect on HTTP `403`/`429` (retaining mandatory `SHA256SUMS.txt` constant-time digest and Authenticode verification), and explicit rate-limit reset diagnostics.
- **v1.5.1:** Dynamic backend- and codec-specific constant-quality bounds (`0–51` for `x264`/`x265`/HEVC/H.264, `0–63` for NVENC AV1, `1–51` for QSV ICQ and VCE/AMF HEVC/H.264 CQP, `1–255` for VCE/AMF AV1 CQP, and unconstrained `>= 1` kbps for Average Bitrate) enforced consistently across Track Properties, Preset Editor, custom preset validation, pre-flight validation, and defensive planner clamping (including FEL baking and NaN/Inf protection).
- **v1.5.0:** CPU `x264`/`x265` transcoding (`VideoEncoderBackend::FfmpegCpu`) with HDR10/HLG &amp; DV 8.1/HDR10+ injection; hardware-filtered encoder menus across Track Properties and Preset Editor; MP4/MKV muxing fixes (`mkvmerge -J` track matching, FFmpeg fallback extraction, `mov_text`/`tx3g` → `.srt`); true Windows OS theme detection via `AppsUseLightTheme`.
- **v1.4.0:** Optional FFmpeg Single-Pass fast remux for DV 5/8.x MP4 with dynamic `dvh1`/`hvc1` tagging, `dvcC`/`dvvC` verification &amp; `MP4Box` fallback; opt-in `+faststart`; multi-tab Info Tool with multi-file drop and single-tab reset; streamlined Job Queue layout; transparent installer header logo; secure opt-out auto-updater.
- **v1.3.0:** GPU video FPS conversion with Keep/Change duration and companion audio/subtitle/chapter recalibration; live FFmpeg hardware encoder runtime probe; cancellable Dynamic HDR analyses (`cancel_analysis`); collapsible queue rows; per-track copy actions in Info Tool.
- **v1.2.0:** Composable Advanced DV/HDR options; independent demux sidecars (`RPU.bin`, `BL.hevc`, `EL.hevc`, HDR10+ JSON); conditional audio core extraction; output collision suffixing (`_2`, `_3`, …); persistent error toasts; cached fast PNG plot export; timeout-free HDR analyses.
- **v1.1.0–v1.1.2:** Complex FEL detector &amp; Profile 7 → 8.1 FEL baking; Dynamic HDR diagnostics &amp; RPU Metadata Studio; live analysis progress reporting; clean AppData uninstall; left-aligned installer watermark; persistent Info Tool state.
- **v1.0.0–v1.0.1:** Initial public release, persistent GPU/toolchain caches (`<30 ms` warm startup), separate encode/decode tracking, and workload-aware hybrid multi-GPU routing.

</details>

---

## Integrity &amp; Code Signing

Release builds generate `dist\SHA256SUMS.txt` for verifying downloaded artifacts and support Authenticode signing via `scripts/build-release.ps1`. See [packaging/certs/README.md](packaging/certs/README.md) for the public `Edoardo Flore` local signing certificate and verification helper (`Trust-EdoardoFlore-Cert.ps1`).

---

## Licenses &amp; Third-Party Notices

NexusMuxer's own source code is dual-licensed under either:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.

External command-line tools bundled inside the isolated `tools/` directory of official release archives remain unmodified and are governed by their respective upstream licenses (including GPLv2, GPLv3, LGPLv2.1, Apache-2.0, MIT, and BSD-2-Clause). See [packaging/THIRD_PARTY_NOTICES.md](packaging/THIRD_PARTY_NOTICES.md) and `packaging/licenses/` for full license texts and source code links.

The README banner graphics (`assets/readme/banner-*.png`) incorporate a display typeface licensed for personal, non-commercial use by **Chequered Ink Ltd.** (the font file itself is not distributed in this repository). Accordingly, those banner images are excluded from the MIT / Apache-2.0 source code license and may not be reused for commercial purposes without a separate font license.

---

## Disclaimer

NexusMuxer is an independent open-source project and is not affiliated with, endorsed by, or sponsored by any hardware vendor, platform provider, or upstream tool maintainer.
