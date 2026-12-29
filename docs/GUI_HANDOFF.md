# NexusMuxer (NexMux) — Back-End <-> GUI Integration Guide

This document is the technical specification for developing and integrating the Windows x64
desktop GUI of **NexusMuxer** (**NexMux**) in `gui/` (Tauri v2 + React/TypeScript) with the
Rust back-end over the NDJSON IPC protocol, without needing to inspect the internal engine code.

---

## 1. Identity, Paths, and Daemon Lifecycle

- **Official Name:** NexusMuxer (short alias: NexMux)
- **Back-End Version:** `1.8.0` (see `Cargo.toml` for current release version)
- **IPC Protocol Version:** `1.14.0` (3-tier 100% local subtitle OCR replacing legacy nOCR: `OcrEngineKind` (`paddle_ocr` default, `tesseract`, `vision_llm`), `TesseractOcrParams`, `PaddleOcrParams`, `VisionLlmOcrParams`, `ToolKind::Tesseract`, and `auto_detect_assa_alignment` on `SubtitleOcrSpec`; instant in-place MKV header patching via `patch_mkv_headers` / `revert_mkv_header_patch` using `mkvpropedit`, Matroska v4 / RFC 9559 accessibility flags `TrackFlagsRfc9559`/`TrackFlagsOverride`, canonical BCP 47 `LanguageIETF` handling, template-based `TrackAutoNamerConfig` with `auto_name_tracks`/`normalize_bcp47` on `submit_batch`, first-class `TrackKind::Attachment` cover art & attachments, `ContainerFormat::AttachmentFile`, hardware-derived `cpu_logical_cores` and `max_supported_gpu_jobs` on `HardwareCapabilities`; live `NodeTelemetry` metrics and `active_node_percent` on `JobEvent::NodeProgress`/`JobSummary`, 5-format `TargetSubtitleFormat` including `Sup` and `VobSub`, `cleanup_policy` override on `apply_preset`/`submit_batch` with `AlwaysDelete` default and output-folder scratch fallback; `VideoEncoderBackend::FfmpegCpu` for high-quality CPU `x264`/`x265` transcoding with 10-bit HDR10 and DV 8.1/HDR10+ injection, optional `mp4_faststart` and `mp4_dv_muxer` on `JobOutputMode::Mux` / `CustomPresetSpec` for single-pass MP4/DV remux with automatic `MP4Box` fallback and `ffprobe` `dvcC`/`dvvC` verification, GPU transcode `target_fps`/`fps_mode`/`preserve_audio_pitch`, live `ffmpeg_nvenc_available`/`ffmpeg_nvenc_error` hardware probe, `cancel_analysis` for abortable HDR analyses, composable `HdrProcessingOp::Advanced` & `CustomVideoRule::AdvancedHdr`, independent `DemuxSidecarSpec` tracks in Demux mode, `resolve_output_path` collision suffixing, Complex FEL detection & Profile 7 → 8.1 FEL baking, dynamic HDR/RPU diagnostics with L1/L2/L8/HDR10+ charts, fake/static DV detector, RPU Metadata Studio, PNG chart export, live `AnalysisProgress` events; see `crates/nexusmuxer-protocol`)
- **Windows IPC Channel (Named Pipe):** `\\.\pipe\nexusmuxer-ipc`
- **IPC Fallback (embedding/debug):** `nexusmuxer.exe serve --stdio`
- **Win32 Session AppMutex:** `NexusMuxerAppMutex` (shared with Inno Setup `AppMutex`)
- **Standard Installation Directory:** `%LocalAppData%\Programs\NexusMuxer\` (per-user) or `%ProgramFiles%\NexusMuxer\` (system-wide)
  - `NexusMuxer-v<ver>.exe` (versioned desktop GUI executable)
  - `bin\nexusmuxer.exe` + NTFS hardlink `bin\nexmux.exe`
  - `tools\` (isolated open-source toolchain with subdirectories `ffmpeg\`, `gpac\`, `nvencc\`, `qsvencc\`, `vceencc\`, `subtitleedit\`)
  - `schemas\` (21 JSON Schema files exported by `nexmux export-schema`)
- **Persistent User Data (`%AppData%\NexusMuxer\`):**
  - `jobs_history.json` (job history and recent queue)
  - `presets\<preset_id>.json` (custom user-saved Smart Presets)
- **Temporary Scratch Directories:** `nexmux_job_<id>` (atomic `.part.<ext>` writes, `manifest.json` checkpoints)

### Recommended GUI Startup Flow
1. On GUI startup, attempt to connect to `\\.\pipe\nexusmuxer-ipc` and send `{"id":"1","method":"ping"}`.
2. If the pipe does not respond, spawn the daemon in the background with `CREATE_NO_WINDOW`:
   `bin\nexusmuxer.exe serve --max-parallel-cpu 2 --max-concurrent-jobs 1`
3. Wait 100–300 ms and retry `ping` until receiving `IpcResult::Pong` with a matching `protocol_version`.
4. When closing the GUI, if no jobs are active (or upon user confirmation), shut down the daemon; any external child processes are still terminated immediately via the Win32 Job Object (`KILL_ON_JOB_CLOSE`).

---

## 2. IPC Message Format (NDJSON)

Each message is a single JSON line terminated by `\n`. The connection is full-duplex:
in addition to responses (`kind: "response"` / `kind: "error"`), the daemon streams
broadcast events for all active jobs (`kind: "event"`).

### Example Requests (`IpcRequest`)
```json
{"id":"req-1","method":"ping"}
{"id":"req-2","method":"list_presets"}
{"id":"req-3","method":"scan_batch","params":{"input_dir":"D:\\Series\\S01","output_dir":"D:\\Out\\S01","preset_id":"universal_mp4_dv","recursive":true}}
{"id":"req-4","method":"submit_job","params":{"spec":{...},"enable_streaming_pipe":true}}
```

### Example Responses and Events (`IpcMessage`)
```json
{"kind":"response","id":"req-1","result":{"type":"pong","data":{"protocol_version":"1.14.0","daemon_version":"1.8.0","pipe_name":"\\\\.\\pipe\\nexusmuxer-ipc"}}}
{"kind":"event","event":{"event":"node_progress","job_id":"a1b2c3d4e5f6","node_id":"dv7_to_81_pipe_op0","percent":42.5,"throughput_mb_s":null,"eta_seconds":51}}
{"kind":"error","id":"req-9","code":-32007,"message":"Pre-flight validation failed","details":{"is_valid":false,"issues":[...]}}
```

---

## 3. Complete Catalog of IPC Methods

| Method (`method`) | Parameters (`params`) | Response (`result.type`) | Primary GUI Usage |
| :--- | :--- | :--- | :--- |
| `ping` | *(none)* | `pong` | Health check and protocol version verification |
| `get_toolchain` | *(none)* | `toolchain` | External toolchain diagnostics panel |
| `get_hardware` | *(none)* | `hardware` | Detected GPU adapters, VRAM, encode/decode capabilities (served from cache) |
| `refresh_hardware` | *(none)* | `hardware` | Force a live GPU re-probe and refresh in-memory and disk cache |
| `probe` | `path` | `media_graph` | Drag-and-drop analysis of containers and elementary streams |
| `crop_detect` | `path`, `prefer_cuda?`, `prefer_hwaccel?` | `auto_crop` | Hardware-accelerated black-bar detection |
| `inspect_dv_fel` | `path`, `deep_scan?`, `pixel_verify?` | `dv_fel_analysis` | Complex Dolby Vision Profile 7 FEL detection with optional VapourSynth pixel verification |
| `inspect_dynamic_hdr_stats` | `path`, `max_points?` | `dynamic_hdr_stats` | Dynamic Dolby Vision RPU (L1/L2/L8) and HDR10+ chart data and fake/static DV diagnostics |
| `cancel_analysis` | `request_id?` | `analysis_cancelled` | Abort an in-progress Dynamic HDR / RPU analysis and terminate child processes immediately |
| `edit_rpu_metadata` | `spec` (`RpuStudioEditSpec`) | `rpu_edited` | Atomic Dolby Vision RPU metadata edits (`dovi_tool editor`) with before/after summary |
| `export_dynamic_hdr_plot` | `input_path`, `output_path`, `plot_kind`, `target_nits?` | `dynamic_hdr_plot_exported` | High-resolution PNG chart export (reuses cached extracted RPU/HDR10+ artifacts) |
| `list_presets` | *(none)* | `presets` | Unified list of built-in + custom presets (`is_custom`) |
| `get_custom_preset` | `preset_id` | `custom_preset` | Load a user preset into the preset editor |
| `save_custom_preset` | `preset` (`CustomPresetSpec`) | `custom_preset_saved` | Save/update a user preset in `%AppData%\NexusMuxer\presets` |
| `delete_custom_preset` | `preset_id` | `custom_preset_deleted` | Delete a user preset (protects built-in presets) |
| `apply_preset` | `preset_id`, `inputs`, `output_path`, `preferred_languages?`, `scratch_dir?` | `preset_applied` | Generate `JobSpec` + `decisions[]` explanations (built-in or custom) |
| `scan_batch` | `input_dir`, `output_dir`, `preset_id`, `recursive?`, `extensions?` | `batch_scanned` | Folder/season preview with total size and suggested outputs |
| `submit_batch` | `input_dir`, `output_dir`, `preset_id`, `recursive?`, `extensions?`, `preferred_languages?`, `scratch_dir?`, `cleanup_policy?`, `max_parallel_cpu?`, `max_parallel_gpu?`, `enable_streaming_pipe?`, `auto_name_tracks?`, `normalize_bcp47?` | `batch_submitted` | Apply preset to all files in folder and enqueue them in `JobManager` |
| `patch_mkv_headers` | `spec` (`MkvHeaderPatchSpec`) | `mkv_headers_patched` | Apply instant in-place EBML header edits (`mkvpropedit`) without remuxing |
| `revert_mkv_header_patch` | `snapshot_id` | `mkv_headers_patched` | Restore EBML headers from a lightweight metadata undo snapshot |
| `validate_job` | `spec`, `enable_streaming_pipe?` | `validation` | Live pre-flight check: errors/warnings/fixes and scratch space estimate |
| `plan_job` | `spec`, `run_auto_crop?`, `enable_streaming_pipe?` | `plan` | Dry-run DAG graph preview (including `ffmpeg \| dovi_tool` pipes) |
| `submit_job` | `spec`, `max_parallel_cpu?`, `max_parallel_gpu?`, `enable_streaming_pipe?`, `start_immediately?` | `job_submitted` | Enqueue job in background and begin streaming `JobEvent`s |
| `force_start_job` | `job_id` | `job_force_started` | Force immediate parallel start for a queued job |
| `cancel_job` | `job_id` | `job_cancelled` | Immediate stop (closes Win32 Job Object, terminating child processes) |
| `get_job_status` | `job_id` | `job_status` | Status and aggregated progress of a single job |
| `list_jobs` | *(none)* | `jobs_list` | Active queue and persistent job history |
| `clear_finished_jobs` | *(none)* | `jobs_cleared` | Remove completed, failed, or cancelled jobs from history |
| `resolve_output_path` | `path`, `is_directory?` | `output_path_resolved` | Resolve candidate output path collisions by appending `_2`, `_3`, ... |

---

## 4. Architectural Highlights for the UI

1. **In-RAM Streaming Pipe (`enable_streaming_pipe: true` by default):**
   For single-pass conversions on container sources (`ConvertDv7To81` without custom L5 crop, `StripDolbyVisionToHdr10`, `StripHdr10Plus`, `ExtractRpuOnly`), the DAG executes `ffmpeg | dovi_tool` (or `hdr10plus_tool`) in memory with a 256 KiB buffer. This eliminates the intermediate raw `.hevc` file from scratch storage and provides continuous progress % + ETA from the very first second. In `DagNode` items, the `tool` field appears as `"ffmpeg.exe | dovi_tool.exe"`.
2. **Custom User Smart Presets (`CustomPresetSpec`):**
   The GUI exposes a visual custom preset editor mapped 1:1 onto `CustomPresetSpec` (`video_rule`, `audio_rule`, `subtitle_rule`, `target_container`, `is_demux`, `preferred_languages`). Custom presets appear in `list_presets` with `is_custom: true` and `category: "custom"`.
3. **Batch / Folder Mode (`scan_batch` -> `submit_batch`):**
   Recommended GUI workflow: the user picks input folder, output folder, preset, and recursive flag -> the GUI calls `scan_batch` and renders the preview table -> on clicking "Start Batch", it calls `submit_batch` and navigates to the Live Queue view.

---

## 5. Exported JSON Schemas (`schemas/`)

Automatically generated by `nexmux export-schema --out .\schemas` for TypeScript (Tauri/React), C# (WPF/WinUI 3), or other front-end code generation:

- `IpcRequest.schema.json` / `IpcMessage.schema.json`
- `MediaGraph.schema.json` / `JobSpec.schema.json` / `DagPlan.schema.json`
- `ValidationReport.schema.json` / `JobEvent.schema.json` / `JobSummary.schema.json`
- `ToolchainStatus.schema.json` / `HardwareCapabilities.schema.json` / `AutoCropResult.schema.json`
- `PresetInfo.schema.json` / `CustomPresetSpec.schema.json` / `PresetApplyResult.schema.json`
- `BatchScanResult.schema.json` / `BatchSubmitResult.schema.json`

---

## 6. Project Independence Notice

NexusMuxer is an independent open-source project dedicated to multimedia stream multiplexing and dynamic HDR metadata processing, and is not affiliated with any hardware vendor or platform provider.
