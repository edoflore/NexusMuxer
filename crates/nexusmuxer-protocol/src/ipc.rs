use crate::events::{JobEvent, NodeTelemetry};
use crate::hardware::{AutoCropResult, HardwareCapabilities};
use crate::hdr::{
    DvFelAnalysis, DynamicHdrPlotExportResult, DynamicHdrPlotKind, DynamicHdrStats, RpuEditResult,
    RpuStudioEditSpec,
};
use crate::job::{
    CleanupPolicy, DagPlan, DvConvertTargetProfile, FelBakeEncoderBackend, Hdr10PlusPeakSource,
    JobSpec, MkvHeaderPatchResult, MkvHeaderPatchSpec, Mp4DvMuxerMode, OcrEngineKind,
    TargetAudioCodec, TargetSubtitleFormat, TargetVideoCodec, TrackAutoNamerConfig,
    ValidationReport, VideoEncoderBackend,
};
use crate::media::{ContainerFormat, MediaGraph};
use crate::toolchain::ToolchainStatus;
#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// NDJSON request sent by the GUI (or a CLI client) to the `nexusmuxer serve` daemon
/// over the Named Pipe `\\.\pipe\nexusmuxer-ipc` or `--stdio`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct IpcRequest {
    /// Unique request identifier (echoed in the corresponding response).
    pub id: String,
    #[serde(flatten)]
    pub method: IpcMethod,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum IpcMethod {
    /// Daemon health check and protocol version.
    Ping,
    /// Full external toolchain status (`nexmux doctor`).
    GetToolchain,
    /// GPU hardware detection (NVIDIA CUDA/NVENC, Intel QSV, AMD AMF/VCN, D3D11VA), served from cache when available.
    GetHardware,
    /// Forces a live re-probe of GPU hardware capabilities and updates the in-memory and disk cache.
    RefreshHardware,
    /// Unified MediaGraph analysis of a container or standalone component.
    Probe { path: PathBuf },
    /// Black-bar auto-crop accelerated via GPU hardware decoding (CUDA/D3D11VA/QSV) or CPU fallback.
    CropDetect {
        path: PathBuf,
        #[serde(default)]
        prefer_cuda: Option<bool>,
        #[serde(default)]
        prefer_hwaccel: Option<bool>,
    },
    /// Detects whether a Dolby Vision Profile 7 stream contains complex FEL data requiring baking (VID-01).
    InspectDvFel {
        path: PathBuf,
        #[serde(default)]
        deep_scan: bool,
        #[serde(default)]
        pixel_verify: bool,
    },
    /// Extracts L1/L2/L8 Dolby Vision RPU and/or HDR10+ dynamic metadata charts and static/fake DV diagnostics (VID-02).
    InspectDynamicHdrStats {
        path: PathBuf,
        #[serde(default)]
        max_points: Option<usize>,
    },
    /// Edits Dolby Vision RPU metadata via `dovi_tool editor` with atomic commit and before/after summary (VID-02).
    EditRpuMetadata {
        spec: RpuStudioEditSpec,
    },
    /// Exports a high-resolution PNG chart for Dolby Vision L1/L2/L8 or HDR10+ dynamic metadata (VID-02).
    ExportDynamicHdrPlot {
        input_path: PathBuf,
        output_path: PathBuf,
        plot_kind: DynamicHdrPlotKind,
        #[serde(default)]
        target_nits: Option<u32>,
    },
    /// Aborts an active long-running analysis request (e.g. `inspect_dynamic_hdr_stats`).
    /// If `request_id` is `None`, signals cancellation to all active analysis operations.
    CancelAnalysis {
        #[serde(default)]
        request_id: Option<String>,
    },
    /// Lists all available Smart Presets (built-in + user-saved custom presets).
    ListPresets,
    /// Retrieves the editable definition of a custom preset saved in `%AppData%\NexusMuxer\presets`.
    GetCustomPreset { preset_id: String },
    /// Creates or updates a persistent custom user preset on disk.
    SaveCustomPreset { preset: CustomPresetSpec },
    /// Deletes a custom user preset (rejects deletion of built-in presets).
    DeleteCustomPreset { preset_id: String },
    /// Applies a Smart Preset (built-in or custom) to one or more inputs, generating a `JobSpec`.
    ApplyPreset {
        preset_id: String,
        inputs: Vec<PathBuf>,
        output_path: PathBuf,
        #[serde(default)]
        preferred_languages: Option<Vec<String>>,
        #[serde(default)]
        scratch_dir: Option<PathBuf>,
        #[serde(default)]
        cleanup_policy: Option<CleanupPolicy>,
    },
    /// Scans a folder (e.g. a TV series season) and previews batch files and outputs.
    ScanBatch {
        input_dir: PathBuf,
        output_dir: PathBuf,
        preset_id: String,
        #[serde(default)]
        recursive: bool,
        #[serde(default)]
        extensions: Option<Vec<String>>,
    },
    /// Applies a Smart Preset to all discovered files in a folder and queues them in the JobManager.
    SubmitBatch {
        input_dir: PathBuf,
        output_dir: PathBuf,
        preset_id: String,
        #[serde(default)]
        recursive: bool,
        #[serde(default)]
        extensions: Option<Vec<String>>,
        #[serde(default)]
        preferred_languages: Option<Vec<String>>,
        #[serde(default)]
        scratch_dir: Option<PathBuf>,
        #[serde(default)]
        cleanup_policy: Option<CleanupPolicy>,
        #[serde(default)]
        max_parallel_cpu: Option<usize>,
        #[serde(default)]
        max_parallel_gpu: Option<usize>,
        #[serde(default)]
        enable_streaming_pipe: Option<bool>,
        #[serde(default)]
        auto_name_tracks: Option<TrackAutoNamerConfig>,
        #[serde(default)]
        normalize_bcp47: bool,
    },
    /// Applies an instant in-place EBML header patch to an MKV/WebM file via `mkvpropedit`.
    PatchMkvHeaders { spec: MkvHeaderPatchSpec },
    /// Reverts a previous in-place MKV header patch from a saved metadata snapshot.
    RevertMkvHeaderPatch { snapshot_id: String },
    /// Pre-flight validation without spawning child processes.
    ValidateJob {
        spec: JobSpec,
        #[serde(default)]
        enable_streaming_pipe: Option<bool>,
    },
    /// Dry-run DAG planning without writing files to disk.
    PlanJob {
        spec: JobSpec,
        #[serde(default)]
        run_auto_crop: bool,
        #[serde(default)]
        enable_streaming_pipe: Option<bool>,
    },
    /// Queues and runs a job in the background; events stream as `IpcMessage::Event`.
    SubmitJob {
        spec: JobSpec,
        #[serde(default)]
        max_parallel_cpu: Option<usize>,
        #[serde(default)]
        max_parallel_gpu: Option<usize>,
        #[serde(default)]
        enable_streaming_pipe: Option<bool>,
        /// If true, forces immediate parallel start, bypassing the `max_concurrent_jobs` queue limit.
        #[serde(default)]
        start_immediately: bool,
    },
    /// Forces an immediate parallel start for a job currently waiting (`Queued`).
    ForceStartJob { job_id: String },
    /// Cancels a queued or running job (immediate termination via Win32 Job Object).
    CancelJob { job_id: String },
    /// Current status of a single job.
    GetJobStatus { job_id: String },
    /// List of all managed jobs (active, queued, and recent history).
    ListJobs,
    /// Removes all completed, failed, or cancelled jobs from queue history,
    /// keeping any queued or running jobs intact.
    ClearFinishedJobs,
    /// Resolves a candidate output file or directory path against existing filesystem entries
    /// and active queued/running jobs, appending `_2`, `_3`, ... on collision.
    ResolveOutputPath {
        path: PathBuf,
        #[serde(default)]
        is_directory: bool,
    },
}

/// NDJSON message emitted by the daemon to the GUI: either a response to a request,
/// a job progress/log event, or a live progress event for long-running analysis tools.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IpcMessage {
    Response {
        id: String,
        result: IpcResult,
    },
    Error {
        id: String,
        code: i32,
        message: String,
        #[serde(default)]
        details: Option<Value>,
    },
    Event {
        event: JobEvent,
    },
    AnalysisProgress {
        progress: AnalysisProgressEvent,
    },
}

/// Real-time progress update emitted while long-running inspection or RPU editing requests run
/// (e.g. `inspect_dv_fel`, `inspect_dynamic_hdr_stats`, `edit_rpu_metadata`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AnalysisProgressEvent {
    /// Matches the `IpcRequest.id` of the active operation.
    pub request_id: String,
    /// Operation identifier (`inspect_dv_fel`, `inspect_dynamic_hdr_stats`, `edit_rpu_metadata`).
    pub operation: String,
    /// Current phase (`probing`, `extracting_rpu`, `sampling`, `parsing_rpu`, `extracting_hdr10plus`, `pixel_verify`, `editing_rpu`).
    pub stage: String,
    /// Human-readable status text in English.
    pub message: String,
    /// Optional completion percentage in `[0.0, 100.0]`; `None` indicates an indeterminate phase.
    #[serde(default)]
    pub percent: Option<f32>,
    /// Optional stream read throughput in MB/s.
    #[serde(default)]
    pub throughput_mb_s: Option<f32>,
    /// Optional estimated time remaining in seconds.
    #[serde(default)]
    pub eta_seconds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcResult {
    Pong {
        protocol_version: String,
        daemon_version: String,
        pipe_name: String,
    },
    Toolchain(ToolchainStatus),
    Hardware(HardwareCapabilities),
    MediaGraph(MediaGraph),
    AutoCrop(AutoCropResult),
    DvFelAnalysis(DvFelAnalysis),
    DynamicHdrStats(DynamicHdrStats),
    RpuEdited(RpuEditResult),
    DynamicHdrPlotExported(DynamicHdrPlotExportResult),
    AnalysisCancelled {
        cancelled: bool,
    },
    Presets(Vec<PresetInfo>),
    CustomPreset(Option<CustomPresetSpec>),
    CustomPresetSaved(PresetInfo),
    CustomPresetDeleted {
        preset_id: String,
        deleted: bool,
    },
    PresetApplied(PresetApplyResult),
    BatchScanned(BatchScanResult),
    BatchSubmitted(BatchSubmitResult),
    Validation(ValidationReport),
    Plan(DagPlan),
    JobSubmitted(JobSummary),
    JobForceStarted {
        job_id: String,
        started: bool,
    },
    JobCancelled {
        job_id: String,
        cancelled: bool,
    },
    JobStatus(Option<JobSummary>),
    JobsList(Vec<JobSummary>),
    JobsCleared {
        removed_count: usize,
    },
    OutputPathResolved {
        original_path: PathBuf,
        resolved_path: PathBuf,
        renamed: bool,
    },
    MkvHeadersPatched(MkvHeaderPatchResult),
}

/// Summary descriptor of a Rule Engine Smart Preset (built-in or custom user preset).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct PresetInfo {
    pub id: String,
    pub name: String,
    pub category: PresetCategory,
    pub description: String,
    pub target_hint: String,
    pub requires_gpu: bool,
    pub is_demux: bool,
    #[serde(default)]
    pub is_custom: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PresetCategory {
    SmartTv,
    WebUpload,
    Universal,
    GpuEncode,
    AudioOnly,
    Demux,
    Custom,
}

/// Declarative definition of a custom Smart Preset saved by the user
/// in `%AppData%\NexusMuxer\presets\<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CustomPresetSpec {
    /// Unique lowercase identifier (allowed characters: `a-z`, `0-9`, `_`, `-`).
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub target_hint: String,
    /// Final container in Mux mode (e.g. `matroska`, `mp4`, `mpeg_ts`); ignored if `is_demux: true`.
    #[serde(default)]
    pub target_container: Option<ContainerFormat>,
    /// If true, generates a `JobOutputMode::Demux` targeting the output directory.
    #[serde(default)]
    pub is_demux: bool,
    /// Default languages for this preset (used when the request does not specify others).
    #[serde(default)]
    pub preferred_languages: Vec<String>,
    pub video_rule: CustomVideoRule,
    pub audio_rule: CustomAudioRule,
    pub subtitle_rule: CustomSubtitleRule,
    #[serde(default = "default_true")]
    pub keep_chapters: bool,
    #[serde(default)]
    pub keep_attachments: bool,
    #[serde(default = "default_true")]
    pub drop_commentary: bool,
    #[serde(default = "default_true")]
    pub verify_output: bool,
    /// When `is_demux` is true, extract Dolby Vision RPU sidecar (.bin) from video tracks.
    #[serde(default)]
    pub demux_extract_rpu: bool,
    /// When `is_demux` is true, extract Dolby Vision Base Layer (BL.hevc) from video tracks.
    #[serde(default)]
    pub demux_extract_bl: bool,
    /// When `is_demux` is true, extract Dolby Vision Enhancement Layer (EL.hevc) from Profile 7 video tracks.
    #[serde(default)]
    pub demux_extract_el: bool,
    /// When `is_demux` is true, extract HDR10+ dynamic metadata (.json) from video tracks.
    #[serde(default)]
    pub demux_extract_hdr10_plus: bool,
    /// When `true` and targeting MP4/MOV, FFmpeg appends `-movflags +faststart` (2nd pass).
    #[serde(default)]
    pub mp4_faststart: bool,
    /// Selects `Mp4Box` (default) vs `FfmpegFastRemux` when outputting Dolby Vision to `.mp4`.
    #[serde(default)]
    pub mp4_dv_muxer: Mp4DvMuxerMode,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "dv_rule", rename_all = "snake_case")]
pub enum CustomDvRule {
    #[default]
    Keep,
    Strip,
    ConvertProfile {
        #[serde(default)]
        target_profile: DvConvertTargetProfile,
        #[serde(default = "default_true")]
        crop_rpu: bool,
    },
    BakeDv7FelTo81 {
        #[serde(default)]
        backend: Option<FelBakeEncoderBackend>,
        #[serde(default = "default_qvbr_20")]
        quality: f32,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default = "default_true")]
        auto_crop: bool,
        #[serde(default = "default_true")]
        use_vs_resizer: bool,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "hdr10p_rule", rename_all = "snake_case")]
pub enum CustomHdr10PlusRule {
    #[default]
    Keep,
    Strip,
    ConvertToDv81 {
        #[serde(default)]
        peak_source: Hdr10PlusPeakSource,
        #[serde(default)]
        drop_hdr10_plus_after: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum CustomVideoRule {
    Copy,
    Drop,
    AdvancedHdr {
        #[serde(default)]
        dolby_vision: CustomDvRule,
        #[serde(default)]
        hdr10_plus: CustomHdr10PlusRule,
    },
    ConvertDv7To81 {
        #[serde(default = "default_true")]
        crop_rpu: bool,
    },
    /// Bakes Dolby Vision Profile 7 FEL -> Profile 8.1 when complex FEL is detected; falls back to lossless conversion for MEL.
    BakeDv7FelTo81 {
        #[serde(default)]
        backend: Option<FelBakeEncoderBackend>,
        #[serde(default = "default_qvbr_20")]
        quality: f32,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default = "default_true")]
        auto_crop: bool,
        #[serde(default = "default_true")]
        use_vs_resizer: bool,
    },
    StripDvToHdr10,
    StripHdr10Plus,
    ConvertHdr10PlusToDv81,
    TranscodeNvEncC {
        codec: TargetVideoCodec,
        #[serde(default = "default_bit_depth_10")]
        bit_depth: u8,
        #[serde(default = "default_qvbr_20")]
        qvbr: f32,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default = "default_true")]
        preserve_dynamic_hdr: bool,
        #[serde(default = "default_true")]
        auto_crop: bool,
    },
    /// Vendor-agnostic GPU transcode rule (supports NVIDIA NVEncC, Intel QSVEncC, AMD VCEEncC, and FFmpeg).
    TranscodeGpu {
        /// None = auto-select best detected GPU encoder (NVEncC / QSVEncC / VCEEncC).
        #[serde(default)]
        backend: Option<VideoEncoderBackend>,
        codec: TargetVideoCodec,
        #[serde(default = "default_bit_depth_10")]
        bit_depth: u8,
        #[serde(default = "default_qvbr_20")]
        quality: f32,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default = "default_true")]
        preserve_dynamic_hdr: bool,
        #[serde(default = "default_true")]
        auto_crop: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum CustomAudioRule {
    CopyAll,
    KeepPreferredCopyOnly,
    KeepPreferredConvertDts {
        target_codec: TargetAudioCodec,
        #[serde(default)]
        bitrate_kbps: Option<u32>,
    },
    KeepPreferredConvertAll {
        target_codec: TargetAudioCodec,
        #[serde(default)]
        bitrate_kbps: Option<u32>,
    },
    DropAll,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum CustomSubtitleRule {
    CopyAll,
    KeepPreferredCopyAll,
    KeepPreferredTextOnly,
    KeepPreferredOcrGraphical {
        target_format: TargetSubtitleFormat,
        #[serde(default = "default_true")]
        fix_common_errors: bool,
        #[serde(default)]
        engine: OcrEngineKind,
    },
    DropAll,
}

fn default_true() -> bool {
    true
}

fn default_bit_depth_10() -> u8 {
    10
}

fn default_qvbr_20() -> f32 {
    20.0
}

/// Result of applying a Smart Preset to actual media files.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct PresetApplyResult {
    pub preset_id: String,
    pub job_spec: JobSpec,
    /// Human-readable explanation of per-track decisions (useful in the GUI).
    pub decisions: Vec<String>,
    pub warnings: Vec<String>,
}

/// Result of scanning a folder in batch mode before queueing jobs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BatchScanResult {
    pub input_dir: PathBuf,
    pub output_dir: PathBuf,
    pub preset_id: String,
    pub recursive: bool,
    pub total_size_bytes: u64,
    pub items: Vec<BatchFileEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BatchFileEntry {
    pub input_path: PathBuf,
    pub relative_path: PathBuf,
    pub file_size_bytes: u64,
    pub suggested_output_path: PathBuf,
}

/// Result of submitting a folder batch to the JobManager.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BatchSubmitResult {
    pub preset_id: String,
    pub submitted_jobs: Vec<JobSummary>,
    pub skipped_files: Vec<BatchSkippedFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BatchSkippedFile {
    pub input_path: PathBuf,
    pub reason: String,
}

/// Summary state of a job in the daemon-managed queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct JobSummary {
    pub job_id: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub status: JobQueueStatus,
    pub total_nodes: usize,
    pub completed_nodes: usize,
    pub progress_percent: f32,
    pub current_node: Option<String>,
    pub output_path: Option<PathBuf>,
    pub error: Option<String>,
    pub created_at_unix_ms: u64,
    #[serde(default)]
    pub started_at_unix_ms: Option<u64>,
    pub finished_at_unix_ms: Option<u64>,
    #[serde(default)]
    pub elapsed_ms: Option<u64>,
    #[serde(default)]
    pub eta_seconds: Option<u64>,
    #[serde(default)]
    pub throughput_mb_s: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_node_percent: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<NodeTelemetry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum JobQueueStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_request_and_message_serde_roundtrip() {
        let ping = IpcRequest {
            id: "req-1".into(),
            method: IpcMethod::Ping,
        };
        let ping_json = serde_json::to_string(&ping).unwrap();
        let parsed: IpcRequest = serde_json::from_str(&ping_json).unwrap();
        assert_eq!(parsed.id, "req-1");
        assert!(matches!(parsed.method, IpcMethod::Ping));

        let batch = IpcRequest {
            id: "req-batch".into(),
            method: IpcMethod::ScanBatch {
                input_dir: PathBuf::from("D:\\Series\\S01"),
                output_dir: PathBuf::from("D:\\Out\\S01"),
                preset_id: "universal_mp4_dv".into(),
                recursive: true,
                extensions: Some(vec!["mkv".into()]),
            },
        };
        let batch_json = serde_json::to_string(&batch).unwrap();
        let parsed_b: IpcRequest = serde_json::from_str(&batch_json).unwrap();
        assert!(matches!(parsed_b.method, IpcMethod::ScanBatch { .. }));

        let custom = CustomPresetSpec {
            id: "my_custom_tv".into(),
            name: "My Custom TV".into(),
            description: "Personal profile".into(),
            target_hint: "MKV".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["ita".into(), "eng".into()],
            video_rule: CustomVideoRule::ConvertDv7To81 { crop_rpu: true },
            audio_rule: CustomAudioRule::KeepPreferredConvertDts {
                target_codec: TargetAudioCodec::Eac3,
                bitrate_kbps: Some(1536),
            },
            subtitle_rule: CustomSubtitleRule::KeepPreferredTextOnly,
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: true,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        let c_json = serde_json::to_string(&custom).unwrap();
        let parsed_c: CustomPresetSpec = serde_json::from_str(&c_json).unwrap();
        assert_eq!(parsed_c.id, "my_custom_tv");

        let msg = IpcMessage::Response {
            id: "req-1".into(),
            result: IpcResult::Pong {
                protocol_version: "1.13.0".into(),
                daemon_version: "1.7.0".into(),
                pipe_name: r"\\.\pipe\nexusmuxer-ipc".into(),
            },
        };
        let msg_json = serde_json::to_string(&msg).unwrap();
        let _: IpcMessage = serde_json::from_str(&msg_json).unwrap();

        let resolve_req = IpcRequest {
            id: "req-resolve".into(),
            method: IpcMethod::ResolveOutputPath {
                path: PathBuf::from(r"D:\Video\movie_muxed.mkv"),
                is_directory: false,
            },
        };
        let resolve_req_json = serde_json::to_string(&resolve_req).unwrap();
        let parsed_resolve_req: IpcRequest = serde_json::from_str(&resolve_req_json).unwrap();
        assert!(matches!(
            parsed_resolve_req.method,
            IpcMethod::ResolveOutputPath {
                is_directory: false,
                ..
            }
        ));

        let resolve_resp = IpcMessage::Response {
            id: "req-resolve".into(),
            result: IpcResult::OutputPathResolved {
                original_path: PathBuf::from(r"D:\Video\movie_muxed.mkv"),
                resolved_path: PathBuf::from(r"D:\Video\movie_muxed_2.mkv"),
                renamed: true,
            },
        };
        let resolve_resp_json = serde_json::to_string(&resolve_resp).unwrap();
        let parsed_resolve_resp: IpcMessage = serde_json::from_str(&resolve_resp_json).unwrap();
        assert!(matches!(
            parsed_resolve_resp,
            IpcMessage::Response {
                result: IpcResult::OutputPathResolved { renamed: true, .. },
                ..
            }
        ));

        let gpu_custom = CustomPresetSpec {
            id: "my_gpu_auto".into(),
            name: "My GPU Auto".into(),
            description: "Vendor-agnostic GPU preset".into(),
            target_hint: "MKV".into(),
            target_container: Some(ContainerFormat::Matroska),
            is_demux: false,
            preferred_languages: vec!["eng".into()],
            video_rule: CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::QsvEncC),
                codec: TargetVideoCodec::Hevc,
                bit_depth: 10,
                quality: 20.0,
                preset: None,
                preserve_dynamic_hdr: true,
                auto_crop: true,
            },
            audio_rule: CustomAudioRule::CopyAll,
            subtitle_rule: CustomSubtitleRule::CopyAll,
            keep_chapters: true,
            keep_attachments: false,
            drop_commentary: false,
            verify_output: true,
            demux_extract_rpu: false,
            demux_extract_bl: false,
            demux_extract_el: false,
            demux_extract_hdr10_plus: false,
            mp4_faststart: false,
            mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
        };
        let gpu_json = serde_json::to_string(&gpu_custom).unwrap();
        let parsed_gpu: CustomPresetSpec = serde_json::from_str(&gpu_json).unwrap();
        assert!(matches!(
            parsed_gpu.video_rule,
            CustomVideoRule::TranscodeGpu {
                backend: Some(VideoEncoderBackend::QsvEncC),
                ..
            }
        ));

        // Backward-compatible defaults for missing mp4_faststart / mp4_dv_muxer fields
        let legacy_mux_json = r#"{
            "mode": "mux",
            "output_path": "D:\\Video\\out.mp4",
            "target_container": "mp4",
            "title": null,
            "keep_chapters": true,
            "keep_attachments": false,
            "external_chapters_input": null
        }"#;
        let legacy_mux: crate::job::JobOutputMode = serde_json::from_str(legacy_mux_json).unwrap();
        assert!(matches!(
            legacy_mux,
            crate::job::JobOutputMode::Mux {
                mp4_faststart: false,
                mp4_dv_muxer: Mp4DvMuxerMode::Mp4Box,
                ..
            }
        ));

        // Explicit mp4_faststart / mp4_dv_muxer roundtrip
        let fast_mux = crate::job::JobOutputMode::Mux {
            output_path: PathBuf::from(r"D:\Video\fast.mp4"),
            target_container: ContainerFormat::Mp4,
            title: None,
            keep_chapters: true,
            keep_attachments: false,
            external_chapters_input: None,
            mp4_faststart: true,
            mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
        };
        let fast_json = serde_json::to_string(&fast_mux).unwrap();
        let parsed_fast: crate::job::JobOutputMode = serde_json::from_str(&fast_json).unwrap();
        assert!(matches!(
            parsed_fast,
            crate::job::JobOutputMode::Mux {
                mp4_faststart: true,
                mp4_dv_muxer: Mp4DvMuxerMode::FfmpegFastRemux,
                ..
            }
        ));
    }

    #[cfg(feature = "schema")]
    #[test]
    fn ipc_schemas_generate_cleanly() {
        use schemars::schema_for;
        let _ = serde_json::to_string(&schema_for!(IpcRequest)).unwrap();
        let _ = serde_json::to_string(&schema_for!(IpcMessage)).unwrap();
        let _ = serde_json::to_string(&schema_for!(PresetInfo)).unwrap();
        let _ = serde_json::to_string(&schema_for!(CustomPresetSpec)).unwrap();
        let _ = serde_json::to_string(&schema_for!(BatchScanResult)).unwrap();
        let _ = serde_json::to_string(&schema_for!(BatchSubmitResult)).unwrap();
        let _ = serde_json::to_string(&schema_for!(JobSummary)).unwrap();
        let _ = serde_json::to_string(&schema_for!(DvFelAnalysis)).unwrap();
        let _ = serde_json::to_string(&schema_for!(DynamicHdrStats)).unwrap();
        let _ = serde_json::to_string(&schema_for!(RpuEditResult)).unwrap();
        let _ = serde_json::to_string(&schema_for!(DynamicHdrPlotExportResult)).unwrap();
    }

    #[test]
    fn vid01_vid02_ipc_roundtrip() {
        let fel_req = IpcRequest {
            id: "req-fel".into(),
            method: IpcMethod::InspectDvFel {
                path: PathBuf::from(r"D:\Movies\sample.mkv"),
                deep_scan: true,
                pixel_verify: false,
            },
        };
        let fel_json = serde_json::to_string(&fel_req).unwrap();
        let parsed: IpcRequest = serde_json::from_str(&fel_json).unwrap();
        assert!(matches!(
            parsed.method,
            IpcMethod::InspectDvFel {
                deep_scan: true,
                pixel_verify: false,
                ..
            }
        ));

        let bake_rule = CustomVideoRule::BakeDv7FelTo81 {
            backend: Some(FelBakeEncoderBackend::NvEncC),
            quality: 18.0,
            preset: Some("P6".into()),
            auto_crop: true,
            use_vs_resizer: true,
        };
        let rule_json = serde_json::to_string(&bake_rule).unwrap();
        let parsed_rule: CustomVideoRule = serde_json::from_str(&rule_json).unwrap();
        assert!(matches!(
            parsed_rule,
            CustomVideoRule::BakeDv7FelTo81 {
                backend: Some(FelBakeEncoderBackend::NvEncC),
                ..
            }
        ));
    }

    #[test]
    fn advanced_hdr_and_demux_sidecars_roundtrip() {
        use crate::job::{
            DemuxSidecarKind, DemuxSidecarSpec, DvProcessingMode, Hdr10PlusProcessingMode,
            HdrProcessingOp,
        };

        let op = HdrProcessingOp::Advanced {
            dolby_vision: DvProcessingMode::ConvertProfile {
                target_profile: DvConvertTargetProfile::Profile81PreserveMapping,
                crop_rpu: true,
                explicit_crop: None,
            },
            hdr10_plus: Hdr10PlusProcessingMode::Strip,
        };
        let op_json = serde_json::to_string(&op).unwrap();
        let parsed_op: HdrProcessingOp = serde_json::from_str(&op_json).unwrap();
        let (dv, h10p) = parsed_op.to_advanced_pair().expect("advanced pair");
        assert!(matches!(
            dv,
            DvProcessingMode::ConvertProfile {
                target_profile: DvConvertTargetProfile::Profile81PreserveMapping,
                crop_rpu: true,
                ..
            }
        ));
        assert!(matches!(h10p, Hdr10PlusProcessingMode::Strip));

        let sidecar = DemuxSidecarSpec {
            source_input_index: 0,
            source_track_index: 0,
            kind: DemuxSidecarKind::DolbyVisionRpu {
                convert_to_81: true,
                crop_rpu: true,
            },
            filename_override: Some("custom_rpu.bin".into()),
        };
        let sc_json = serde_json::to_string(&sidecar).unwrap();
        let parsed_sc: DemuxSidecarSpec = serde_json::from_str(&sc_json).unwrap();
        assert_eq!(parsed_sc, sidecar);

        let adv_rule = CustomVideoRule::AdvancedHdr {
            dolby_vision: CustomDvRule::Keep,
            hdr10_plus: CustomHdr10PlusRule::ConvertToDv81 {
                peak_source: Hdr10PlusPeakSource::MaxSclLuminance,
                drop_hdr10_plus_after: true,
            },
        };
        let rule_json = serde_json::to_string(&adv_rule).unwrap();
        let parsed_adv: CustomVideoRule = serde_json::from_str(&rule_json).unwrap();
        assert!(matches!(
            parsed_adv,
            CustomVideoRule::AdvancedHdr {
                dolby_vision: CustomDvRule::Keep,
                hdr10_plus: CustomHdr10PlusRule::ConvertToDv81 {
                    peak_source: Hdr10PlusPeakSource::MaxSclLuminance,
                    drop_hdr10_plus_after: true,
                },
            }
        ));
    }

    #[test]
    fn node_telemetry_and_graphical_subtitle_formats_roundtrip() {
        let ev = JobEvent::NodeProgress {
            job_id: "j1".into(),
            node_id: "n1".into(),
            percent: 42.5,
            throughput_mb_s: Some(18.5),
            eta_seconds: Some(120),
            telemetry: Some(NodeTelemetry {
                fps: Some(24.3),
                speed: Some(1.01),
                current_frame: Some(1024),
                total_frames: Some(2400),
                bitrate_kbps: Some(4200.5),
                output_size_bytes: Some(10_485_760),
                est_output_size_bytes: Some(24_672_000),
                processed_ms: Some(42_700),
                total_ms: Some(100_000),
                quality: Some(24.0),
            }),
        };
        let ev_json = serde_json::to_string(&ev).unwrap();
        let parsed_ev: JobEvent = serde_json::from_str(&ev_json).unwrap();
        assert!(matches!(
            parsed_ev,
            JobEvent::NodeProgress {
                telemetry: Some(ref t),
                ..
            } if t.fps == Some(24.3) && t.current_frame == Some(1024)
        ));

        for fmt in [
            TargetSubtitleFormat::Srt,
            TargetSubtitleFormat::Ass,
            TargetSubtitleFormat::WebVtt,
            TargetSubtitleFormat::Sup,
            TargetSubtitleFormat::VobSub,
        ] {
            let j = serde_json::to_string(&fmt).unwrap();
            let p: TargetSubtitleFormat = serde_json::from_str(&j).unwrap();
            assert_eq!(p, fmt);
        }
        assert!(TargetSubtitleFormat::Sup.is_graphical());
        assert!(TargetSubtitleFormat::VobSub.is_graphical());
        assert!(!TargetSubtitleFormat::Srt.is_graphical());
        assert!(!TargetSubtitleFormat::Ass.is_graphical());
        assert!(!TargetSubtitleFormat::WebVtt.is_graphical());
    }
}
