use crate::hardware::CropBox;
use crate::media::{ContainerFormat, MediaGraph, Rational};
#[cfg(feature = "schema")]
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Declarative specification sent by the GUI (or CLI) to the engine to plan
/// and execute a muxing, demuxing, or track-processing job.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct JobSpec {
    pub job_id: String,
    /// One or more source files: containers (.mkv, .mp4, .ts) and/or standalone components
    /// (.hevc, .ac3, .eac3, .wav, .srt, .sup, RPU.bin, hdr10plus.json, chapters.xml).
    pub inputs: Vec<PathBuf>,
    pub output: JobOutputMode,
    /// Optional scratch directory (uses the default from settings if None).
    pub scratch_dir: Option<PathBuf>,
    pub track_ops: Vec<TrackOperation>,
    pub cleanup_policy: CleanupPolicy,
    /// If true, runs an automatic MediaInfo verification on the final output file (Mux mode).
    pub verify_output: bool,
}

/// Selects the MP4 muxing engine when the output contains Dolby Vision video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Mp4DvMuxerMode {
    /// Maximum hardware/player compatibility via GPAC MP4Box (default).
    #[default]
    Mp4Box,
    /// Single-pass FFmpeg stream-copy remux (skips elementary demux and MP4Box temps; 3-5x faster).
    /// Eligible only for `.mp4` container-to-container `Copy` of single-layer DV Profile 5 or 8.x;
    /// automatically falls back to MP4Box for Profile 7, `.mov`, raw bitstreams, or processed/encoded video.
    FfmpegFastRemux,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum JobOutputMode {
    /// Packaging into a final container (.mkv, .mp4, .ts, .m2ts, .webm, .mov).
    Mux {
        output_path: PathBuf,
        target_container: ContainerFormat,
        title: Option<String>,
        keep_chapters: bool,
        keep_attachments: bool,
        /// Optional index into `inputs` for an external chapters file (.xml / .txt).
        external_chapters_input: Option<usize>,
        /// When `true`, FFmpeg MP4/MOV muxer appends `-movflags +faststart` (second pass
        /// relocating the `moov` atom to the start of the file for progressive HTTP streaming).
        /// Defaults to `false` for single-pass local playback speed.
        #[serde(default)]
        mp4_faststart: bool,
        /// Selects `Mp4Box` (default) vs `FfmpegFastRemux` when outputting Dolby Vision to `.mp4`.
        #[serde(default)]
        mp4_dv_muxer: Mp4DvMuxerMode,
    },
    /// Blu-ray structure export (BDMV folder or .iso image via tsMuxeR).
    Bluray {
        output_path: PathBuf,
        as_iso: bool,
    },
    /// Pure Demux mode: extracts the selected individual components into a folder
    /// (.hevc/.h264, raw or converted audio tracks, subtitles, chapters, RPU, HDR10+).
    Demux {
        output_dir: PathBuf,
        /// Optional filename prefix for extracted files (defaults to the first input's stem if None).
        filename_prefix: Option<String>,
        extract_chapters: bool,
        extract_attachments: bool,
        /// Legacy flag: extracts Dolby Vision RPU (.bin) if present in the video stream.
        #[serde(default)]
        extract_rpu: bool,
        /// Legacy flag: extracts HDR10+ dynamic metadata (.json) if present in the video stream.
        #[serde(default)]
        extract_hdr10_plus: bool,
        /// Per-track subordinate DV/HDR demux sidecars (independent of whether the parent video track is copied or dropped).
        #[serde(default)]
        sidecars: Vec<DemuxSidecarSpec>,
    },
    /// Instant in-place EBML header patch via `mkvpropedit` (zero remux, zero disk rewrite).
    PatchMkvInPlace {
        target_path: PathBuf,
        #[serde(default)]
        segment_title: Option<String>,
        #[serde(default)]
        clear_segment_title: bool,
        #[serde(default = "default_true_patch")]
        save_undo_snapshot: bool,
    },
}

fn default_true_patch() -> bool {
    true
}

/// Optional tri-state overrides for Matroska v4 / RFC 9559 track flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrackFlagsOverride {
    #[serde(default)]
    pub commentary: Option<bool>,
    #[serde(default)]
    pub hearing_impaired: Option<bool>,
    #[serde(default)]
    pub visual_impaired: Option<bool>,
    #[serde(default)]
    pub text_descriptions: Option<bool>,
    #[serde(default)]
    pub original: Option<bool>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl TrackFlagsOverride {
    pub fn is_empty(&self) -> bool {
        self.commentary.is_none()
            && self.hearing_impaired.is_none()
            && self.visual_impaired.is_none()
            && self.text_descriptions.is_none()
            && self.original.is_none()
            && self.enabled.is_none()
    }
}

/// Single track edit inside an in-place `mkvpropedit` header patch.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MkvPatchTrackEdit {
    /// Per-type 1-based `mkvpropedit` track selector (e.g. `"v1"`, `"a1"`, `"s2"`).
    pub selector: String,
    pub source_track_index: u32,
    #[serde(default)]
    pub set_title: Option<String>,
    #[serde(default)]
    pub clear_title: bool,
    #[serde(default)]
    pub set_language_ietf: Option<String>,
    #[serde(default)]
    pub set_default: Option<bool>,
    #[serde(default)]
    pub set_forced: Option<bool>,
    #[serde(default)]
    pub set_flags: TrackFlagsOverride,
}

/// External attachment or cover art to add in-place via `mkvpropedit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MkvPatchAttachmentAdd {
    pub file_path: PathBuf,
    pub name: String,
    #[serde(default)]
    pub mime_type: Option<String>,
}

/// Declarative specification for an instant in-place MKV header patch (`mkvpropedit`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MkvHeaderPatchSpec {
    pub target_path: PathBuf,
    #[serde(default)]
    pub segment_title: Option<String>,
    #[serde(default)]
    pub clear_segment_title: bool,
    #[serde(default)]
    pub track_edits: Vec<MkvPatchTrackEdit>,
    #[serde(default)]
    pub replace_chapters_file: Option<PathBuf>,
    #[serde(default)]
    pub delete_chapters: bool,
    #[serde(default)]
    pub delete_attachment_ids: Vec<u64>,
    #[serde(default)]
    pub add_attachments: Vec<MkvPatchAttachmentAdd>,
    #[serde(default = "default_true_patch")]
    pub save_undo_snapshot: bool,
}

/// Result returned by `patch_mkv_headers` / `revert_mkv_header_patch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MkvHeaderPatchResult {
    pub target_path: PathBuf,
    pub elapsed_ms: u64,
    pub changes_applied: usize,
    pub command_preview: Vec<String>,
    #[serde(default)]
    pub undo_snapshot_id: Option<String>,
    pub updated_graph: MediaGraph,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Template-based track auto-naming configuration shared by Workflow and Batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrackAutoNamerConfig {
    #[serde(default = "default_autonamer_style")]
    pub preset_style: String,
    #[serde(default = "default_autonamer_audio")]
    pub audio_template: String,
    #[serde(default = "default_autonamer_sub")]
    pub subtitle_template: String,
    #[serde(default = "default_autonamer_video")]
    pub video_template: String,
    #[serde(default = "default_true_patch")]
    pub apply_audio: bool,
    #[serde(default = "default_true_patch")]
    pub apply_subtitles: bool,
    #[serde(default)]
    pub apply_video: bool,
    #[serde(default)]
    pub only_unnamed: bool,
}

fn default_autonamer_style() -> String {
    "clean_studio".into()
}
fn default_autonamer_audio() -> String {
    "{lang} · {codec} {channels} {atmos} ({flags})".into()
}
fn default_autonamer_sub() -> String {
    "{lang} ({flags})".into()
}
fn default_autonamer_video() -> String {
    "{res} · {codec} · {hdr}".into()
}

impl Default for TrackAutoNamerConfig {
    fn default() -> Self {
        Self {
            preset_style: default_autonamer_style(),
            audio_template: default_autonamer_audio(),
            subtitle_template: default_autonamer_sub(),
            video_template: default_autonamer_video(),
            apply_audio: true,
            apply_subtitles: true,
            apply_video: false,
            only_unnamed: false,
        }
    }
}

/// Declarative sidecar extraction attached to a specific video track in Demux mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DemuxSidecarSpec {
    pub source_input_index: usize,
    pub source_track_index: u32,
    pub kind: DemuxSidecarKind,
    #[serde(default)]
    pub filename_override: Option<String>,
}

/// Subordinate DV / HDR metadata or layer extraction kind for Demux mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "sidecar", rename_all = "snake_case")]
pub enum DemuxSidecarKind {
    DolbyVisionRpu {
        #[serde(default)]
        convert_to_81: bool,
        #[serde(default)]
        crop_rpu: bool,
    },
    DolbyVisionBaseLayer,
    DolbyVisionEnhancementLayer,
    Hdr10PlusJson,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TrackOperation {
    pub source_input_index: usize,
    pub source_track_index: u32,
    pub action: TrackAction,
    pub override_language: Option<String>,
    pub override_title: Option<String>,
    pub set_default: Option<bool>,
    pub set_forced: Option<bool>,
    #[serde(default)]
    pub set_flags: TrackFlagsOverride,
    pub delay_ms_override: Option<i64>,
    /// Primarily useful when muxing raw video bitstreams (.hevc/.h264) without timestamps.
    pub frame_rate_override: Option<Rational>,
    /// Custom filename for this individual track in Demux mode.
    pub demux_filename_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum TrackAction {
    /// In Mux: bit-exact copy. In Demux: extracts the original elementary stream to disk.
    Copy,
    /// Excludes the track from the output.
    Drop,
    /// Dolby Vision / HDR10+ metadata processing without video re-encoding.
    ProcessHdr(HdrProcessingOp),
    /// Hardware-accelerated video transcoding on NVIDIA, Intel Arc/QuickSync, or AMD GPU.
    TranscodeVideo(VideoTranscodeSpec),
    /// Selective audio conversion (works in both Mux and audio-only Demux modes).
    TranscodeAudio(AudioTranscodeSpec),
    /// Lossless-to-lossy core extraction (e.g. AC3 from TrueHD or DTS core from DTS-HD).
    ExtractAudioCore,
    /// OCR conversion of graphical subtitles (PGS/VobSub) to text (SRT/ASS) via SubtitleEdit.
    OcrSubtitle(SubtitleOcrSpec),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum HdrProcessingOp {
    /// Converts Dolby Vision Profile 7 (MEL/FEL) -> Profile 8.1 while preserving the Base Layer.
    ConvertDv7To81 {
        crop_rpu: bool,
        /// If Some, manually sets L5 borders; if None with `crop_rpu: true`, uses NVDEC auto-crop.
        explicit_crop: Option<CropBox>,
    },
    /// Bakes Dolby Vision Profile 7 FEL (Base Layer + Enhancement Layer + RPU) into Profile 8.1 via VapourSynth + felbaker.
    BakeDv7FelTo81 {
        backend: FelBakeEncoderBackend,
        #[serde(default)]
        gpu_device_id: Option<u32>,
        quality: f32,
        #[serde(default)]
        preset: Option<String>,
        crop: VideoCropMode,
        #[serde(default = "default_true")]
        use_vs_resizer: bool,
    },
    /// Completely strips EL + RPU leaving pure HDR10 (DDVT Remover equivalent).
    StripDolbyVisionToHdr10,
    /// Strips HDR10+ dynamic metadata.
    StripHdr10Plus,
    /// Converts HDR10+ into Dolby Vision Profile 8.1 RPU and injects it.
    ConvertHdr10PlusToDv81,
    /// Injects an external RPU.bin file (listed in `JobSpec.inputs`) into the HEVC bitstream.
    InjectRpu {
        rpu_input_index: usize,
        crop_rpu: bool,
        explicit_crop: Option<CropBox>,
    },
    /// Injects an external HDR10+ JSON file (listed in `JobSpec.inputs`) into the HEVC bitstream.
    InjectHdr10Plus {
        json_input_index: usize,
    },
    /// Extracts only the RPU (.bin) file from the video stream.
    ExtractRpuOnly {
        convert_to_81: bool,
        crop_rpu: bool,
    },
    /// Demuxes separate Dolby Vision layers (BL.hevc + EL.hevc / RPU.bin).
    DemuxDvLayers {
        include_el: bool,
    },
    /// Composable Dolby Vision + HDR10+ processing executed in a single job.
    Advanced {
        #[serde(default)]
        dolby_vision: DvProcessingMode,
        #[serde(default)]
        hdr10_plus: Hdr10PlusProcessingMode,
    },
}

impl HdrProcessingOp {
    /// Normalizes any non-demux `HdrProcessingOp` variant into a composable
    /// `(Dolby Vision, HDR10+)` pair. Returns `None` for legacy demux-only variants.
    pub fn to_advanced_pair(&self) -> Option<(DvProcessingMode, Hdr10PlusProcessingMode)> {
        match self {
            HdrProcessingOp::Advanced {
                dolby_vision,
                hdr10_plus,
            } => Some((dolby_vision.clone(), hdr10_plus.clone())),
            HdrProcessingOp::ConvertDv7To81 {
                crop_rpu,
                explicit_crop,
            } => Some((
                DvProcessingMode::ConvertProfile {
                    target_profile: DvConvertTargetProfile::Profile81Lossless,
                    crop_rpu: *crop_rpu,
                    explicit_crop: *explicit_crop,
                },
                Hdr10PlusProcessingMode::Keep,
            )),
            HdrProcessingOp::BakeDv7FelTo81 {
                backend,
                gpu_device_id,
                quality,
                preset,
                crop,
                use_vs_resizer,
            } => Some((
                DvProcessingMode::BakeDv7FelTo81 {
                    backend: *backend,
                    gpu_device_id: *gpu_device_id,
                    quality: *quality,
                    preset: preset.clone(),
                    crop: *crop,
                    use_vs_resizer: *use_vs_resizer,
                },
                Hdr10PlusProcessingMode::Keep,
            )),
            HdrProcessingOp::StripDolbyVisionToHdr10 => {
                Some((DvProcessingMode::Strip, Hdr10PlusProcessingMode::Keep))
            }
            HdrProcessingOp::StripHdr10Plus => {
                Some((DvProcessingMode::Keep, Hdr10PlusProcessingMode::Strip))
            }
            HdrProcessingOp::ConvertHdr10PlusToDv81 => Some((
                DvProcessingMode::Keep,
                Hdr10PlusProcessingMode::ConvertToDv81 {
                    peak_source: Hdr10PlusPeakSource::Histogram,
                    drop_hdr10_plus_after: false,
                },
            )),
            HdrProcessingOp::InjectRpu {
                rpu_input_index,
                crop_rpu,
                explicit_crop,
            } => Some((
                DvProcessingMode::InjectRpu {
                    rpu_input_index: *rpu_input_index,
                    crop_rpu: *crop_rpu,
                    explicit_crop: *explicit_crop,
                },
                Hdr10PlusProcessingMode::Keep,
            )),
            HdrProcessingOp::InjectHdr10Plus { json_input_index } => Some((
                DvProcessingMode::Keep,
                Hdr10PlusProcessingMode::InjectJson {
                    json_input_index: *json_input_index,
                },
            )),
            HdrProcessingOp::ExtractRpuOnly { .. } | HdrProcessingOp::DemuxDvLayers { .. } => None,
        }
    }
}

/// Target Dolby Vision profile for lossless `dovi_tool convert` operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum DvConvertTargetProfile {
    /// Mode 2: converts to Profile 8.1 and removes luma/chroma mapping (discards EL).
    #[default]
    Profile81Lossless,
    /// Mode 5: converts to Profile 8.1 while preserving luma/chroma mapping (discards EL).
    Profile81PreserveMapping,
    /// Mode 1: converts RPU to Profile 7 MEL compatibility (keeps EL).
    Profile7Mel,
    /// Mode 4: converts RPU to Profile 8.4 HLG compatibility (discards EL).
    Profile84Hlg,
}

impl DvConvertTargetProfile {
    pub fn dovi_mode_arg(self) -> &'static str {
        match self {
            DvConvertTargetProfile::Profile81Lossless => "2",
            DvConvertTargetProfile::Profile81PreserveMapping => "5",
            DvConvertTargetProfile::Profile7Mel => "1",
            DvConvertTargetProfile::Profile84Hlg => "4",
        }
    }

    pub fn discard_el(self) -> bool {
        !matches!(self, DvConvertTargetProfile::Profile7Mel)
    }
}

/// Dolby Vision operation inside `HdrProcessingOp::Advanced`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "dv_op", rename_all = "snake_case")]
pub enum DvProcessingMode {
    #[default]
    Keep,
    Strip,
    ConvertProfile {
        #[serde(default)]
        target_profile: DvConvertTargetProfile,
        #[serde(default = "default_true")]
        crop_rpu: bool,
        #[serde(default)]
        explicit_crop: Option<CropBox>,
    },
    BakeDv7FelTo81 {
        backend: FelBakeEncoderBackend,
        #[serde(default)]
        gpu_device_id: Option<u32>,
        quality: f32,
        #[serde(default)]
        preset: Option<String>,
        crop: VideoCropMode,
        #[serde(default = "default_true")]
        use_vs_resizer: bool,
    },
    InjectRpu {
        rpu_input_index: usize,
        #[serde(default = "default_true")]
        crop_rpu: bool,
        #[serde(default)]
        explicit_crop: Option<CropBox>,
    },
    MuxExternalEl {
        el_input_index: usize,
        #[serde(default)]
        discard_el: bool,
    },
}

/// Peak brightness source passed to `dovi_tool generate --hdr10plus-peak-source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Hdr10PlusPeakSource {
    #[default]
    Histogram,
    Histogram99,
    MaxScl,
    MaxSclLuminance,
}

impl Hdr10PlusPeakSource {
    pub fn cli_arg(self) -> &'static str {
        match self {
            Hdr10PlusPeakSource::Histogram => "histogram",
            Hdr10PlusPeakSource::Histogram99 => "histogram99",
            Hdr10PlusPeakSource::MaxScl => "max-scl",
            Hdr10PlusPeakSource::MaxSclLuminance => "max-scl-luminance",
        }
    }
}

/// HDR10+ operation inside `HdrProcessingOp::Advanced`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "hdr10p_op", rename_all = "snake_case")]
pub enum Hdr10PlusProcessingMode {
    #[default]
    Keep,
    Strip,
    InjectJson {
        json_input_index: usize,
    },
    ConvertToDv81 {
        #[serde(default)]
        peak_source: Hdr10PlusPeakSource,
        #[serde(default)]
        drop_hdr10_plus_after: bool,
    },
}

/// Encoder backend used when baking Dolby Vision Profile 7 FEL into Profile 8.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FelBakeEncoderBackend {
    NvEncC,
    QsvEncC,
    VceEncC,
    X265,
}

impl FelBakeEncoderBackend {
    pub fn vendor(self) -> Option<crate::hardware::GpuVendor> {
        match self {
            FelBakeEncoderBackend::NvEncC => Some(crate::hardware::GpuVendor::Nvidia),
            FelBakeEncoderBackend::QsvEncC => Some(crate::hardware::GpuVendor::Intel),
            FelBakeEncoderBackend::VceEncC => Some(crate::hardware::GpuVendor::Amd),
            FelBakeEncoderBackend::X265 => None,
        }
    }

    pub fn default_preset(self) -> &'static str {
        match self {
            FelBakeEncoderBackend::NvEncC => "P6",
            FelBakeEncoderBackend::QsvEncC => "higher",
            FelBakeEncoderBackend::VceEncC => "slow",
            FelBakeEncoderBackend::X265 => "slow",
        }
    }

    pub fn is_gpu(self) -> bool {
        !matches!(self, FelBakeEncoderBackend::X265)
    }

    pub fn quality_range(self) -> VideoQualityRange {
        match self {
            FelBakeEncoderBackend::NvEncC | FelBakeEncoderBackend::X265 => VideoQualityRange {
                min: 0.0,
                max: 51.0,
                integer_only: false,
                default: 18.0,
            },
            FelBakeEncoderBackend::QsvEncC | FelBakeEncoderBackend::VceEncC => VideoQualityRange {
                min: 1.0,
                max: 51.0,
                integer_only: true,
                default: 18.0,
            },
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct VideoTranscodeSpec {
    pub backend: VideoEncoderBackend,
    pub codec: TargetVideoCodec,
    /// GPU device index (vendor-native: 0-based for NVIDIA/AMD, 1-based for Intel QSVEncC; None = auto/default).
    pub gpu_device_id: Option<u32>,
    /// Constant quality (QVBR/ICQ/CQP, e.g. 18..24) or target bitrate in kbps.
    pub rate_control: VideoRateControl,
    /// Encoder quality preset (e.g. "P6" for NVENC, "higher" for QSVEncC, "slow" for VCEEncC).
    pub preset: Option<String>,
    /// 10-bit is recommended for HDR/DV and efficient compression.
    pub bit_depth: u8,
    pub hdr_mode: VideoHdrEncodeMode,
    pub crop: VideoCropMode,
    /// Optional GPU scaling (width, height), e.g. 1920x1080.
    pub resize: Option<(u32, u32)>,
    /// Optional target frame rate change during GPU video transcoding.
    #[serde(default)]
    pub target_fps: Option<Rational>,
    /// How `target_fps` affects video duration and companion tracks (defaults to `keep_duration`).
    #[serde(default)]
    pub fps_mode: VideoFpsChangeMode,
    /// When `fps_mode == ChangeDuration`, preserves original audio pitch via FFmpeg `rubberband`
    /// when auto-recalibrating companion audio tracks (if false, uses `asetrate` + `libsoxr`).
    #[serde(default = "default_true")]
    pub preserve_audio_pitch: bool,
}

/// Controls how a `target_fps` change during GPU video transcoding behaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VideoFpsChangeMode {
    /// Keep original video duration fixed by resampling frames (CFR duplicate/drop).
    /// Companion audio, subtitle, and chapter tracks remain unmodified.
    #[default]
    KeepDuration,
    /// Preserve every original frame 1:1 and change playback speed/duration
    /// (`new_duration = old_duration * source_fps / target_fps`).
    /// Companion tracks (audio, subtitles, chapters) from the same source input
    /// are automatically recalibrated to match the new video duration.
    ChangeDuration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoderBackend {
    /// Preferred for NVIDIA: uses NVEncC64 with native DV RPU + HDR10+ + CUDA filter support.
    NvEncC,
    /// NVIDIA alternative via FFmpeg (`-hwaccel cuda` + `hevc_nvenc`/`av1_nvenc`/`h264_nvenc`).
    FfmpegNvenc,
    /// Preferred for Intel Arc / QuickSync: uses QSVEncC64 with native DV RPU + HDR10+ support.
    QsvEncC,
    /// Intel alternative via FFmpeg (`hevc_qsv`/`av1_qsv`/`h264_qsv`).
    FfmpegQsv,
    /// Preferred for AMD Radeon / VCN: uses VCEEncC64 with native DV RPU + HDR10+ support.
    VceEncC,
    /// AMD alternative via FFmpeg (`hevc_amf`/`av1_amf`/`h264_amf`).
    FfmpegAmf,
    /// High-quality CPU software encoding via FFmpeg (`libx265` for HEVC, `libx264` for H.264),
    /// with optional Dolby Vision Profile 8.1 RPU & HDR10+ injection for 10-bit HEVC.
    FfmpegCpu,
}

impl VideoEncoderBackend {
    pub fn vendor(self) -> Option<crate::hardware::GpuVendor> {
        match self {
            VideoEncoderBackend::NvEncC | VideoEncoderBackend::FfmpegNvenc => {
                Some(crate::hardware::GpuVendor::Nvidia)
            }
            VideoEncoderBackend::QsvEncC | VideoEncoderBackend::FfmpegQsv => {
                Some(crate::hardware::GpuVendor::Intel)
            }
            VideoEncoderBackend::VceEncC | VideoEncoderBackend::FfmpegAmf => {
                Some(crate::hardware::GpuVendor::Amd)
            }
            VideoEncoderBackend::FfmpegCpu => None,
        }
    }

    pub fn is_gpu(self) -> bool {
        !matches!(self, VideoEncoderBackend::FfmpegCpu)
    }

    pub fn supports_dynamic_hdr(self) -> bool {
        matches!(
            self,
            VideoEncoderBackend::NvEncC
                | VideoEncoderBackend::QsvEncC
                | VideoEncoderBackend::VceEncC
                | VideoEncoderBackend::FfmpegCpu
        )
    }

    pub fn default_preset(self) -> &'static str {
        match self {
            VideoEncoderBackend::NvEncC => "P6",
            VideoEncoderBackend::FfmpegNvenc => "p6",
            VideoEncoderBackend::QsvEncC => "higher",
            VideoEncoderBackend::FfmpegQsv => "slow",
            VideoEncoderBackend::VceEncC => "slow",
            VideoEncoderBackend::FfmpegAmf => "quality",
            VideoEncoderBackend::FfmpegCpu => "slow",
        }
    }

    pub fn quality_range(self, codec: TargetVideoCodec) -> VideoQualityRange {
        match self {
            VideoEncoderBackend::NvEncC | VideoEncoderBackend::FfmpegNvenc => VideoQualityRange {
                min: 0.0,
                max: if codec == TargetVideoCodec::Av1 {
                    63.0
                } else {
                    51.0
                },
                integer_only: false,
                default: 20.0,
            },
            VideoEncoderBackend::FfmpegCpu => VideoQualityRange {
                min: 0.0,
                max: 51.0,
                integer_only: false,
                default: 20.0,
            },
            VideoEncoderBackend::QsvEncC | VideoEncoderBackend::FfmpegQsv => VideoQualityRange {
                min: 1.0,
                max: 51.0,
                integer_only: true,
                default: 20.0,
            },
            VideoEncoderBackend::VceEncC | VideoEncoderBackend::FfmpegAmf => VideoQualityRange {
                min: 1.0,
                max: if codec == TargetVideoCodec::Av1 {
                    255.0
                } else {
                    51.0
                },
                integer_only: true,
                default: 20.0,
            },
        }
    }
}

/// Valid constant-quality range (`min..=max`) for a video encoder backend and codec.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoQualityRange {
    pub min: f32,
    pub max: f32,
    pub integer_only: bool,
    pub default: f32,
}

impl VideoQualityRange {
    /// Auto-backend range used by custom presets when `backend` is `None`.
    pub fn auto_for_codec(codec: TargetVideoCodec) -> Self {
        Self {
            min: 0.0,
            max: match codec {
                TargetVideoCodec::Av1 => 63.0,
                TargetVideoCodec::Hevc | TargetVideoCodec::H264 => 51.0,
            },
            integer_only: false,
            default: 20.0,
        }
    }

    /// Auto-backend range for DV7 FEL baking (always 10-bit HEVC).
    pub fn auto_for_fel_bake() -> Self {
        Self {
            min: 0.0,
            max: 51.0,
            integer_only: false,
            default: 18.0,
        }
    }

    pub fn contains(self, value: f32) -> bool {
        value.is_finite() && (self.min..=self.max).contains(&value)
    }

    /// NaN/Inf-safe clamp to `[min, max]` (rounded to integer when `integer_only`).
    pub fn clamp(self, value: f32) -> f32 {
        if !value.is_finite() {
            return self.default;
        }
        let clamped = value.clamp(self.min, self.max);
        if self.integer_only {
            clamped.round().clamp(self.min, self.max)
        } else {
            clamped
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TargetVideoCodec {
    Hevc,
    Av1,
    H264,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VideoRateControl {
    /// Constant quality (e.g. QVBR/CQ 18–22).
    ConstantQuality { value: f32 },
    /// Target average bitrate in kbps (e.g. 18000 for 18 Mbps).
    AverageBitrate { kbps: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VideoHdrEncodeMode {
    /// Preserves Dolby Vision (Profile 8.1) and/or HDR10+ via NVEncC / QSVEncC / VCEEncC.
    PreserveDynamicHdr,
    /// Keeps static HDR10 only (strips DV/HDR10+).
    Hdr10Only,
    /// Standard SDR stream.
    Sdr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VideoCropMode {
    None,
    /// Automatically detects black bars via hardware decoding (CUDA/D3D11VA/QSV) before encoding.
    AutoHw,
    /// Legacy alias kept for backward compatibility (automatically detects black bars via GPU hwaccel).
    AutoCuda,
    Manual(CropBox),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AudioTranscodeSpec {
    pub target_codec: TargetAudioCodec,
    pub bitrate_kbps: Option<u32>,
    pub channels: Option<u8>,
    pub sample_rate_hz: Option<u32>,
    /// High-precision speed/FPS conversion via FFmpeg (`libsoxr` / `rubberband`, e.g. 25 fps PAL <-> 23.976 fps Film).
    #[serde(default)]
    pub speed_conversion: Option<AudioSpeedConversion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AudioSpeedConversion {
    pub mode: SpeedConversionPreset,
    /// If true, preserves original pitch using the FFmpeg `rubberband` filter;
    /// if false, uses `asetrate` + `aresample=resampler=soxr`.
    pub preserve_pitch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "preset", rename_all = "snake_case")]
pub enum SpeedConversionPreset {
    /// 25.000 fps (PAL/DVD/TV) -> 23.976 fps (UHD Blu-ray).
    Pal25ToFilm23976,
    /// 23.976 fps -> 25.000 fps.
    Film23976ToPal25,
    /// 25.000 fps -> 24.000 fps.
    Pal25ToFilm24,
    /// 24.000 fps -> 23.976 fps.
    Film24ToFilm23976,
    /// Custom speed factor (e.g. 0.95904).
    CustomFactor { factor: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TargetAudioCodec {
    Eac3,
    Ac3,
    Aac,
    Flac,
    Alac,
    PcmS24le,
    PcmS16le,
    WavS24le,
    WavS16le,
    Opus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum OcrEngineKind {
    /// Balanced default: local PP-OCRv5 Mobile ONNX (DirectML GPU or CPU).
    #[default]
    PaddleOcr,
    /// Faster built-in engine: local Tesseract 5 LSTM.
    Tesseract,
    /// Best quality optional add-on: local Vision-LLM (`GLM-OCR 0.9B Q8_0` via llama.cpp).
    VisionLlm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TesseractModelProfile {
    Best,
    #[default]
    Fast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum PaddleExecutionProvider {
    #[default]
    Auto,
    DirectMl,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum VisionLlmAcceleration {
    #[default]
    Auto,
    Vulkan,
    Cpu,
}

fn ocr_default_true() -> bool {
    true
}

fn default_paddle_det_thresh() -> f32 {
    0.30
}

fn default_paddle_min_conf() -> f32 {
    0.70
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TesseractOcrParams {
    #[serde(default)]
    pub model_profile: TesseractModelProfile,
    /// Optional Tesseract page segmentation mode (`None` = Auto; typical values: 6, 7, 11).
    #[serde(default)]
    pub psm: Option<u8>,
    #[serde(default = "ocr_default_true")]
    pub isolate_colors: bool,
}

impl Default for TesseractOcrParams {
    fn default() -> Self {
        Self {
            model_profile: TesseractModelProfile::Fast,
            psm: None,
            isolate_colors: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct PaddleOcrParams {
    #[serde(default)]
    pub execution_provider: PaddleExecutionProvider,
    #[serde(default = "default_paddle_det_thresh")]
    pub det_db_thresh: f32,
    #[serde(default = "default_paddle_min_conf")]
    pub min_confidence: f32,
    #[serde(default = "ocr_default_true")]
    pub isolate_colors: bool,
}

impl Default for PaddleOcrParams {
    fn default() -> Self {
        Self {
            execution_provider: PaddleExecutionProvider::Auto,
            det_db_thresh: 0.30,
            min_confidence: 0.70,
            isolate_colors: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct VisionLlmOcrParams {
    #[serde(default)]
    pub acceleration: VisionLlmAcceleration,
    #[serde(default)]
    pub temperature: f32,
    #[serde(default)]
    pub custom_prompt: Option<String>,
    #[serde(default = "ocr_default_true")]
    pub isolate_colors: bool,
}

impl Default for VisionLlmOcrParams {
    fn default() -> Self {
        Self {
            acceleration: VisionLlmAcceleration::Auto,
            temperature: 0.0,
            custom_prompt: None,
            isolate_colors: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SubtitleOcrSpec {
    pub target_format: TargetSubtitleFormat,
    /// Language code for OCR / spell checking (e.g. "eng", "ita").
    pub language: Option<String>,
    pub fix_common_errors: bool,
    /// Selected local OCR engine (`PaddleOcr` by default).
    #[serde(default)]
    pub engine: OcrEngineKind,
    #[serde(default)]
    pub tesseract: TesseractOcrParams,
    #[serde(default)]
    pub paddle: PaddleOcrParams,
    #[serde(default)]
    pub vision_llm: VisionLlmOcrParams,
    #[serde(default)]
    pub auto_detect_assa_alignment: bool,
}

impl Default for SubtitleOcrSpec {
    fn default() -> Self {
        Self {
            target_format: TargetSubtitleFormat::Srt,
            language: None,
            fix_common_errors: true,
            engine: OcrEngineKind::PaddleOcr,
            tesseract: TesseractOcrParams::default(),
            paddle: PaddleOcrParams::default(),
            vision_llm: VisionLlmOcrParams::default(),
            auto_detect_assa_alignment: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TargetSubtitleFormat {
    Srt,
    Ass,
    WebVtt,
    /// Blu-ray PGS picture-based subtitle (`.sup`).
    Sup,
    /// DVD VobSub picture-based subtitle (`.sub` + `.idx`).
    VobSub,
}

impl TargetSubtitleFormat {
    pub fn is_graphical(self) -> bool {
        matches!(self, TargetSubtitleFormat::Sup | TargetSubtitleFormat::VobSub)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CleanupPolicy {
    DeleteOnSuccessKeepOnError,
    KeepAllIntermediates,
    AlwaysDelete,
}

/// Pre-flight validation result before executing the DAG.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ValidationReport {
    pub is_valid: bool,
    pub estimated_peak_scratch_bytes: u64,
    pub estimated_output_bytes: u64,
    pub issues: Vec<ValidationIssue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ValidationIssue {
    pub severity: IssueSeverity,
    pub code: String,
    pub message: String,
    pub suggested_fix: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum IssueSeverity {
    Error,
    Warning,
    Info,
}

/// Resource class used by a DAG node (enables dedicated GPU vs CPU/I/O semaphores).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NodeResource {
    #[default]
    CpuIo,
    Gpu,
}

/// Execution plan (DAG) exposed to the GUI, including in dry-run mode.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DagPlan {
    pub job_id: String,
    pub scratch_workspace: PathBuf,
    pub nodes: Vec<DagNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DagNode {
    pub id: String,
    pub label: String,
    pub tool: String,
    #[serde(default)]
    pub resource: NodeResource,
    pub depends_on: Vec<String>,
    pub command_preview: Vec<String>,
    pub expected_outputs: Vec<PathBuf>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_quality_range_matches_backend_and_codec() {
        // NVIDIA (NVEncC & FFmpeg NVENC)
        for be in [VideoEncoderBackend::NvEncC, VideoEncoderBackend::FfmpegNvenc] {
            let hevc = be.quality_range(TargetVideoCodec::Hevc);
            assert_eq!((hevc.min, hevc.max, hevc.integer_only, hevc.default), (0.0, 51.0, false, 20.0));
            let h264 = be.quality_range(TargetVideoCodec::H264);
            assert_eq!((h264.min, h264.max, h264.integer_only), (0.0, 51.0, false));
            let av1 = be.quality_range(TargetVideoCodec::Av1);
            assert_eq!((av1.min, av1.max, av1.integer_only, av1.default), (0.0, 63.0, false, 20.0));
        }

        // CPU (x264 / x265)
        let cpu_hevc = VideoEncoderBackend::FfmpegCpu.quality_range(TargetVideoCodec::Hevc);
        assert_eq!((cpu_hevc.min, cpu_hevc.max, cpu_hevc.integer_only, cpu_hevc.default), (0.0, 51.0, false, 20.0));
        let cpu_h264 = VideoEncoderBackend::FfmpegCpu.quality_range(TargetVideoCodec::H264);
        assert_eq!((cpu_h264.min, cpu_h264.max, cpu_h264.integer_only), (0.0, 51.0, false));

        // Intel QSV (QSVEncC & FFmpeg QSV)
        for be in [VideoEncoderBackend::QsvEncC, VideoEncoderBackend::FfmpegQsv] {
            for codec in [TargetVideoCodec::Hevc, TargetVideoCodec::H264, TargetVideoCodec::Av1] {
                let r = be.quality_range(codec);
                assert_eq!((r.min, r.max, r.integer_only, r.default), (1.0, 51.0, true, 20.0));
            }
        }

        // AMD VCE / AMF
        for be in [VideoEncoderBackend::VceEncC, VideoEncoderBackend::FfmpegAmf] {
            let hevc = be.quality_range(TargetVideoCodec::Hevc);
            assert_eq!((hevc.min, hevc.max, hevc.integer_only), (1.0, 51.0, true));
            let h264 = be.quality_range(TargetVideoCodec::H264);
            assert_eq!((h264.min, h264.max, h264.integer_only), (1.0, 51.0, true));
            let av1 = be.quality_range(TargetVideoCodec::Av1);
            assert_eq!((av1.min, av1.max, av1.integer_only, av1.default), (1.0, 255.0, true, 20.0));
        }

        // FEL bake backends
        for be in [FelBakeEncoderBackend::NvEncC, FelBakeEncoderBackend::X265] {
            let r = be.quality_range();
            assert_eq!((r.min, r.max, r.integer_only, r.default), (0.0, 51.0, false, 18.0));
        }
        for be in [FelBakeEncoderBackend::QsvEncC, FelBakeEncoderBackend::VceEncC] {
            let r = be.quality_range();
            assert_eq!((r.min, r.max, r.integer_only, r.default), (1.0, 51.0, true, 18.0));
        }

        // Auto helpers
        assert_eq!(VideoQualityRange::auto_for_codec(TargetVideoCodec::Hevc).max, 51.0);
        assert_eq!(VideoQualityRange::auto_for_codec(TargetVideoCodec::Av1).max, 63.0);
        assert_eq!(VideoQualityRange::auto_for_fel_bake().default, 18.0);
    }

    #[test]
    fn video_quality_range_contains_and_clamp_edge_cases() {
        let f_range = VideoEncoderBackend::FfmpegCpu.quality_range(TargetVideoCodec::Hevc);
        assert!(f_range.contains(0.0));
        assert!(f_range.contains(20.5));
        assert!(f_range.contains(51.0));
        assert!(!f_range.contains(-0.1));
        assert!(!f_range.contains(51.1));
        assert!(!f_range.contains(151.0));
        assert!(!f_range.contains(f32::NAN));
        assert!(!f_range.contains(f32::INFINITY));
        assert!(!f_range.contains(f32::NEG_INFINITY));

        assert_eq!(f_range.clamp(-5.0), 0.0);
        assert_eq!(f_range.clamp(151.0), 51.0);
        assert_eq!(f_range.clamp(22.5), 22.5);
        assert_eq!(f_range.clamp(f32::NAN), 20.0);
        assert_eq!(f_range.clamp(f32::INFINITY), 20.0);
        assert_eq!(f_range.clamp(f32::NEG_INFINITY), 20.0);

        let i_range = VideoEncoderBackend::QsvEncC.quality_range(TargetVideoCodec::Hevc);
        assert!(!i_range.contains(0.0));
        assert!(i_range.contains(1.0));
        assert!(i_range.contains(20.5));
        assert!(i_range.contains(51.0));
        assert!(!i_range.contains(52.0));
        assert_eq!(i_range.clamp(0.0), 1.0);
        assert_eq!(i_range.clamp(20.4), 20.0);
        assert_eq!(i_range.clamp(20.6), 21.0);
        assert_eq!(i_range.clamp(151.0), 51.0);
        assert_eq!(i_range.clamp(f32::NAN), 20.0);

        let av1_nv = VideoEncoderBackend::NvEncC.quality_range(TargetVideoCodec::Av1);
        assert!(av1_nv.contains(63.0));
        assert!(!av1_nv.contains(64.0));
        assert_eq!(av1_nv.clamp(151.0), 63.0);

        let av1_amf = VideoEncoderBackend::VceEncC.quality_range(TargetVideoCodec::Av1);
        assert!(av1_amf.contains(255.0));
        assert!(!av1_amf.contains(256.0));
        assert_eq!(av1_amf.clamp(300.0), 255.0);
    }
}