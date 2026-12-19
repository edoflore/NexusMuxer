# NexusMuxer (NexMux) v1.0.0

**NexusMuxer** (CLI alias: **NexMux**) is a native **Windows x64** desktop suite and high-performance muxing engine for video, audio, subtitles, chapters, HDR10+, and Dolby Vision streams — built to handle everything from everyday remuxes to 70–400 GB 4K/8K UHD files safely and atomically.

It unifies a **5-crate Rust backend** (`nexusmuxer.exe` / `nexmux.exe`) with a **Tauri v2 + React/TypeScript desktop GUI** featuring light/dark/system themes, Windows taskbar progress integration, persistent window placement, live queue logs, batch folder processing, and custom Smart Presets.

---

## Key Features

- **Unified Media Engine:** Orchestrates an isolated external toolchain (`FFmpeg`, `MKVToolNix`, `GPAC/MP4Box`, `dovi_tool`, `hdr10plus_tool`, `tsMuxeR`, `MediaInfo CLI`, `NVEncC64`, `QSVEncC64`, `VCEEncC64`, `SubtitleEdit CLI / SeConv`).
- **Safe High-Volume I/O:** Atomic `.part.<ext>` writes with commit-on-zero-exit, pre-flight free-space checks (`GetDiskFreeSpaceExW`), Windows Job Objects (`KILL_ON_JOB_CLOSE`), and `BelowNormal` CPU priority with EcoQoS disabled.
- **HDR & Dolby Vision Workflows:** Profile 7 to 8.1 conversion, RPU/HDR10+ sidecar extraction and injection, streaming in-RAM pipe nodes (`ffmpeg | dovi_tool/hdr10plus_tool`), and hardware auto-crop.
- **Smart MP4/MOV Remux:** Direct single-pass FFmpeg remux for non-Dolby-Vision MP4/MOV outputs (preserving MPEG-TS PTS/DTS/sync tables on Open-GOP 8K/4K HEVC streams) with automatic `MP4Box` routing for Dolby Vision (`dvcC`/`dvvC`).
- **First-Class Chapters Track:** Embedded and standalone (XML/OGM) chapters are inspected, previewed, copied, delayed, or dropped just like video, audio, and subtitle tracks.
- **Desktop UX (v1.0.0):**
  - Native Windows taskbar progress bar during active jobs.
  - Persistent window position, size, and maximized state (multi-monitor aware).
  - Visual theme selector: **System (default)**, **Dark**, or **Light**.
  - 8 UI languages (`en`, `it`, `es`, `fr`, `pt`, `de`, `ru`, `zh`).
  - Non-admin per-user installation (`%LocalAppData%\Programs\NexusMuxer`) and admin system-wide installation (`%ProgramFiles%\NexusMuxer`).

---

## Repository Structure

| Path | Description |
| :--- | :--- |
| `crates/nexusmuxer-protocol` | Shared IPC protocol v1.5.0 structs & JSON Schema export |
| `crates/nexusmuxer-win32` | Native Windows primitives (Job Objects, Mutex, Named Pipe ACL, disk space) |
| `crates/nexusmuxer-adapters` | Adapters for `ffprobe`, `MediaInfo`, `mkvmerge -J`, and GPU auto-crop |
| `crates/nexusmuxer-core` | Inspector, Validator, Planner, DAG executor, Presets, Batch, and Queue |
| `crates/nexusmuxer-daemon` | `nexusmuxer.exe` / `nexmux.exe` CLI and Named Pipe IPC server |
| `gui/` | Tauri v2 + React/TypeScript desktop application |
| `packaging/` | Inno Setup 6 script, SignPath XML configs, and third-party license notices |
| `schemas/` | 16 generated JSON Schemas for IPC protocol v1.5.0 |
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

## Code Signing

Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).

Official public releases are built and signed transparently on GitHub-hosted runners via `.github/workflows/release.yml`. See:

- [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) — Official signing scope, roles, MFA policy, and verification steps.
- [docs/SIGNPATH_SETUP.md](docs/SIGNPATH_SETUP.md) — Maintainer onboarding checklist for GitHub Actions + SignPath Foundation.
- [packaging/certs/README.md](packaging/certs/README.md) — Notes on optional local development signing vs. public production signing.

---

## Licenses & Third-Party Notices

NexusMuxer's own source code is dual-licensed under either:

- **MIT License** ([LICENSE-MIT](LICENSE-MIT))
- **Apache License, Version 2.0** ([LICENSE-APACHE](LICENSE-APACHE))

at your option.

External command-line tools bundled inside the isolated `tools/` directory of official release archives remain unmodified and are governed by their respective upstream licenses (including GPLv2, GPLv3, LGPLv2.1, Apache-2.0, MIT, and BSD-2-Clause). See [packaging/THIRD_PARTY_NOTICES.md](packaging/THIRD_PARTY_NOTICES.md) and `packaging/licenses/` for full license texts and source code links.

---

## Trademark Disclaimer

NexusMuxer is an independent open-source project and is not affiliated with, endorsed by, or sponsored by Dolby Laboratories, LG Electronics, Sonos, Google/YouTube, NVIDIA, Intel, AMD, Microsoft, or any upstream tool maintainer. Brand and format names are used strictly in a descriptive technical context to denote compatibility.
